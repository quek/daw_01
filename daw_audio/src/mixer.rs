//! Per-track buffers used by the audio worker.
//!
//! 2 つに分ける (`docs/plan_anticipative_render.md` §2):
//! - [`TrackScratch`] — ブロックを跨いで持ち越す**走行状態** (発音台帳・遅延線・stretch engine …) と作業場。track ごとに
//!   1 つで、触る手はブロックの順に直列化される。
//! - [`TrackOut`] — そのブロックの**出力**。描き溜めるブロックごとに別の器なので、次のブロックを描いている間も
//!   前のブロックの出力を読める。
//!
//! Cache-line aligned to keep concurrent workers from false-sharing each other's scratch.

use crate::graph::DelayLine;
use crate::graph::render_graph::BLOCK_SLOTS;
use crate::sequencer::{PerTrackState, TimedNoteEvent};

pub const MAX_FRAMES: usize = common::process_data::MAX_FRAMES;
pub const MAX_EVENTS: usize = common::process_data::MAX_EVENTS;

/// 1 track の、1 ブロックぶんの出力。
#[repr(align(64))]
pub struct TrackOut {
    /// Post-fader audio.
    pub track_l: Vec<f32>,
    pub track_r: Vec<f32>,
    /// Post-fx, **pre-fader** snapshot of this track's signal (taken after the
    /// whole device chain in its order — r.md #129: 組み込みの Comp / EQ も含む — and
    /// before the volume / pan strip overwrites `track_l/r` in place).
    /// Written by `process_track_owned` / `run_group_fx_chain` only when
    /// something reads it (pre-fader aux send / `PostFx` tap / mod source:
    /// `ChainProgram::snapshot_post_fx`). `MAX_FRAMES` long, allocated once.
    pub pre_fader_l: Vec<f32>,
    pub pre_fader_r: Vec<f32>,
    /// **Pre-FX** snapshot of this track's signal (after the instrument,
    /// before the first FX: `ChainProgram::pre_fx_op`). Written by
    /// `execute::run_track_chain` only when a
    /// `TapPoint::PreFx` tap / mod source reads this track
    /// (`ChainProgram::snapshot_pre_fx`), and read by a `SidechainTap` /
    /// `NativeSidechainTap` / `EnvelopeFollow` resolving `BufRef::PreFxScratch`
    /// (自トラック Pre-FX を読む device は同じ pass の snapshot を直接読む)。 `MAX_FRAMES` long,
    /// allocated once. docs/plan_modulation_followups.md §1.
    pub pre_fx_l: Vec<f32>,
    pub pre_fx_r: Vec<f32>,
    pub peak_l: f32,
    pub peak_r: f32,
    /// `muted || (any_solo && !solo)`. 合流の手はこれを見て muted の track を足さない。
    pub effective_mute: bool,
    /// このブロックの solo の透過 (`SoloTables` の解。流れ込む track / 祖先 group に solo がある)。ブロックを流す前に
    /// 進行役が書く。
    pub contributor_soloed: bool,
    pub ancestor_soloed: bool,
    /// 表示用に写した、内蔵 device の表示用の値 (`(device id, 値)`) と先頭の plugin の鳴っているボイス。
    pub readouts: Vec<(u64, common::audio_bridge::NativeReadout)>,
    pub voices: Vec<common::audio_bridge::VoiceSnapshot>,
}

/// 1 track が値 (GR など) を表示する内蔵 device の数の上限 (描き溜めの器に写す分。超えた分は その表示だけが出ない)。
pub const MAX_TRACK_METERS: usize = 64;

impl TrackOut {
    pub fn new() -> Self {
        Self {
            track_l: vec![0.0; MAX_FRAMES],
            track_r: vec![0.0; MAX_FRAMES],
            pre_fader_l: vec![0.0; MAX_FRAMES],
            pre_fader_r: vec![0.0; MAX_FRAMES],
            pre_fx_l: vec![0.0; MAX_FRAMES],
            pre_fx_r: vec![0.0; MAX_FRAMES],
            peak_l: 0.0,
            peak_r: 0.0,
            effective_mute: false,
            contributor_soloed: false,
            ancestor_soloed: false,
            readouts: Vec::with_capacity(MAX_TRACK_METERS),
            voices: Vec::with_capacity(crate::graph::voices::MAX_VOICES),
        }
    }

