//! Format 非依存の process() 骨格 (`docs/plan_arch_refactor.md` §6 B8)。
//!
//! CLAP / VST3 の `process()` はどちらも「入力 copy → aux 入力 copy →
//! channel pointer 更新 → bus 配列 assembly → transport 導出 → modulation
//! folding → FFI 呼び出し」の同型骨格で、旧実装は両 backend にほぼ字面一致
//! のコードが並んでいた。ここに format 非依存の部分を一本化し、backend は
//! 「scaffold → FFI 型への写像 + 呼び出し」だけを持つ。
//!
//! すべて RT パス (worker thread) から呼ばれる: **ヒープ確保・ロック・I/O
//! 禁止**。バッファは activate 時に確保済みのものを埋めるだけ。

use std::collections::HashMap;

use crate::plugin_instance::{AuxInputBuf, HostCallbacks, TransportContext};

// ====================================================================
// planar buffer copy (入力 copy / aux 入力 copy / pointer refresh)
// ====================================================================

/// activate 時の planar buffer 確保 (channel 数 × max_frames)。
/// 戻り値は `(buffers, ptr_scratch)`。main-thread (quiesced window) 専用。
pub fn alloc_planar(channels: usize, max_frames: usize) -> (Vec<Vec<f32>>, Vec<*mut f32>) {
    let bufs = (0..channels).map(|_| vec![0.0f32; max_frames]).collect();
    let ptrs = vec![std::ptr::null_mut(); channels];
    (bufs, ptrs)
}

/// activate 時の per-port planar buffer 確保 (port × channel × max_frames)。
pub fn alloc_planar_ports(
    port_channels: &[u32],
    max_frames: usize,
) -> (Vec<Vec<Vec<f32>>>, Vec<Vec<*mut f32>>) {
    let bufs = port_channels
        .iter()
        .map(|&ch| (0..ch as usize).map(|_| vec![0.0f32; max_frames]).collect())
        .collect();
    let ptrs = port_channels
        .iter()
        .map(|&ch| vec![std::ptr::null_mut(); ch as usize])
        .collect();
    (bufs, ptrs)
}

/// caller 提供の入力 audio を pre-allocated planar buffer へ copy する。
/// 供給されない channel / 足りない末尾は 0 fill (= plugin に stale data を
/// 見せない)。両 backend の入力 copy (旧 clap_plugin.rs:944 ⇔
/// vst3_plugin.rs:1296) の一本化。
pub fn copy_input_planar(bufs: &mut [Vec<f32>], input_audio: &[&[f32]], n: usize) {
    for (ch, buf) in bufs.iter_mut().enumerate() {
        let cap = n.min(buf.len());
        if let Some(src) = input_audio.get(ch) {
            let copy_n = cap.min(src.len());
            buf[..copy_n].copy_from_slice(&src[..copy_n]);
            if copy_n < cap {
                buf[copy_n..cap].fill(0.0);
            }
        } else {
            buf[..cap].fill(0.0);
        }
    }
}