    /// 音もメーターも空にする (確保・解放なし)。
    pub fn silence(&mut self) {
        for buf in [
            &mut self.track_l,
            &mut self.track_r,
            &mut self.pre_fader_l,
            &mut self.pre_fader_r,
            &mut self.pre_fx_l,
            &mut self.pre_fx_r,
        ] {
            buf.fill(0.0);
        }
        (self.peak_l, self.peak_r, self.effective_mute) = (0.0, 0.0, false);
        self.readouts.clear();
        self.voices.clear();
    }

    /// この track の program の表示用の値を写す (track の最後の手の終わり)。
    pub fn capture_meters(&mut self, program: &crate::graph::ChainProgram) {
        capture_readouts(&mut self.readouts, program);
        self.voices.clear();
        let voices = program.voices.iter().find(|vt| vt.dispatched).into_iter().flat_map(|vt| vt.iter());
        let room = self.voices.capacity();
        self.voices.extend(voices.take(room).map(|v| common::audio_bridge::VoiceSnapshot {
            on_beat: v.on_beat,
            on_secs: v.on_secs,
            off_secs: v.off_secs,
        }));
    }
}

impl Default for TrackOut {
    fn default() -> Self {
        Self::new()
    }
}

/// `program` の表示用の値を publish する内蔵 device の値を `dst` へ写す (容量まで)。
pub fn capture_readouts(dst: &mut Vec<(u64, common::audio_bridge::NativeReadout)>, program: &crate::graph::ChainProgram) {
    dst.clear();
    let room = dst.capacity();
    dst.extend(program.natives.iter().filter(|ns| ns.meter).map(|ns| (ns.device_id, ns.readout)).take(room));
}

#[repr(align(64))]
pub struct TrackScratch {
    /// MIDI event ping-pong buffer A. Plugins consume from one and emit
    /// into the other; the worker swaps them between stages.
    pub midi_bus_a: Vec<TimedNoteEvent>,
    pub midi_bus_b: Vec<TimedNoteEvent>,
    /// Stuck-note tracking + queued offs for next buffer.
    pub state: PerTrackState,
    /// r.md #157: 試聴トラックの行で鳴らしているコード (`crate::chord_audition`、固定長)。
    pub chord_audition: crate::chord_audition::ChordAuditionVoices,
    /// PR4.5 sidechain plugin-internal alignment: per-track input delay
    /// applied between instrument output and the fx_chain. Capacity grown
    /// only at edit-time (engine schedule swap) so the RT path stays free
    /// of the allocator. Capacity 0 = no delay (most tracks); a track with
    /// fx_chain sidechain gets its line resized to `Schedule::
    /// input_delay_per_track[track_idx] + 1` (DelayLine spec requires
    /// capacity ≥ delay + 1).
    pub input_delay_line: DelayLine,
    /// E5 (r.md #8): tape (Raw / Repitch) mode の **連続 source 位置の積分器の pool**
    /// ([`crate::audio_clip_renderer::TapeCursor`]、同時に鳴る発音ごとに 1 本。 発音キーと出力位置の
    /// 連続で引き当てるので track の event 数に上限は無い)。 Repitch は `event_local × ratio`
    /// で絶対位置を毎 buffer 再計算していたため tempo automation で ratio が変わると
    /// 位置が跳んで click した。 contiguous 再生では ratio を積分 (= 連続)、
    /// seek/schedule 変化 (event_local 不連続) では再 anchor して click を防ぐ。
    /// 起動時に `MAX_TAPE_STREAMS_PER_TRACK` ぶん pre-alloc し RT で再確保しない。
    pub repitch_accum: Vec<crate::audio_clip_renderer::TapeCursor>,
    /// r.md #40: この track の stretch engine pool。 引き当ては位置ではなく
    /// **`RenderedEvent::stream_key`** で行う (`acquire_engine`)。
    /// 1 個 ~1 MB なので **確保は off-thread** で行い、
    /// RT は配送された物を `push` するだけ (`Vec` は容量
    /// `MAX_STRETCH_ENGINES_PER_TRACK` ぶん予約済なので push で再確保しない =
    /// 既に走行中のエンジンを触らずに増やせる)。
    pub stretch_engines: Vec<crate::stretch_engine::StretchEngine>,
    /// スペクトル経路の per-event 出力バッファ (fade / gain / pan を掛ける前)。
    pub stretch_out_l: Vec<f32>,
    pub stretch_out_r: Vec<f32>,
    /// `render_audio_events` が buffer ごとに増やす連番。 同じ buffer 内で
    /// 2 つの発音が同じ stretch engine を掴むのを防ぐ (`acquire_engine`)。
    pub clip_render_seq: u64,
    /// Per-sample volume gain ramp for the buffer about to be processed.
    /// `MAX_FRAMES` long, allocated once at construction and overwritten
    /// in place every buffer by `fill_track_param_ramps`. The fx-chain
    /// post-process loop reads this to apply sample-accurate volume
    /// automation. When the track has no `Volume` lane (or the lane is
    /// disabled), the buffer is filled with the constant
    /// `track.volume`.
    pub volume_per_sample: Vec<f32>,
    /// Per-sample pan ramp, same lifecycle as `volume_per_sample`.
    /// Range `-1.0..=1.0` (left..right). Default constant fill is
    /// `track.pan`.
    pub pan_per_sample: Vec<f32>,
}

impl TrackScratch {
    pub fn new() -> Self {
        Self {
            midi_bus_a: Vec::with_capacity(MAX_EVENTS),
            midi_bus_b: Vec::with_capacity(MAX_EVENTS),
            // capacity は発音台帳の上限 `note_ledger::MAX_SOUNDING` (= `MAX_EVENTS`) と
            // 一致させる。 `queue_all_notes_off` は台帳の全件を `pending_offs` へ積むので、
            // ここをそれ未満にすると RT realloc が起きる。
            state: PerTrackState::with_capacity(MAX_EVENTS),
            chord_audition: crate::chord_audition::ChordAuditionVoices::default(),
            // 遅延が要る track の線は schedule と同じ便で off-thread 確保して届く
            // (`RtBundle::input_delay_replacements`)。全 track に先回りで 1 秒ぶん持たせない
            // (`docs/plan_unbounded_tracks.md` §2.2)。
            input_delay_line: DelayLine::with_capacity(0),
            repitch_accum: vec![
                crate::audio_clip_renderer::TapeCursor::IDLE;
                crate::audio_clip_renderer::MAX_TAPE_STREAMS_PER_TRACK
            ],
            // 実体 (= 高価なエンジン) は off-thread で作って配送される。 ここでは
            // 容量だけ予約しておき、RT の `push` が再確保しないことを保証する。
            stretch_engines: Vec::with_capacity(
                crate::audio_clip_renderer::MAX_STRETCH_ENGINES_PER_TRACK,
            ),
            stretch_out_l: vec![0.0; MAX_FRAMES],
            stretch_out_r: vec![0.0; MAX_FRAMES],
            clip_render_seq: 0,
            volume_per_sample: vec![1.0; MAX_FRAMES],
            pan_per_sample: vec![0.0; MAX_FRAMES],
        }
    }
}

impl Default for TrackScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// per-track の入力遅延線 (サイドチェインの揃え) を新しい schedule の遅延に合わせる (bundle の install 時)。
/// RT: 確保・解放なし。
///
/// - `old_delays[i] == 0` (または無い) の track のリングは止まっていたので、中身は古い音 (前 project の音も含む)。
///   読み出す前に 0 にする。
/// - 容量が足りない行は off-thread で確保済みの `replacements[i]` と swap する (旧 line は bundle 側で off-thread
///   drop)。走っていたリングならその過去を写す — 写さないと新しい遅延の長さぶん無音が挟まる。
/// - 遅延の無い track は読まないので触らない (全 track を memset しない)。
pub(crate) fn install_input_delay_lines(
    scratch: &mut [TrackScratch],
    old_delays: &[u32],
    new_delays: &[u32],
    replacements: &mut [Option<DelayLine>],
) {
    for (i, (s, &d)) in scratch.iter_mut().zip(new_delays).enumerate() {
        if d == 0 {
            continue;
        }
        let running = old_delays.get(i).is_some_and(|&o| o > 0);
        match replacements.get_mut(i).and_then(Option::as_mut) {
            Some(line) if s.input_delay_line.capacity() < line.capacity() => {
                if running {
                    line.carry_history_from(&s.input_delay_line);
                }
                std::mem::swap(&mut s.input_delay_line, line);
            }
            _ if !running => s.input_delay_line.reset(),
            _ => {}
        }
    }
}