/// aux 入力 (sidechain) を per-port planar buffer へ copy する。inactive な
/// port / 2ch 超の channel は無音。
pub fn copy_aux_inputs_planar(
    port_bufs: &mut [Vec<Vec<f32>>],
    aux_inputs: &[AuxInputBuf<'_>],
    n: usize,
) {
    for (port_idx, bufs) in port_bufs.iter_mut().enumerate() {
        let aux = aux_inputs.get(port_idx).copied();
        for (ch, buf) in bufs.iter_mut().enumerate() {
            let cap = n.min(buf.len());
            let src: &[f32] = match (aux, ch) {
                (Some(a), 0) if a.active => a.l,
                (Some(a), 1) if a.active => a.r,
                _ => &[],
            };
            let copy_n = cap.min(src.len());
            buf[..copy_n].copy_from_slice(&src[..copy_n]);
            if copy_n < cap {
                buf[copy_n..cap].fill(0.0);
            }
        }
    }
}

/// planar buffer の先頭 `n` フレームを無音にする (RT: 確保しない)。
pub fn silence_planar(bufs: &mut [Vec<f32>], n: usize) {
    for buf in bufs {
        let len = n.min(buf.len());
        buf[..len].fill(0.0);
    }
}

/// per-port 版 [`silence_planar`]。
pub fn silence_planar_ports(port_bufs: &mut [Vec<Vec<f32>>], n: usize) {
    for bufs in port_bufs {
        silence_planar(bufs, n);
    }
}

/// channel pointer scratch を planar buffer の現在の base pointer で更新。
pub fn refresh_ptrs(bufs: &mut [Vec<f32>], ptrs: &mut [*mut f32]) {
    for (i, buf) in bufs.iter_mut().enumerate() {
        ptrs[i] = buf.as_mut_ptr();
    }
}

/// per-port 版 [`refresh_ptrs`]。
pub fn refresh_ptrs_ports(port_bufs: &mut [Vec<Vec<f32>>], port_ptrs: &mut [Vec<*mut f32>]) {
    for (port_idx, bufs) in port_bufs.iter_mut().enumerate() {
        for (ch, buf) in bufs.iter_mut().enumerate() {
            port_ptrs[port_idx][ch] = buf.as_mut_ptr();
        }
    }
}

// ====================================================================
// transport 導出 (bar_number / bar_start / song_pos — 非有限 sanitize 込み)
// ====================================================================

/// 非有限 (NaN / inf) を 0 に倒す。timeline 値を整数化 / FFI へ渡す前段。
#[inline]
fn sanitize_pos(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// format 非依存の transport 導出結果。CLAP は `clap_event_transport` へ、
/// VST3 は `ProcessContext` へ写像する。**両 format とも非有限 sanitize 済み
/// の値だけを見る** (旧実装は CLAP のみ sanitize し VST3 は
/// `projectTimeMusic` を無検査で渡す非対称だった)。
///
/// r.md #87: ここに載る拍は **plugin が載っている行の musical time**
/// ([`TransportContext::row`]) であって曲全体の位置ではない。ランチャーが
/// 行の主導権を握っている間、その行のテンポ同期ディレイ / LFO / アルペジエータは
/// セルの拍で動く (= 聞こえているセルとグリッドが揃う)。手前に遅れのある所では、
/// 届いている音の拍 (曲の頭の音が届く前は負)。
#[derive(Debug, Clone, Copy)]
pub struct TransportBlock {
    pub bpm: f64,
    /// この行のタイムライン上の拍位置 (sanitized)。CLAP
    /// `clap_event_transport.song_pos_beats` / VST3 `projectTimeMusic` へ入る。
    pub pos_beats: f64,
    /// 同じ位置の秒表現 (= samples / sample_rate)。
    pub pos_seconds: f64,
    /// 同じ位置の sample 表現。曲の頭より前 (遅れのある所の、鳴り始める前) は負。曲の時刻は engine が積み上げたもの (拍をいまの
    /// テンポで割り戻すと、テンポの変わる曲で前後に跳ぶ)。セルの行だけは拍から出す (ブロックの頭はサンプルの境目なので、
    /// 戻すときの誤差を四捨五入で落とす)。
    pub pos_samples: i64,
    /// 現在の小節 index。
    pub bar_number: f64,
    /// 小節頭の拍位置 (曲の拍 = 四分音符)。
    pub bar_start_beats: f64,
    pub tsig_num: u16,
    pub tsig_denom: u16,
    pub is_playing: bool,
    /// loop toggle on かつ有効な範囲 (end > start) があるか。
    pub cycle_active: bool,
    pub loop_start_beats: f64,
    pub loop_end_beats: f64,
}

impl TransportBlock {
    /// `sample_rate` は backend の activate 時レート (Hz)。
    pub fn derive(t: &TransportContext, sample_rate: f64) -> Self {
        let bpm = f64::from(t.bpm).max(1.0);
        // r.md #87: 位置もループも「この行の時間軸」から 1 度に取る
        // (アレンジ主導の行 / ARA では曲の値と同値)。
        let tl = t.plugin_timeline();
        let pos_beats = sanitize_pos(tl.pos_beats);
        let sample_rate = sample_rate.max(1.0);
        let pos_samples = tl.pos_samples.unwrap_or_else(|| (pos_beats * 60.0 / bpm * sample_rate).round() as i64);
        let pos_seconds = pos_samples as f64 / sample_rate;
        let bar_beats = common::note_value::beats_per_bar((t.tsig_num, t.tsig_denom));
        let bar_number = (pos_beats / bar_beats).floor();
        let bar_start_beats = bar_number * bar_beats;
        let loop_start_beats = sanitize_pos(tl.loop_start_beats);
        let loop_end_beats = sanitize_pos(tl.loop_end_beats);
        Self {
            bpm,
            pos_beats,
            pos_seconds,
            pos_samples,
            bar_number,
            bar_start_beats,
            tsig_num: t.tsig_num.max(1),
            tsig_denom: t.tsig_denom.max(1),
            is_playing: t.is_playing,
            cycle_active: tl.is_looping && loop_end_beats > loop_start_beats,
            loop_start_beats,
            loop_end_beats,
        }
    }
}

// ====================================================================
// modulation folding
// ====================================================================

/// param id で引く表。RT で変調の event ごとに引くので、既定の SipHash (外部入力の衝突攻撃に耐えるための費用) は使わない。
pub type ParamMap<V> = HashMap<u32, V, std::hash::BuildHasherDefault<ParamIdHasher>>;

/// `u32` 1 つだけを混ぜる ([`ParamMap`])。
#[derive(Default)]
pub struct ParamIdHasher(u64);

impl std::hash::Hasher for ParamIdHasher {
    fn write_u32(&mut self, id: u32) {
        // hashbrown は上位 7 bit と下位を使う。連番でも hash 値の id でも、両方に散らす。
        let x = u64::from(id).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = x ^ (x >> 32);
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("ParamMap の key は u32");
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// 同時に掴める param 数の上限。人の手で同時に触るのは普通 1 つ (2 本指の XY パッドでも 2 つ)。
const GESTURE_HOLD_CAP: usize = 16;

/// r.md #140: プラグインの窓で**ユーザーが今つまんでいる** param の集合 (Bitwig 型の変調の一時停止)。
///
/// gesture 中 (CLAP `gesture_begin`〜`gesture_end` / VST3 `beginEdit`〜`endEdit`) は、その param への変調を
/// 書かない — 書くと手で動かした値が毎刻み「古い基準値 + 変調」で上書きされ、ノブが動かない。基準値の側は
/// ユーザーの値で更新するので、離した後は新しい基準値の周りで変調が再開する。
///
/// 書き手は gesture を受け取るスレッド (VST3 は UI thread、CLAP は process() の出力 event を読む RT
/// thread)、読み手は RT thread。固定長の atomic 配列なので確保もロックも無い。slot は `param_id + 1`
/// (0 = 空き)。満杯で入らなかった gesture は変調が止まらないだけ (従来どおり)。
pub struct GestureHold {
    slots: [std::sync::atomic::AtomicU64; GESTURE_HOLD_CAP],
}

impl Default for GestureHold {
    fn default() -> Self {
        Self { slots: std::array::from_fn(|_| std::sync::atomic::AtomicU64::new(0)) }
    }
}

impl GestureHold {
    pub fn begin(&self, param_id: u32) {
        use std::sync::atomic::Ordering;
        let key = u64::from(param_id) + 1;
        if self.slots.iter().any(|s| s.load(Ordering::Acquire) == key) {
            return;
        }
        for s in &self.slots {
            if s.compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return;
            }
        }
    }

    pub fn end(&self, param_id: u32) {
        use std::sync::atomic::Ordering;
        let key = u64::from(param_id) + 1;
        for s in &self.slots {
            let _ = s.compare_exchange(key, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    /// ユーザーが窓で param を掴んだ (VST3 `beginEdit` / LV2 `ui:touch`)。掴んでいる間はこの param の変調を止め (r.md #140)、
    /// daw_gui の last-touched を更新する。
    pub fn grab(&self, callbacks: &HostCallbacks, param_id: u32) {
        self.begin(param_id);
        (callbacks.on_param_gesture_begin)(param_id);
    }

    /// 離した。最後の値は離す前に受け取ってあるので、次の `process()` で基準値に入ってから変調が再開する。
    pub fn release(&self, callbacks: &HostCallbacks, param_id: u32) {
        self.end(param_id);
        (callbacks.on_param_gesture_end)(param_id);
    }

    pub fn is_held(&self, param_id: u32) -> bool {
        let key = u64::from(param_id) + 1;
        self.slots.iter().any(|s| s.load(std::sync::atomic::Ordering::Acquire) == key)
    }

    pub fn any_held(&self) -> bool {
        self.slots.iter().any(|s| s.load(std::sync::atomic::Ordering::Acquire) != 0)
    }

    /// 閉じられなかった gesture を捨てる (activate し直したとき)。
    pub fn clear(&self) {
        for s in &self.slots {
            s.store(0, std::sync::atomic::Ordering::Release);
        }
    }
}

/// 変調中の param の台帳。engine は変調中の param を毎 buffer 送ってくるので、来なくなった param = 変調が外れた。
/// プラグインに残った最後の変調を戻すために使う。
///
/// 印 (`seen` = 最後に変調が来た buffer の番号) は param ごとの表の側に置き、変調の event を捌くときに引いた行へ
/// そのまま書く (台帳のために引き直さない)。変調が無い間の費用は空の列を 1 回見るだけ。
pub struct ModLedger {
    epoch: u64,
    /// 直前の buffer で変調が来ていた param (`seen` がその番号)。
    active: Vec<u32>,
}

impl Default for ModLedger {
    fn default() -> Self {
        // 1 buffer に届く param は `MAX_PARAM_MODS` 以下。直前の分と今の分が同時に居る。
        Self { epoch: 1, active: Vec::with_capacity(2 * common::process_data::MAX_PARAM_MODS) }
    }
}

impl ModLedger {
    /// buffer の頭。`seen` の初期値 0 はどの buffer の番号にも、その 1 つ前にも一致しない。
    pub fn begin(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    /// 今の buffer の番号。
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// `param_id` に変調が来た。
    #[inline]
    pub fn mark(&mut self, param_id: u32, seen: &mut u64) {
        if *seen != self.epoch {
            if *seen + 1 != self.epoch {
                self.active.push(param_id);
            }
            *seen = self.epoch;
        }
    }

    /// buffer の event を捌き終えた後。`still(param, 今の番号)` は「今の buffer でも来たか」を返し、来ていなければ
    /// 変調を外す。
    pub fn settle(&mut self, mut still: impl FnMut(u32, u64) -> bool) {
        let epoch = self.epoch;
        self.active.retain(|&id| still(id, epoch));
    }
}

/// Mod offset を絶対値へ畳む: `clamp(base + offset_scaled, min, max)`。
/// CLAP 非 modulatable param は plain 単位 (`offset·(max−min)`)、VST3 は
/// normalized (`min=0, max=1, offset_scaled == offset`)。
#[inline]
pub fn fold_mod_offset(base: f64, offset_scaled: f64, min: f64, max: f64) -> f64 {
    (base + offset_scaled).clamp(min, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> TransportContext {
        TransportContext {
            bpm: 120.0,
            sample_rate: 48_000,
            song_pos_beats: 999.0,
            song_pos_samples: 48_000 * 700,
            tsig_num: 4,
            tsig_denom: 4,
            is_playing: true,
            is_looping: false,
            loop_start_beats: 0.0,
            loop_end_beats: 0.0,
            // アレンジ主導の行 = 行の実効拍は song 拍と同値 (engine の写像)。
            row: common::process_data::RowTransport {
                pos_beats: 999.0,
                ..Default::default()
            },
            pin_to_song: false,
        }
    }

    #[test]
    fn transport_block_takes_time_from_the_engine_and_bars_from_beats() {
        let b = TransportBlock::derive(&ctx(), 48_000.0);
        assert_eq!(b.pos_beats, 999.0);
        // いまのテンポで拍を割り戻した値 (499.5 秒) ではない。
        assert_eq!((b.pos_seconds, b.pos_samples), (700.0, 48_000 * 700));
        // 999 / 4 = 249.75 → bar 249、小節頭 = 996 拍。
        assert_eq!(b.bar_number, 249.0);
        assert_eq!(b.bar_start_beats, 996.0);
        assert!(!b.cycle_active);
    }

    /// 小節の長さは、拍子の分母も見る (曲の拍は四分音符)。
    #[test]
    fn bars_are_counted_in_quarter_notes() {
        for (sig, beat, bar, start) in [((6, 8), 3.0, 1.0, 3.0), ((7, 8), 8.0, 2.0, 7.0), ((2, 2), 3.0, 0.0, 0.0)] {
            let mut c = ctx();
            (c.tsig_num, c.tsig_denom) = sig;
            c.row.pos_beats = beat;
            let b = TransportBlock::derive(&c, 48_000.0);
            assert_eq!((b.bar_number, b.bar_start_beats), (bar, start), "{sig:?}");
        }
    }

    /// 遅れのある所の plugin には、曲の頭の音が届くまで負の位置が渡る。小節は 0 へ向けて切らず、下へ丸める。セルの行のサンプルは、
    /// 拍から戻すときの誤差で 1 ずれない。
    #[test]
    fn 曲の頭より前は下へ丸める() {
        let mut c = ctx();
        c.row.pos_beats = -0.01;
        let b = TransportBlock::derive(&c, 48_000.0);
        assert_eq!((b.bar_number, b.bar_start_beats), (-1.0, -4.0));
        c.row.cell_clip_id = 7;
        c.bpm = 128.0;
        for at in -5_000..5_000 {
            c.row.pos_beats = at as f64 * (128.0 / (60.0 * 48_000.0));
            assert_eq!(TransportBlock::derive(&c, 48_000.0).pos_samples, at);
        }
    }

    /// r.md #87: ランチャーで撃った行の plugin は **セルの窓**で動く。位置だけ
    /// 行に切り替えて曲のループ区間を名乗ると「拍がループの外を回っている」
    /// 不整合になるので、位置とループを 1 つの timeline から取ることを固定する。
    #[test]
    fn a_launched_cell_row_uses_the_cell_window_not_the_song_loop() {
        let mut c = ctx();
        // 曲のループは 4..8 拍で on。
        c.loop_start_beats = 4.0;
        c.loop_end_beats = 8.0;
        c.is_looping = true;
        // 行は 2 拍長のセルを鳴らしていて、いまセル内 0.5 拍。
        c.row = common::process_data::RowTransport {
            pos_beats: 0.5,
            loop_start_beats: 0.0,
            loop_end_beats: 2.0,
            cell_clip_id: 7,
            ..Default::default()
        };
        let b = TransportBlock::derive(&c, 48_000.0);
        assert_eq!(b.pos_beats, 0.5);
        assert_eq!(b.loop_start_beats, 0.0);
        assert_eq!(b.loop_end_beats, 2.0);
        assert!(b.cycle_active);

        // ARA を bind した instance は曲の時間軸に固定 (playback region が song 時間)。
        c.pin_to_song = true;
        let b = TransportBlock::derive(&c, 48_000.0);
        assert_eq!(b.pos_beats, 999.0);
        assert_eq!(b.loop_start_beats, 4.0);
        assert_eq!(b.loop_end_beats, 8.0);
    }

    /// 非有限 sanitize は CLAP / VST3 共通でここ一箇所 (旧 VST3 は未検査)。
    #[test]
    fn transport_block_sanitizes_non_finite() {
        let mut c = ctx();
        c.row.pos_beats = f64::NAN;
        c.loop_start_beats = f64::INFINITY;
        c.is_looping = true;
        let b = TransportBlock::derive(&c, 48_000.0);
        assert_eq!(b.pos_beats, 0.0);
        assert_eq!(b.loop_start_beats, 0.0);
        assert!(!b.cycle_active, "inf loop range must not activate cycle");
    }

    #[test]
    fn cycle_requires_toggle_and_range() {
        let mut c = ctx();
        c.is_looping = true;
        c.loop_start_beats = 4.0;
        c.loop_end_beats = 8.0;
        assert!(TransportBlock::derive(&c, 48_000.0).cycle_active);
        c.loop_end_beats = 4.0;
        assert!(!TransportBlock::derive(&c, 48_000.0).cycle_active);
    }

    #[test]
    fn fold_clamps_into_range() {
        assert_eq!(fold_mod_offset(0.9, 0.5, 0.0, 1.0), 1.0);
        assert_eq!(fold_mod_offset(0.5, -1.0, 0.0, 1.0), 0.0);
        assert_eq!(fold_mod_offset(10.0, 5.0, 0.0, 20.0), 15.0);
    }
}