/// r.md #131: 新しい schedule で無効 (`Pass1Role::Disabled`) になった行の scratch を無音にする (schedule を差し込む
/// 瞬間、audio thread)。無効トラックの行は誰も書かない (手も op も無い) ので、無効になった瞬間に 1 回消せば以後ずっと
/// 無音 — メーター / Global Sampler / 並べ替えで同じ行に来た別トラックが前の音を読まない。旧 schedule でも無効だった
/// 行は既に無音なので触らない (定常の差し込みで全無効行を毎回 fill しない)。
///
/// 鳴っている音は止める予約にし、発音台帳 (`PerTrackState::active_notes`) は空にする ([`queue_notes_off`])。
/// - 読み込み待ちで外れた行 (`Song::executable_mask`) は plugin が載ったまま凍るので、外れている間に来るはずだった
///   note-off が出ないと、戻った後に鳴りっぱなしになる。予約した Off は戻った最初の buffer 頭で届く。
/// - 台帳を残すと戻ったとき「まだ鳴っている」ことになり、跨いでいる note を追わない。無効化で host から降りて
///   載せ直した plugin には On が届いていないので、追い直しが要る (予約した Off は知らない voice への Off で無害)。
///
/// 出力の器は呼び側が持つので、行ごとに `silence_out(行)` で消させる。
///
/// RT 安全: 事前確保済みの buffer への fill と、容量内の push / 容量を保つ clear のみ。
pub(crate) fn silence_disabled_rows(
    scratch: &mut [TrackScratch],
    old_programs: &[crate::graph::ChainProgram],
    new_programs: &[crate::graph::ChainProgram],
    mut silence_out: impl FnMut(usize),
) {
    use crate::graph::program::Pass1Role;
    for (i, (s, p)) in scratch.iter_mut().zip(new_programs).enumerate() {
        let was_disabled = old_programs.get(i).is_some_and(|o| o.pass1_role == Pass1Role::Disabled);
        if p.pass1_role != Pass1Role::Disabled || was_disabled {
            continue;
        }
        silence_out(i);
        queue_notes_off(s);
    }
}

/// 行の列 1 本の成長便 ([`ScratchGrowth`] の部品)。
///
/// `rows` = index `base..base + rows.len()` の行 (off-thread で確保)。容量は `base + rows.len()` 以上
/// (= 伸ばした後の総本数) で、RT はその容量の中で既存の行を並べ直して差し込む。**全本数ぶんを毎回
/// 作り直さない** — 200 本の曲で 1 本足すたびに 200 本ぶん確保しないため。
pub struct RowGrowth<T> {
    pub base: usize,
    pub rows: Vec<T>,
}

impl<T> RowGrowth<T> {
    /// index `base..total` の行を持つ便 (off-thread)。
    #[must_use]
    pub fn new(base: usize, total: usize, make: fn() -> T) -> Self {
        let mut rows = Vec::with_capacity(total);
        rows.extend((base..total).map(|_| make()));
        Self { base, rows }
    }

    fn end(&self) -> usize {
        self.base + self.rows.len()
    }

    /// audio thread: `scratch` を `end()` 本まで伸ばす。既存の行 (走行状態: 入力遅延のリング / stretch
    /// engine / 鳴っているノート) は要素ごと move で保ち、便の行のうち既存と重なる分は捨てる側へ回す。
    /// 戻り値 = 押し出した Vec (空か、重なって要らなくなった行。recycle で off-thread に落とす)。
    ///
    /// RT 安全: swap / 容量内の extend / rotate だけ (確保・解放なし)。便の base が既存の本数より
    /// 先にある (= 間の便が失われた) ときだけは差し込めないので、便をそのまま返す。
    pub fn install_into(mut self, scratch: &mut Vec<T>) -> Vec<T> {
        let (s, base, len) = (scratch.len(), self.base, self.rows.len());
        if s >= base + len || s < base || self.rows.capacity() < base + len {
            debug_assert!(s >= base, "成長便の間が抜けている (base {base} > 既存 {s})");
            return self.rows;
        }
        // 既存と重なる行 (`base..s`) は既存の走行状態を便の側へ移し、便の新品を既存の側へ退避する。
        for j in 0..s - base {
            std::mem::swap(&mut scratch[base + j], &mut self.rows[j]);
        }
        let head = base;
        self.rows.extend(scratch.drain(..head));
        self.rows.rotate_left(len);
        std::mem::swap(scratch, &mut self.rows);
        self.rows
    }

    /// `self` (新しい便) が `older` (古い便) を畳み込む (`RtBundle::supersede`、RT 上で呼ばれる)。
    /// publish 側は本数を順に配送するので `older` の行の直後が `self` の行 — 連結して `base` を古い便に
    /// 揃える (容量は伸ばした後の総本数なので確保は起きない)。`older` には空の Vec が残る。
    pub fn absorb_older(&mut self, older: &mut Self) {
        if self.base <= older.base {
            return; // 新しい便が古い便の範囲を含む (テストの全本数便)。古い便は捨てる。
        }
        if older.end() != self.base || self.rows.capacity() < older.base + older.rows.len() + self.rows.len() {
            debug_assert!(false, "成長便の並びが連続していない (古い便 {}..{} / 新しい便 base {})", older.base, older.end(), self.base);
            return;
        }
        let n = self.rows.len();
        self.rows.append(&mut older.rows);
        self.rows.rotate_left(n);
        self.base = older.base;
    }
}

/// `dst` へ `src` を足す (短い方の長さまで)。
pub fn add_into(dst: &mut [f32], src: &[f32]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d += *s;
    }
}

/// 1 ブロックで生で弾くトラックの一覧 (`engine::pipeline`)。
#[derive(Default)]
pub struct LiveTracks {
    /// 札を取らずに置いた `Process` の手。
    pub held: Vec<HeldJob>,
    /// デバイス入力をチェーンの入口へ足すトラック。
    pub monitored: Vec<u32>,
}

/// 札を取らずに置いた `Process` の手。
#[derive(Clone, Copy)]
pub struct HeldJob {
    pub track: u32,
    pub job: u32,
    /// デバイス入力をモニターしている = 出す回の入力が届くまで走らせない。`false` = 1 ブロック前に走らせる。
    pub monitor: bool,
}

/// per-track の器の **成長便** (`RtBundle::scratch_growth`、`docs/plan_unbounded_tracks.md` §2.1): 走行状態と、描き溜める
/// ブロックごとの出力。
pub struct ScratchGrowth {
    /// ブロックごとの [`LiveTracks`] (全トラックを入れられる大きさ)。
    pub live: [LiveTracks; BLOCK_SLOTS],
    pub runs: RowGrowth<TrackScratch>,
    pub outs: [RowGrowth<TrackOut>; BLOCK_SLOTS],
}

impl ScratchGrowth {
    /// index `base..total` の行を持つ便 (off-thread)。
    #[must_use]
    pub fn new(base: usize, total: usize) -> Self {
        Self {
            live: std::array::from_fn(|_| LiveTracks { held: Vec::with_capacity(total), monitored: Vec::with_capacity(total) }),
            runs: RowGrowth::new(base, total, TrackScratch::new),
            outs: std::array::from_fn(|_| RowGrowth::new(base, total, TrackOut::new)),
        }
    }

    /// audio thread: 走行状態と全 slot の出力を伸ばす。戻り値 = 押し出した物 (recycle で off-thread に落とす)。
    /// RT 安全: [`RowGrowth::install_into`]。
    pub fn install_into<'a>(self, runs: &mut Vec<TrackScratch>, outs: impl Iterator<Item = &'a mut Vec<TrackOut>>) -> Self {
        let mut outs = outs;
        Self {
            live: self.live,
            runs: RowGrowth { base: 0, rows: self.runs.install_into(runs) },
            outs: self.outs.map(|g| match outs.next() {
                Some(rows) => RowGrowth { base: 0, rows: g.install_into(rows) },
                None => g,
            }),
        }
    }

    /// [`RowGrowth::absorb_older`] を全部の列へ。
    pub fn absorb_older(&mut self, older: &mut Self) {
        self.runs.absorb_older(&mut older.runs);
        for (mine, theirs) in self.outs.iter_mut().zip(&mut older.outs) {
            mine.absorb_older(theirs);
        }
    }
}

/// mixer strip を出力に in-place 適用する: per-sample の pan (中央 0 dB の等パワー則、
/// `common::audio_render::pan_gains`) と volume ramp (`volume_per_sample` / `pan_per_sample`、 事前に
/// `fill_track_param_ramps` が埋めた値) を `track_l/r` に掛け、 peak meter を
/// 更新する。 leaf (`process_track_owned`) と bus (`run_group_fx_chain`) の
/// 2 箇所にほぼ同文でインライン展開されていた処理の単一実装
/// (`docs/plan_arch_refactor.md` §5)。
///
/// mute の規則 (両呼び出し元共通):
/// - `muted` (明示 mute) は出力を完全にゼロ化 — dry / send / sidechain の
///   どこにも流さない。
/// - `effective_mute` (solo による除外を含む) は **meter だけ** dark にする。
///   信号自体は `track_l/r` に残す — solo された return への send や
///   sidechain tap はミュート対象からも読めるのが Ableton 準拠の挙動。
///
/// RT-safe: in-place 書き込みのみ、確保・ロックなし。
pub fn apply_strip(out: &mut TrackOut, vols: &[f32], pans: &[f32], n: usize, muted: bool, effective_mute: bool) {
    let n = n.min(out.track_l.len()).min(out.track_r.len()).min(vols.len()).min(pans.len());
    out.effective_mute = effective_mute;
    // pan 則の SSoT は `common::audio_render::pan_gains` (audio event の pan も同じ式)。
    let (track_l, track_r) = (&mut out.track_l[..n], &mut out.track_r[..n]);
    let (vols, pans) = (&vols[..n], &pans[..n]);
    (out.peak_l, out.peak_r) = match common::audio_render::constant_pan_gains(pans) {
        Some(g) => strip_gains(track_l, track_r, vols, |_| g),
        None => strip_gains(track_l, track_r, vols, |i| common::audio_render::pan_gains(pans[i])),
    };
    if muted {
        out.track_l[..n].fill(0.0);
        out.track_r[..n].fill(0.0);
    }
    if effective_mute {
        out.peak_l = 0.0;
        out.peak_r = 0.0;
    }
}

/// [`apply_strip`] の本体: `track_l/r[i]` に pan `pan_at(i)` × volume `vols[i]` を掛け、(L, R) の peak を返す。
/// pan が一定の buffer と動く buffer で別々に単態化させる (一定なら三角関数がループから消える)。
#[inline(always)]
fn strip_gains(track_l: &mut [f32], track_r: &mut [f32], vols: &[f32], pan_at: impl Fn(usize) -> (f32, f32)) -> (f32, f32) {
    let mut peak_l = 0.0_f32;
    let mut peak_r = 0.0_f32;
    for (i, ((tl, tr), &vol)) in track_l.iter_mut().zip(track_r.iter_mut()).zip(vols).enumerate() {
        let (pan_l, pan_r) = pan_at(i);
        let gain_l = pan_l * vol;
        let gain_r = pan_r * vol;
        let l = *tl * gain_l;
        let r = *tr * gain_r;
        *tl = l;
        *tr = r;
        if l.abs() > peak_l {
            peak_l = l.abs();
        }
        if r.abs() > peak_r {
            peak_r = r.abs();
        }
    }
    (peak_l, peak_r)
}

/// フェーダーを掛けない strip (`ChainProgram::fader == false` = 焼き込みの `RenderScope::Sources` / `PostFx`): 音はそのまま残し、
/// peak だけを測る。volume / pan / mute / solo はフェーダーの段なので掛けない。
///
/// RT-safe: in-place 読み取りのみ、確保・ロックなし。
pub fn pass_strip(scratch: &mut TrackOut, n: usize) {
    let n = n.min(scratch.track_l.len()).min(scratch.track_r.len());
    scratch.effective_mute = false;
    scratch.peak_l = common::meter::compute_block_peak(&scratch.track_l[..n]);
    scratch.peak_r = common::meter::compute_block_peak(&scratch.track_r[..n]);
}

/// 鳴っている全 note を「次の drain (= 各 track の process 冒頭、frame 0)」で出す
/// NoteOff として予約し、追跡集合を空にする。
///
/// **stuck note を防ぐ全経路が共有する唯一の実装。** live は Stop / loop wrap / seek
/// (ブロックの頭、[`crate::engine::pipeline`])、書き出しは走査が
/// `write_end` を越えた瞬間 (= live の Stop に対応する点) で通る。手写しすると
/// どれかが必ず漏れ、跳び越された Off が二度と emit されず note が鳴り続ける。
///
/// RT-safe: 行ごとの [`queue_notes_off`] を参照。
pub fn queue_all_notes_off(scratch: &mut [TrackScratch]) {
    for s in scratch.iter_mut() {
        queue_notes_off(s);
    }
}

/// 1 行ぶんの [`queue_all_notes_off`]。r.md #131: 実行から外れる行 ([`silence_disabled_rows`]) も通る — 外れている
/// 行は process されない (= `pending_offs` を drain しない) ので、予約は戻った最初の buffer の frame 0 で出る。
///
/// RT-safe: 台帳 (`active_notes`、`note_ledger::MAX_SOUNDING` でクランプ) は process される間にしか増えず、process は
/// 冒頭で `pending_offs` を drain するので、`pending_offs` + 台帳は `pending_offs` の確保量 (同じ量) を超えない。
/// それでも push が再確保しないよう容量で打ち切る。
pub(crate) fn queue_notes_off(s: &mut TrackScratch) {
    let state = &mut s.state;
    for note in state.active_notes.iter() {
        if state.pending_offs.len() < state.pending_offs.capacity() {
            state.pending_offs.push((note.voice_id, note.key));
        }
    }
    state.active_notes.clear();
    // 試聴の和音は自分の予約で持つ (台帳が満杯でも `pending_offs` の容量で捨てない。`chord_audition::drain_release`)。
    s.chord_audition.release_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 行の同一性の目印に `clip_render_seq` を使う (走行状態を持つ行が入れ替わっていないかを見る)。
    fn tag(rows: &mut [TrackScratch], from: u64) {
        for (i, r) in rows.iter_mut().enumerate() {
            r.clip_render_seq = from + i as u64;
        }
    }

    fn tags(rows: &[TrackScratch]) -> Vec<u64> {
        rows.iter().map(|r| r.clip_render_seq).collect()
    }

    fn row_growth(base: usize, total: usize) -> RowGrowth<TrackScratch> {
        RowGrowth::new(base, total, TrackScratch::new)
    }

    fn existing(n: usize) -> Vec<TrackScratch> {
        let mut rows: Vec<TrackScratch> = (0..n).map(|_| TrackScratch::new()).collect();
        tag(&mut rows, 1);
        rows
    }

    #[test]
    fn 成長便は既存の行を動かさずに後ろへ足す() {
        let mut scratch = existing(2);
        let mut g = row_growth(2, 5);
        tag(&mut g.rows, 30);
        let retired = g.install_into(&mut scratch);
        assert_eq!(tags(&scratch), [1, 2, 30, 31, 32]);
        assert!(retired.is_empty());
    }

    #[test]
    fn 既存と重なる便の行は捨て側へ回して既存の行を残す() {
        let mut scratch = existing(3);
        let mut g = row_growth(0, 4);
        tag(&mut g.rows, 10);
        let retired = g.install_into(&mut scratch);
        assert_eq!(tags(&scratch), [1, 2, 3, 13]);
        assert_eq!(tags(&retired), [10, 11, 12]);
    }

    #[test]
    fn 畳み込んだ便は古い便の行から順に並ぶ() {
        let mut older = row_growth(1, 3);
        tag(&mut older.rows, 11);
        let mut newer = row_growth(3, 4);
        tag(&mut newer.rows, 13);
        newer.absorb_older(&mut older);
        assert!(older.rows.is_empty());

        let mut scratch = existing(1);
        let retired = newer.install_into(&mut scratch);
        assert_eq!(tags(&scratch), [1, 11, 12, 13]);
        assert!(retired.is_empty());
    }
}
