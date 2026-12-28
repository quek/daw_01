//! 合成のレンダリング — 塊クエリ + フレーズ単位の歌声 (と読み上げ) を、曲 1 本の buffer に mix する。
//! 設計と実測は docs/plan_rmd_75_voicevox_phrase.md。
//!
//! **synth thread (非 RT) からだけ呼ばれる**。ここに RT 制約は無いのでヒープ確保・
//! ログ・HTTP すべて可。RT 側 (audio half) に足したのは quiescence epoch の
//! atomic RMW 2 回だけ。
//!
//! ## 描く順
//!
//! 1. [`PhraseRenderer::place_cached`] — 頼まずに揃う分 (メモリ / ディスクのキャッシュ) を全部置く。
//! 2. [`PhraseRenderer::draw`] — 残りを 1 件ずつエンジンに頼んで置く。
//!
//! 位置の順に混ぜて処理すると、1 件を頼んでいる間 (0.27 のクエリは 1 本に数秒) その後ろが、キャッシュにあるのに鳴らない。
//!
//! ## 位置計算はすべて「曲の sample 位置」1 つの空間で行う
//!
//! 塊クエリの frame 空間は「どの frame を切り出すか」を決めるためだけに使い、
//! 配置・継ぎ目・note offset には**一切使わない**。こうすると、キャッシュ hit で
//! 塊クエリを持っていないフレーズも miss のフレーズと**完全に同じ式**で置ける。

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;

use common::plugin_metadata::NoteMetadata;
use common::voicevox::{OUTPUT_SAMPLE_RATE, REST_FRAMES, frames_to_samples};
use common::voicevox_cache::{CacheKey, key_for_sing_phrase, key_for_talk};
use common::voicevox_frame_query::FrameQuery;
use common::voicevox_phrase::{
    ChunkQuery, PHRASE_PAD_FRAMES, Phrase, build_chunk_query, group_into_chunks, split_into_phrases,
};

use super::voicevox::{Drawn, SynthResult, TalkSynthSpec, sing_place_samples, talk_place_samples};
use super::voicevox_synth::{Engine, SynthError, Unfinished};

/// 残す範囲の端 ([`Placement::keep`]) に掛けるフェードの**全長** (端を中心に前後半分ずつ)。
/// 端は隣のフレーズの note の始まり / 終わり = このフレーズの WAV では無音のはずの所だが、
/// 残った微小な音をいきなり切らない。
const EDGE_FADE_SECS: f64 = 0.005;

/// 完成 buffer を `ArcSwapOption` へ publish する最短間隔。
const PUBLISH_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 500 });

/// 最終 publish で buffer プールの空きを待つ上限。超えたら `Vec` を 1 本新規確保する
/// (synth thread は非 RT なので確保してよい。ここで無限に待つと job が終わらず
/// `done_gen` が進まず、bounce / 書き出しが止まる)。
const FINAL_PUBLISH_WAIT: Duration = Duration::from_secs(1);

/// 合成の入力 1 回ぶん。
pub(super) struct SynthJob {
    pub(super) bpm: f32,
    /// 塊 (= 1 クエリ) の長さ (秒)。GUI の設定から来る (クランプ済み)。
    pub(super) chunk_secs: f32,
    /// 歌の全 note。
    pub(super) entries: Vec<NoteMetadata>,
    /// 読み上げ。
    pub(super) talk: Vec<TalkSynthSpec>,
    /// 何回目の入力か ([`Drawn::generation`])。
    pub(super) generation: u64,
    pub(super) submitted: Instant,
}

/// decode 済みの声 (synth thread が job をまたいで持つ)。これが「1 ノート編集 = 変えていないフレーズは
/// decode すらしない」を成立させる。
///
/// 入っているのは合成したままの声 (端のトリムもフェードも**掛けていない**)。トリム量は隣接フレーズの拍に
/// 依存するので、掛けてから憶えると隣を編集しただけで miss する。
pub(super) type MemoryCache = HashMap<CacheKey, Arc<Vec<f32>>>;

/// 配置の決まった声 1 つ (歌のフレーズ / 読み上げ)。
struct PlacedVoice {
    /// [`MemoryCache`] と共有する (同じ実体を 2 度持たない)。
    samples: Arc<Vec<f32>>,
    placement: Placement,
}

/// フレーズ (または talk 発話) を曲 sample 空間に置くための情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Placement {
    /// WAV の sample 0 が来る曲 sample 位置 (符号付き。曲頭より手前なら負)。
    pub place: i64,
    /// WAV の長さ (sample)。
    pub len: i64,
    /// 残す曲 sample 範囲。
    pub keep: Range<i64>,
    /// 先頭 / 末尾にフェードを掛けるか (= その側に隣接フレーズがあるか)。
    pub fade_in: bool,
    pub fade_out: bool,
}

/// フレーズの配置と残す範囲を **曲 sample 空間だけ**で決める純粋関数。
///
/// 残すのは「手前のフレーズの終わりから、次のフレーズの頭まで」。間の休符は**両方のフレーズが
/// 持ち、そこでは足し合わせる** (手前の語尾と、次の出だしの子音や息)。どちらの WAV も相手の声は
/// 無音にして合成してあるので ([`FrameQuery::cut`])、声は二重に鳴らない。休符の途中で切り替えると、
/// 語尾か出だしのどちらかが欠ける。塊をまたぐ所も同じ扱い。
///
/// 休符の中の息は両方が持つので、塊ごと合成するより約 3 dB 大きい (0.27.0)。手前のフレーズだけに持たせると、
/// 波音リツのソングで逆に 5〜9 dB 減り、次の出だしの子音も最大 5 dB 変わる。
///
/// `span_frames` は単体 query の「先頭 note の開始 〜 末尾 note の終端」frame 数。
#[must_use]
pub(super) fn phrase_window(
    start_beat: f64,
    span_frames: i64,
    prev_end_beat: Option<f64>,
    next_start_beat: Option<f64>,
    bpm: f32,
    sr: u32,
) -> Placement {
    let spb = f64::from(sr) * 60.0 / f64::from(bpm.max(0.001));
    // 単体 query の frame 0 が来る曲 sample (負にもなる)。
    let head = sing_place_samples(start_beat, bpm, sr);
    let rest_s = frames_to_samples(f64::from(REST_FRAMES), sr).round() as i64;
    let pad_s = frames_to_samples(PHRASE_PAD_FRAMES as f64, sr).round() as i64;
    // 合成 WAV の sample 0 = 「先頭 note の pad 手前」。塊クエリの端 rest を
    // PHRASE_PAD_FRAMES にしたので、これはどのフレーズでも成立する (クランプ不要)。
    //
    // 位置は f64 → i64 の飽和キャスト由来なので、壊れた project の巨大な `start_beat`
    // でも panic しないよう saturating で回す (旧 `mix_placed_groups` と同じ配慮)。
    let place = head.saturating_add(rest_s).saturating_sub(pad_s);
    let len = frames_to_samples(
        (span_frames.saturating_add(2 * PHRASE_PAD_FRAMES)) as f64,
        sr,
    )
    .round() as i64;
    let end = place.saturating_add(len);

    let at = |beat: f64| (beat * spb).round() as i64;
    let keep_start = prev_end_beat.map_or(place, |pe| at(pe).max(place));
    let keep_end = next_start_beat.map_or(end, |ns| at(ns).min(end));
    Placement {
        place,
        len,
        keep: keep_start..keep_end,
        fade_in: keep_start > place,
        fade_out: keep_end < end,
    }
}

/// r.md #87: `place` から書き始める item が、どの sample で打ち切られるか。
///
/// `bounds` は昇順のセル区間の境界 (= 各セルの中身が始まる sample)。自分の開始位置
/// より後ろにある最初の境界がそれ。境界が無ければ [`i64::MAX`] (= 無制限)。
/// **アレンジの item も同じ関数で解ける** — 開始位置が全境界より手前なので先頭の
/// 境界が返る (= セル区間の手前で止まる)。
#[must_use]
fn region_end(bounds: &[i64], place: i64) -> i64 {
    bounds.iter().copied().find(|&b| b > place).unwrap_or(i64::MAX)
}

/// 端のフェードの半幅 (sample)。残す範囲の端を中心に前後この長さのランプになる。
fn fade_half(sr: u32) -> i64 {
    (EDGE_FADE_SECS * 0.5 * f64::from(sr)).round().max(1.0) as i64
}

/// 曲 sample 位置 `t` におけるこのフレーズのゲイン (残す範囲の端を中心とする長さ `2 * xf` の
/// 線形ランプ)。
fn edge_gain(t: i64, keep: &Range<i64>, fade_in: bool, fade_out: bool, xf: i64) -> f32 {
    let span = (2 * xf) as f32;
    let mut g = 1.0f32;
    if fade_in {
        g *= (((t - (keep.start - xf)) as f32) / span).clamp(0.0, 1.0);
    }
    if fade_out {
        g *= ((((keep.end + xf) - t) as f32) / span).clamp(0.0, 1.0);
    }
    g
}

/// 声 1 つを song-absolute buffer へ加算する。
///
/// `place` が負なら曲頭より手前を切り落とす (**ずらさない**)。重なりは加算。
/// 書く範囲は `keep` + フェードのある側だけ `xf` (ランプの外側の半分)。
fn mix_voice(buf: &mut Vec<f32>, voice: &PlacedVoice, xf: i64) {
    let (samples, p) = (&voice.samples, &voice.placement);
    // 位置は f64 → i64 の飽和キャスト由来なので saturating で回す (壊れた project の
    // 巨大な start_beat でも panic させない)。
    let lo = if p.fade_in { p.keep.start.saturating_sub(xf) } else { p.keep.start }.max(p.place).max(0);
    let hi = if p.fade_out { p.keep.end.saturating_add(xf) } else { p.keep.end }
        .min(p.place.saturating_add(samples.len() as i64));
    if hi <= lo {
        return;
    }
    if buf.len() < hi as usize {
        buf.resize(hi as usize, 0.0);
    }
    for t in lo..hi {
        buf[t as usize] += samples[(t - p.place) as usize] * edge_gain(t, &p.keep, p.fade_in, p.fade_out, xf);
    }
}

/// 公開中の buffer を `None` に戻す (= 無音)。**`ArcSwapOption::store(None)` を直接
/// 呼んではいけない。**
///
/// arc-swap 1.9.1 の `store` は `drop(self.swap(val))` (`src/lib.rs`) で、`Debt::pay_all`
/// の直後に **writer 自身が旧 `Arc` を即座に drop する**。store と同時に走っていた
/// `process()` の `Guard` は debt を払われて所有者になっているので、そのまま RT が
/// 最後の所有者になり、**audio thread 上で数十 MB の解放**が起きる
/// ([`PhraseRenderState::reclaim`] の doc と同じ理由)。
///
/// ここでは `swap` で旧 `Arc` を手元に取り、RT の quiesce を確認して
/// [`Arc::try_unwrap`] が通ってから (= writer が唯一の所有者になってから) 解放する。
/// 待ちは有界 (`FINAL_PUBLISH_WAIT`)。**非 RT スレッドからのみ呼ぶこと。**
pub(super) fn clear_published(result_arc: &ArcSwapOption<SynthResult>, rt_epoch: &AtomicU64) {
    let Some(prev) = result_arc.swap(None) else {
        return;
    };
    let e = rt_epoch.load(Ordering::Acquire);
    release_when_quiesced(prev, e, rt_epoch);
}

/// swap で手元に取った旧 `Arc` を、**writer スレッド上で**解放されるように手放す。
///
/// `e` は swap の**直後**に読んだ epoch。偶数なら swap の瞬間に走っていた `process()` は
/// 無いので即座に安全、奇数なら epoch が `e` から変化した時点で安全。所有権の判定自体は
/// [`Arc::try_unwrap`] が担い、失敗している間は手放さない (手放すと RT が最後の所有者に
/// なり、audio thread 上で数十 MB の解放が起きる)。
///
/// 待ちは有界 (`FINAL_PUBLISH_WAIT`)。**非 RT スレッドからのみ呼ぶこと。**
pub(super) fn release_when_quiesced<T>(mut arc: Arc<T>, e: u64, rt_epoch: &AtomicU64) {
    let deadline = Instant::now() + FINAL_PUBLISH_WAIT;
    loop {
        if e.is_multiple_of(2) || rt_epoch.load(Ordering::Acquire) != e {
            match Arc::try_unwrap(arc) {
                // writer が唯一の所有者だった = 解放はこのスレッド (非 RT) で起きる。
                Ok(_) => return,
                Err(back) => arc = back,
            }
        }
        if Instant::now() >= deadline {
            tracing::warn!(
                "VoicevoxBuiltin: 差し替えた旧 buffer の quiesce 待ちが上限を超えた (解放先が RT になり得る)"
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// テスト用: 配置済み wav 群を 1 本の song-absolute buffer へ加算する
/// (= [`MixBuffer`] と同じ規則。`keep` = 全域・フェード無し)。
///
/// 旧 `voicevox::mix_placed_groups` を置き換えるもので、r.md #39 の配置契約
/// (「`place` が負なら曲頭より手前を **ずらさずに** 捨てる」「重なりは加算」) の
/// 回帰テストがこれを通る。本番の mix は [`PhraseRenderState::apply_pending`]。
#[cfg(test)]
pub(super) fn mix_placed_for_test(placed: &[(i64, Vec<f32>)]) -> Vec<f32> {
    let total = placed
        .iter()
        .map(|(p, s)| p.saturating_add(s.len() as i64).max(0) as usize)
        .max()
        .unwrap_or(0);
    let mut buf = vec![0.0f32; total];
    for (place, samples) in placed {
        let len = samples.len() as i64;
        let placement =
            Placement { place: *place, len, keep: *place..(*place + len), fade_in: false, fade_out: false };
        let voice = PlacedVoice { samples: Arc::new(samples.clone()), placement };
        mix_voice(&mut buf, &voice, fade_half(OUTPUT_SAMPLE_RATE));
    }
    buf
}

/// 曲全体の mono buffer を **差分で**組み立てる器。長さは job 開始時に確定し、
/// talk がはみ出したときだけ `resize` で伸ばす。`applied` までは加算済み。
struct MixBuffer {
    buf: Vec<f32>,
    applied: usize,
    /// publish で貸し出し中の buffer が返ってくるまでの控え。最大 2 本。
    pool: Vec<Vec<f32>>,
}

impl MixBuffer {
    /// 回収した `SynthResult` の buffer をプールへ返す (最大 2 本)。
    /// `samples` が他所と共有されていれば諦めてそのまま drop する
    /// (呼び出し側が唯一の所有者になったあとに呼ぶので、通常は起きない)。
    fn recycle(&mut self, res: SynthResult) {
        let Ok(mut v) = Arc::try_unwrap(res.samples) else {
            return;
        };
        v.clear();
        if self.pool.len() < 2 {
            self.pool.push(v);
        }
    }

    fn new(total: usize) -> Self {
        Self {
            buf: vec![0.0; total],
            applied: 0,
            // 初回 publish 用に空 Vec を 2 本積んでおく (writer 側の確保、RT には無関係)。
            pool: vec![Vec::new(), Vec::new()],
        }
    }
}

/// 積み上がった結果。進捗の集計 (`pending` / `total` / `pending_clips`) と mix / publish を持つ。
pub(super) struct PhraseRenderState {
    voices: Vec<PlacedVoice>,
    mix: MixBuffer,
    /// publish 済みで RT がまだ触っているかもしれない `Arc` と、store 直後の epoch。
    retired: Vec<(Arc<SynthResult>, u64)>,
    last_publish: Instant,
    total: u32,
    done: u32,
    /// clip id → その clip に残っている仕事 (フレーズ / talk 発話) の数。
    outstanding_clips: HashMap<u32, u32>,
    note_offsets: HashMap<u32, u64>,
    /// r.md #87: `セルの clip_id → 仮想区間の原点 (拍)`。metadata から拾った値を
    /// そのまま `SynthResult` へ渡す (再生側の読み出し写像)。
    cell_bases: HashMap<u32, f64>,
    /// r.md #87: アレンジのタイムラインが読んでよい上限 (buffer sample)。
    arrangement_limit_sample: u64,
    /// 誰が、どの入力を描いているか ([`Drawn::voices`] は publish のときに決まる)。
    drawn: Drawn,
    samples_per_beat: f64,
    xf: i64,
    /// audio half と共有する RT quiescence epoch。**`Drop` でも使う**ので所有する
    /// (job が途中で捨てられても `retired` を RT に押し付けないため)。
    rt_epoch: Arc<AtomicU64>,
}

impl Drop for PhraseRenderState {
    /// job がどう終わっても (完了 / supersede / engine 未到達 / shutdown)、
    /// `retired` に残った `Arc` は **writer スレッド上で**解放されるように畳む。
    ///
    /// ここを素の `Vec` の drop に任せると、RT の Guard が debt を払われて生きている
    /// 場合に RT が最後の所有者になり、audio thread 上で数十 MB の解放が起きる。
    fn drop(&mut self) {
        for (arc, e) in std::mem::take(&mut self.retired) {
            release_when_quiesced(arc, e, &self.rt_epoch);
        }
    }
}

impl PhraseRenderState {
    /// 未完了フレーズ数 (talk の 1 発話も 1 件)。
    #[must_use]
    pub(super) fn pending(&self) -> u32 {
        self.total.saturating_sub(self.done)
    }

    /// この job の総フレーズ数。
    #[must_use]
    pub(super) fn total(&self) -> u32 {
        self.total
    }

    /// 未完了の仕事が掛かっている clip id (昇順・重複なし)。
    #[must_use]
    pub(super) fn pending_clips(&self) -> Vec<u32> {
        let set: BTreeSet<u32> = self.outstanding_clips.keys().copied().collect();
        set.into_iter().collect()
    }

    /// いま publish したら鳴るもの。
    #[must_use]
    pub(super) fn drawn(&self) -> Drawn {
        Drawn { voices: self.voices.len(), ..self.drawn.clone() }
    }

    /// 1 件が片付いた (置いた / エンジンに断られた)。
    fn finish_item(&mut self, clip_ids: &[u32]) {
        self.done = self.done.saturating_add(1);
        for cid in clip_ids {
            if let Some(n) = self.outstanding_clips.get_mut(cid) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    self.outstanding_clips.remove(cid);
                }
            }
        }
    }

    /// 未加算の声だけを mix buffer へ足す (publish のたびに全部足し直さない)。
    fn apply_pending(&mut self) {
        let Self { voices, mix, xf, .. } = self;
        for voice in &voices[mix.applied..] {
            mix_voice(&mut mix.buf, voice, *xf);
        }
        mix.applied = voices.len();
    }

    /// publish 済みで RT の quiesce が確認できた `Arc` を回収し、buffer をプールへ返す。
    ///
    /// quiesce 条件 = 「store より前に始まった `process()` は全部終わった」:
    /// audio half が `process()` の入口と出口で epoch を +1 する (入口後は奇数、出口後は
    /// 偶数)。store 直後に読んだ値 `e` が **偶数なら即座に安全**、奇数なら
    /// **epoch が `e` から変化した時点で安全**。
    ///
    /// epoch は「いつ試すか」のヒントにすぎず、**所有権の判定は
    /// [`Arc::try_unwrap`] が担う**。失敗したら `Arc` を**手放さずに** `retired` へ
    /// 戻す — ここで drop すると RT が最後の所有者になり、RT スレッド上で
    /// multi-MB の解放が起きる (この機構が防ごうとしているもの)。
    /// arc-swap 1.9.1 の hybrid 戦略では、`store` した writer が `Debt::pay_all`
    /// (`src/debt/mod.rs`) で未払い debt ごとに strong count を +1 するので、
    /// store と同時に走った `process()` の `Guard` は実際に所有者になり得る。
    fn reclaim(&mut self) {
        if self.retired.is_empty() {
            return;
        }
        let mut keep: Vec<(Arc<SynthResult>, u64)> = Vec::with_capacity(self.retired.len());
        for (arc, e) in std::mem::take(&mut self.retired) {
            // 偶数 = store の瞬間に走っていた `process()` が無い = 即座に安全。
            let quiesced = e.is_multiple_of(2) || self.rt_epoch.load(Ordering::Acquire) != e;
            if !quiesced {
                keep.push((arc, e));
                continue;
            }
            match Arc::try_unwrap(arc) {
                Ok(res) => self.mix.recycle(res),
                // RT (または誰か) がまだ所有している。次の機会に再試行する。
                Err(arc) => keep.push((arc, e)),
            }
        }
        self.retired = keep;
    }

    /// `PUBLISH_INTERVAL` 以上経っていて、かつ再利用可能な buffer があれば publish する。
    /// プールが空なら**見送る** (部分結果の表示が 0.5 秒遅れるだけ)。
    pub(super) fn publish_if_due(&mut self, result_arc: &ArcSwapOption<SynthResult>) {
        if self.last_publish.elapsed() < PUBLISH_INTERVAL {
            return;
        }
        self.publish(result_arc, false);
    }

    /// 描けた所までをすぐ publish する。
    pub(super) fn publish_now(&mut self, result_arc: &ArcSwapOption<SynthResult>) {
        self.publish(result_arc, true);
    }

    /// job 終端の publish。プールの空きを**有界に**待ち、それでも空なら 1 本だけ確保する。
    pub(super) fn publish_final(&mut self, result_arc: &ArcSwapOption<SynthResult>) {
        if self.voices.is_empty() {
            // 歌唱も読み上げも 1 本も描けなかった (= 全フレーズが断られた等) = 無音。
            // 旧 buffer は **retire 経由で**手放す (`store(None)` 直呼びは RT に解放させる)。
            clear_published(result_arc, &self.rt_epoch);
            return;
        }
        let deadline = Instant::now() + FINAL_PUBLISH_WAIT;
        loop {
            if self.publish(result_arc, false) {
                return;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.publish(result_arc, true);
    }

    /// 実際の publish。`allow_alloc` でプールが空でも新規確保する。
    fn publish(&mut self, result_arc: &ArcSwapOption<SynthResult>, allow_alloc: bool) -> bool {
        self.reclaim();
        self.apply_pending();
        if self.voices.is_empty() {
            // まだ何も描けていない。publish するものが無い (= 前回の buffer を残す)。
            return true;
        }
        let Some(mut out) = self.mix.pool.pop().or_else(|| allow_alloc.then(Vec::new)) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(&self.mix.buf);
        let res = Arc::new(SynthResult {
            samples: Arc::new(out),
            drawn: self.drawn(),
            sample_rate: OUTPUT_SAMPLE_RATE,
            samples_per_beat: self.samples_per_beat,
            note_offsets: Arc::new(self.note_offsets.clone()),
            cell_bases: Arc::new(self.cell_bases.clone()),
            arrangement_limit_sample: self.arrangement_limit_sample,
        });
        let prev = result_arc.swap(Some(res));
        // swap の **後** に読むこと (これが quiesce 判定の基準点)。
        let e = self.rt_epoch.load(Ordering::Acquire);
        if let Some(p) = prev {
            self.retired.push((p, e));
        }
        self.last_publish = Instant::now();
        true
    }
}

/// 描く 1 件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Item {
    /// 歌のフレーズ ([`PhraseRenderer::phrases`] の index)。
    Phrase(usize),
    /// 読み上げ ([`PhraseRenderer::talk`] の index)。
    Talk(usize),
}

/// フレーズ 1 本ぶんの「単体 query 由来」の確定情報 (キャッシュキー / 配置 / note offset)。
/// **HTTP には投げない** (投げるのは塊クエリのスライス)。
struct SoloPhrase {
    key: CacheKey,
    placement: Placement,
    note_offsets: Vec<(u32, u64)>,
}

/// 塊: 1 本のクエリでまとめて聞く、ひと続きのフレーズ。
struct Chunk {
    phrases: Range<usize>,
    /// エンジンの答え (`None` = まだ聞いていない、`Err` = 断られた理由)。
    answer: Option<Result<(ChunkQuery, FrameQuery), String>>,
}

impl Chunk {
    fn new(phrases: Range<usize>) -> Self {
        Self { phrases, answer: None }
    }
}

/// この job のレンダリング全体。synth thread が 1 job につき 1 つ持つ。
pub(super) struct PhraseRenderer<'a> {
    engine: &'a Engine<'a>,
    bpm: f32,
    phrases: Vec<Phrase>,
    /// `phrases` を隙間なく順に覆う。
    chunks: Vec<Chunk>,
    solo: Vec<SoloPhrase>,
    talk: Vec<&'a TalkSynthSpec>,
    /// 描く順。
    order: Vec<Item>,
    /// r.md #87: 区間の境界 (昇順の buffer sample)。各セルの中身が始まる位置。
    /// 書き込みは「自分の開始位置より後ろにある最初の境界」で打ち切る。
    region_bounds: Vec<i64>,
    pub(super) state: PhraseRenderState,
}

impl<'a> PhraseRenderer<'a> {
    /// 分割 + 単体 query + 配置までを済ませる (すべて純粋・HTTP なし)。
    pub(super) fn new(
        engine: &'a Engine<'a>,
        job: &'a SynthJob,
        priority_beats: Option<f64>,
        rt_epoch: Arc<AtomicU64>,
    ) -> Self {
        let sr = OUTPUT_SAMPLE_RATE;
        let SynthJob { bpm, chunk_secs, ref entries, ref talk, generation, .. } = *job;
        let phrases = split_into_phrases(entries, bpm);
        let talk: Vec<&TalkSynthSpec> = talk.iter().filter(|t| !t.text.is_empty()).collect();

        // 各フレーズの単体 query = キャッシュキー・配置・note offset の SSoT。
        // 単体 query は平行移動不変 (`pos_of` の基準が自分の先頭 note) なので、
        // キーはクリップの移動・分割・複製で変わらない。
        let mut solo: Vec<SoloPhrase> = Vec::with_capacity(phrases.len());
        for (i, ph) in phrases.iter().enumerate() {
            let q = ph.score(bpm);
            let key = key_for_sing_phrase(engine.info(), ph, bpm, chunk_secs);
            let span_frames = q
                .notes
                .last()
                .zip(q.notes.first())
                .map_or(0, |(last, first)| last.end_frame - first.start_frame);
            let (prev_end, next_start) = neighbour_beats(&phrases, i);
            let placement =
                phrase_window(ph.start_beat, span_frames, prev_end, next_start, bpm, sr);
            // note_offsets: 単体 query の **実 frame 位置** をそのまま曲 sample へ。
            // `- REST_FRAMES` はしない — `sing_place_samples` は `sing_head_beat` 経由で
            // 既に REST_FRAMES ぶん手前を指しており、`start_frame` は先頭 rest 込みの
            // 絶対 frame だから、そのまま足すのが正しい (引くと約 107 ms 早くなる)。
            let head = sing_place_samples(ph.start_beat, bpm, sr);
            let note_offsets: Vec<(u32, u64)> = q
                .notes
                .iter()
                .filter_map(|p| {
                    let nid = *ph.note_ids.get(p.index)?;
                    let abs = head
                        .saturating_add(frames_to_samples(p.start_frame as f64, sr).round() as i64)
                        .max(0) as u64;
                    Some((nid, abs))
                })
                .collect();
            solo.push(SoloPhrase { key, placement, note_offsets });
        }

        // 曲全体の長さは合成前に確定できる (frame 演算だけで HTTP に依らない)。
        // talk は長さが事前に分からないので、超えたぶんだけ resize で伸ばす。
        let total_samples = solo
            .iter()
            .map(|s| {
                s.placement
                    .place
                    .saturating_add(s.placement.len)
                    .max(0) as usize
            })
            .max()
            .unwrap_or(0);

        // 進捗の帰属。歌唱は Phrase::clip_ids、talk は TalkSynthSpec::clip_id
        // (talk を入れ忘れると Text クリップのスピナーが消える)。
        let mut outstanding_clips: HashMap<u32, u32> = HashMap::new();
        for ph in &phrases {
            for cid in &ph.clip_ids {
                *outstanding_clips.entry(*cid).or_insert(0) += 1;
            }
        }
        for t in &talk {
            *outstanding_clips.entry(t.clip_id).or_insert(0) += 1;
        }

        // r.md #87: ランチャーのセルは曲の終端より後ろの専用区間へ置かれている
        // (`NoteMetadata::cell_base_beat`)。原点は必ず正 (= アレンジ終端 + 隙間) なので
        // `> 0.0` が「セルか」の判定になる。
        let cell_bases: HashMap<u32, f64> = entries
            .iter()
            .filter(|e| e.cell_base_beat > 0.0)
            .map(|e| (e.clip_id, e.cell_base_beat))
            .chain(
                talk.iter()
                    .filter(|t| t.cell_base_beat > 0.0)
                    .map(|t| (t.clip_id, t.cell_base_beat)),
            )
            .collect();
        // セルごとの「中身が始まる最初の sample」= **区間の境界**。実際に置いた位置から
        // 取る (原点から拍で逆算すると、歌の先頭 rest / フレーズの pad ぶん手前へ
        // はみ出す実配置とズレて、境界すれすれで歌声が漏れる)。
        let mut cell_starts: HashMap<u32, i64> = HashMap::new();
        for (sp, ph) in solo.iter().zip(&phrases) {
            for cid in ph.clip_ids.iter().filter(|c| cell_bases.contains_key(c)) {
                let e = cell_starts.entry(*cid).or_insert(i64::MAX);
                *e = (*e).min(sp.placement.place);
            }
        }
        for t in talk.iter().filter(|t| t.cell_base_beat > 0.0) {
            let place = talk_place_samples(t.start_beat, t.scales.speed_scale, bpm, sr).0;
            let e = cell_starts.entry(t.clip_id).or_insert(i64::MAX);
            *e = (*e).min(place);
        }
        let mut region_bounds: Vec<i64> = cell_starts.into_values().collect();
        region_bounds.sort_unstable();
        region_bounds.dedup();
        #[allow(clippy::cast_sign_loss)]
        let arrangement_limit_sample =
            region_bounds.first().map_or(u64::MAX, |&p| p.max(0) as u64);

        // **区間をまたぐ書き込みを構造的に潰す。** 読み上げ (talk) の WAV 長は合成して
        // みるまで分からず、歌も content が窓より長ければフレーズが伸びる。はみ出しを
        // 許すと隣の区間 (= 別のセル / アレンジ) の音に混ざり、原因の分からない
        // 「別のセルの声が乗る」になる。切るのは末尾だけなので、はみ出していない
        // 通常のフレーズは 1 sample も変わらない。
        let xf = fade_half(sr);
        for sp in &mut solo {
            let bound = region_end(&region_bounds, sp.placement.place).saturating_sub(xf);
            if sp.placement.keep.end > bound {
                sp.placement.keep.end = bound.max(sp.placement.keep.start);
                sp.placement.fade_out = true;
            }
        }

        let total = (phrases.len() + talk.len()) as u32;
        let state = PhraseRenderState {
            voices: Vec::with_capacity(phrases.len() + talk.len()),
            mix: MixBuffer::new(total_samples),
            retired: Vec::new(),
            last_publish: Instant::now(),
            total,
            done: 0,
            outstanding_clips,
            note_offsets: HashMap::new(),
            cell_bases,
            arrangement_limit_sample,
            drawn: Drawn { engine: engine.info().clone(), generation, voices: 0 },
            samples_per_beat: f64::from(sr) * 60.0 / f64::from(bpm.max(0.001)),
            xf: fade_half(sr),
            rt_epoch,
        };

        let sung = order_by_priority(&phrases, priority_beats).into_iter().map(Item::Phrase);
        let order = sung.chain((0..talk.len()).map(Item::Talk)).collect();
        let chunks = group_into_chunks(&phrases, bpm, chunk_secs).into_iter().map(Chunk::new).collect();
        Self { engine, bpm, phrases, chunks, solo, talk, order, region_bounds, state }
    }

    /// この job が使う声のキー集合 (メモリキャッシュの GC 用)。
    #[must_use]
    pub(super) fn live_keys(&self) -> HashSet<CacheKey> {
        self.order.iter().map(|item| self.key(*item)).collect()
    }

    fn key(&self, item: Item) -> CacheKey {
        match item {
            Item::Phrase(i) => self.solo[i].key,
            Item::Talk(i) => {
                let t = self.talk[i];
                key_for_talk(self.engine.info(), &t.text, t.speaker_id, &t.scales)
            }
        }
    }

    /// 頼まずに揃う分を全部置き、残りを描く順に返す。
    pub(super) fn place_cached(&mut self, mem: &mut MemoryCache) -> Result<Vec<Item>, Unfinished> {
        let mut missing = Vec::new();
        for item in std::mem::take(&mut self.order) {
            self.engine.still_wanted()?;
            let key = self.key(item);
            let voice = mem.get(&key).cloned().or_else(|| {
                let voice = Arc::new(self.engine.cached_voice(key)?);
                mem.insert(key, Arc::clone(&voice));
                Some(voice)
            });
            match voice {
                Some(voice) => self.place(item, voice),
                None => missing.push(item),
            }
        }
        tracing::info!(total = self.state.total(), missing = missing.len(), "voicevox: キャッシュにある声を置いた");
        Ok(missing)
    }

    /// `item` をエンジンに頼んで置く。エンジンに断られたら、置かずにその理由を返す (残りは描ける)。
    pub(super) fn draw(&mut self, item: Item, mem: &mut MemoryCache) -> Result<Option<String>, Unfinished> {
        self.engine.still_wanted()?;
        let key = self.key(item);
        let voice = match mem.entry(key) {
            // 同じ楽譜の別の 1 件を、この job の中で先に描いている。
            Entry::Occupied(voice) => Arc::clone(voice.get()),
            Entry::Vacant(slot) => match self.ask(item, key) {
                Ok(voice) => Arc::clone(slot.insert(Arc::new(voice))),
                Err(SynthError::Rejected(reason)) => {
                    self.finish(item);
                    return Ok(Some(reason));
                }
                Err(SynthError::Unfinished(e)) => return Err(e),
            },
        };
        self.place(item, voice);
        Ok(None)
    }

    fn ask(&mut self, item: Item, key: CacheKey) -> Result<Vec<f32>, SynthError> {
        let engine = self.engine;
        match item {
            Item::Phrase(i) => engine.sing(key, self.phrases[i].speaker_id, || self.phrase_query(i)),
            Item::Talk(i) => {
                let t = self.talk[i];
                engine.speak(key, &t.text, t.speaker_id, &t.scales)
            }
        }
    }

    /// フレーズ `i` を歌わせるクエリ: それを含む塊の答えから切り出す。
    ///
    /// 楽譜に歌えない歌詞が 1 つでもあると、エンジンは塊を丸ごと断る。そのときは半分ずつに割り、`i` の入るほうを聞き直す
    /// (周りのフレーズまで黙らせない)。1 フレーズでも断られたら、理由を憶えて聞き直さない。
    fn phrase_query(&mut self, i: usize) -> Result<FrameQuery, SynthError> {
        loop {
            let c = self.chunks.partition_point(|c| c.phrases.end <= i);
            let Chunk { phrases, answer } = &self.chunks[c];
            let range = phrases.clone();
            match answer {
                Some(Ok((score, reply))) => return Ok(reply.cut(&score.cut(i - range.start))),
                Some(Err(reason)) => return Err(SynthError::Rejected(reason.clone())),
                None => {}
            }
            let score = build_chunk_query(&self.phrases[range.clone()], self.bpm);
            let reply = match self.engine.sing_query(self.phrases[i].speaker_id, &score.json) {
                Err(SynthError::Rejected(_)) if range.len() > 1 => {
                    let mid = range.start + range.len() / 2;
                    let halves = [range.start..mid, mid..range.end];
                    self.chunks.splice(c..=c, halves.map(Chunk::new));
                    continue;
                }
                Err(SynthError::Rejected(reason)) => Err(reason),
                Err(e) => return Err(e),
                Ok(reply) => Ok((score, reply)),
            };
            if let Ok((score, reply)) = &reply
                && reply.frames() as i64 != score.total_frames
            {
                // 予測と一致するはず (0.27.0 までのエンジンは、楽譜の長さの合計をそのまま返す)。ずれても切り出しは
                // 答えの長さで止まり、声は出る。
                tracing::warn!(engine = reply.frames(), predicted = score.total_frames, "塊クエリの長さが予測と違う");
            }
            self.chunks[c].answer = Some(reply);
        }
    }

    /// 声を曲の上に置く。
    fn place(&mut self, item: Item, samples: Arc<Vec<f32>>) {
        let placement = match item {
            Item::Phrase(i) => {
                for &(note, offset) in &self.solo[i].note_offsets {
                    // 歌い継いだ長い note は、どの片も同じ id を持つ ([`Phrase::note_ids`])。note の頭は一番早い片。
                    let head = self.state.note_offsets.entry(note).or_insert(offset);
                    *head = offset.min(*head);
                }
                self.solo[i].placement.clone()
            }
            Item::Talk(i) => {
                let t = self.talk[i];
                let (place, speech_start) =
                    talk_place_samples(t.start_beat, t.scales.speed_scale, self.bpm, OUTPUT_SAMPLE_RATE);
                self.state.note_offsets.insert(t.event_id, speech_start.max(0) as u64);
                // r.md #87: 区間 (アレンジ / セル) をまたいで書かない。読み上げの長さは合成してみるまで分からないので、
                // ここが唯一の防壁 (はみ出せば隣の区間の音に混ざる)。切ったときだけ末尾にフェードを掛けて click を消す。
                // 隣のフレーズの声は入っていないので、ほかは全域を残す。
                let len = samples.len() as i64;
                let end = place.saturating_add(len);
                let bound = region_end(&self.region_bounds, place).saturating_sub(self.state.xf);
                let keep_end = end.min(bound).max(place);
                Placement { place, len, keep: place..keep_end, fade_in: false, fade_out: keep_end < end }
            }
        };
        self.state.voices.push(PlacedVoice { samples, placement });
        self.finish(item);
    }

    fn finish(&mut self, item: Item) {
        match item {
            Item::Phrase(i) => self.state.finish_item(&self.phrases[i].clip_ids),
            Item::Talk(i) => self.state.finish_item(&[self.talk[i].clip_id]),
        }
    }
}

/// フレーズ `i` の手前のフレーズの終わりと、次のフレーズの頭 (拍)。隣は「同一 speaker で隣り合う
/// フレーズ」 — `split_into_phrases` は speaker ごとに連続した列を返すので、前後の index で引ける。
fn neighbour_beats(phrases: &[Phrase], i: usize) -> (Option<f64>, Option<f64>) {
    let same_voice = |p: &&Phrase| p.speaker_id == phrases[i].speaker_id;
    let prev = i.checked_sub(1).and_then(|p| phrases.get(p)).filter(same_voice);
    let next = phrases.get(i + 1).filter(same_voice);
    (prev.map(|p| p.end_beat), next.map(|n| n.start_beat))
}

/// 合成順序。`priority_beats` があれば「再生位置を含むフレーズ → 位置より後ろを昇順
/// → 前を降順」(本家 `selectPriorPhrase` と同じ)。無ければ start_beat 昇順。
fn order_by_priority(phrases: &[Phrase], priority_beats: Option<f64>) -> Vec<usize> {
    use std::cmp::Ordering as Ord2;
    let mut idx: Vec<usize> = (0..phrases.len()).collect();
    idx.sort_by(|&a, &b| {
        phrases[a]
            .start_beat
            .partial_cmp(&phrases[b].start_beat)
            .unwrap_or(Ord2::Equal)
            .then(a.cmp(&b))
    });
    let Some(p) = priority_beats else { return idx };
    // (階層, 距離) — 階層 0 = 再生位置を含む、1 = 後ろ、2 = 前。
    let rank = |i: usize| -> (u8, f64) {
        let ph = &phrases[i];
        if p >= ph.start_beat && p < ph.end_beat {
            (0, 0.0)
        } else if ph.start_beat >= p {
            (1, ph.start_beat - p)
        } else {
            (2, p - ph.start_beat)
        }
    };
    idx.sort_by(|&a, &b| {
        let (ka, da) = rank(a);
        let (kb, db) = rank(b);
        ka.cmp(&kb)
            .then(da.partial_cmp(&db).unwrap_or(Ord2::Equal))
            .then(a.cmp(&b))
    });
    idx
}

#[cfg(test)]
mod tests {
    use super::super::voicevox_fake_engine::FakeEngine;
    use super::super::voicevox_synth::EngineLink;
    use super::*;
    use common::model::Note;
    use common::voicevox::build_sing_query;

    const SR: u32 = 48_000;
    const BPM: f32 = 120.0;

    fn job(entries: Vec<NoteMetadata>, talk: Vec<TalkSynthSpec>) -> SynthJob {
        SynthJob { bpm: BPM, chunk_secs: 60.0, entries, talk, generation: 1, submitted: Instant::now() }
    }

    fn note(start: f64, dur: f64) -> Note {
        Note {
            id: 0,
            start_beat: start,
            duration_beats: dur,
            pitch: 60,
            velocity: 100,
            lyric: Some("ら".into()),
            muted: false,
            probability: 100,
        }
    }

    fn phrase(start: f64, dur: f64) -> Phrase {
        Phrase {
            speaker_id: 3061,
            notes: vec![note(start, dur)],
            note_ids: vec![1],
            clip_ids: vec![1],
            carry_in: None,
            start_beat: start,
            end_beat: start + dur,
            rests: [PHRASE_PAD_FRAMES; 2],
        }
    }

    /// 3 フレーズ列の placement を、隣接情報つきで作る。
    fn windows(starts_durs: &[(f64, f64)]) -> Vec<Placement> {
        let phs: Vec<Phrase> = starts_durs.iter().map(|&(s, d)| phrase(s, d)).collect();
        (0..phs.len())
            .map(|i| {
                let span = phs[i].score(BPM);
                let span_frames = span
                    .notes
                    .last()
                    .zip(span.notes.first())
                    .map_or(0, |(l, f)| l.end_frame - f.start_frame);
                let (prev_end, next_start) = neighbour_beats(&phs, i);
                phrase_window(phs[i].start_beat, span_frames, prev_end, next_start, BPM, SR)
            })
            .collect()
    }

    /// 拍 → 曲 sample 位置。
    fn at(beat: f64) -> i64 {
        (beat * f64::from(SR) * 60.0 / f64::from(BPM)).round() as i64
    }

    #[test]
    fn a_short_rest_belongs_to_both_phrases() {
        // 休符は両方が持つ: 手前は次の頭まで、次は手前の終わりから。
        let w = windows(&[(0.0, 1.0), (2.0, 1.0), (4.0, 1.0)]);
        assert_eq!((w[0].keep.end, w[1].keep.start), (at(2.0), at(1.0)));
        assert_eq!((w[1].keep.end, w[2].keep.start), (at(4.0), at(3.0)));
        // 端はフェードしない (外側に隣が無い)。
        assert!(!w[0].fade_in);
        assert!(w[0].fade_out);
        assert!(w[1].fade_in && w[1].fade_out);
        assert!(w[2].fade_in);
        assert!(!w[2].fade_out);
    }

    #[test]
    fn long_rest_leaves_intentional_silence() {
        // 休符が 2 * PHRASE_PAD を超えると、両隣とも自分の WAV 端までで、間は
        // **意図した無音**になる (欠落ではない)。重ならず順序も保たれる。
        let w = windows(&[(0.0, 1.0), (20.0, 1.0)]);
        assert!(
            w[0].keep.end < w[1].keep.start,
            "keep_end(0)={} keep_start(1)={}",
            w[0].keep.end,
            w[1].keep.start
        );
        // 自分の WAV の端なので、その側のフェードは立たない。
        assert!(!w[0].fade_out);
        assert!(!w[1].fade_in);
    }

    #[test]
    fn edge_fades_leave_the_own_notes_untouched() {
        // 短い休符 (0.05 拍 = 25 ms) でも、どちらの note も端までゲイン 1 のまま、相手の note には掛からない。
        let w = windows(&[(0.0, 1.0), (1.05, 1.0)]);
        let xf = fade_half(SR);
        let gain = |w: &Placement, t: i64| edge_gain(t, &w.keep, w.fade_in, w.fade_out, xf);
        assert_eq!((gain(&w[0], at(1.0)), gain(&w[1], at(1.05))), (1.0, 1.0));
        assert_eq!((gain(&w[0], at(1.05) + xf), gain(&w[1], at(1.0) - xf)), (0.0, 0.0));
    }

    #[test]
    fn note_offset_lands_on_the_note_beat() {
        // r.md #39 契約: 単体 query 由来の note offset が拍位置と 1 sample 以内で一致する
        // (`- REST_FRAMES` を書くとここが 10 frame ずれて落ちる)。
        let spb = f64::from(SR) * 60.0 / f64::from(BPM);
        for start_beat in [0.0, 1.0, 2.5, 17.25] {
            let ph = phrase(start_beat, 1.0);
            let q = ph.score(BPM);
            let head = sing_place_samples(start_beat, BPM, SR);
            let off = head
                + frames_to_samples(q.notes[0].start_frame as f64, SR).round() as i64;
            let ideal = (start_beat * spb).round() as i64;
            assert!(
                (off - ideal).abs() <= 1,
                "start_beat={start_beat} off={off} ideal={ideal}"
            );
        }
    }

    #[test]
    fn window_is_inside_the_chunk_query() {
        // 端 rest PHRASE_PAD_FRAMES で組んだ塊 query に対し、先頭 / 末尾のフレーズでも
        // `0 <= a && b <= total` (= クランプが不要)。
        let phs: Vec<Phrase> = [(0.0, 1.0), (3.0, 1.0), (7.0, 2.0)]
            .iter()
            .map(|&(s, d)| phrase(s, d))
            .collect();
        let cq = build_chunk_query(&phs, BPM);
        for (i, ph) in phs.iter().enumerate() {
            // 切り出した窓の長さが、置くときに使う長さ (単体 query の note + 前後の余白) と一致する。
            let window = cq.cut(i).window;
            let len = frames_to_samples(window.len() as f64, SR).round() as i64;
            let span = ph.score(BPM);
            let span_frames = span.notes.last().unwrap().end_frame - span.notes[0].start_frame;
            assert_eq!(len, phrase_window(ph.start_beat, span_frames, None, None, BPM, SR).len, "phrase {i}");
            assert!(window.end as i64 <= cq.total_frames, "phrase {i}: {window:?} total={}", cq.total_frames);
        }
    }

    /// テスト用の空 `PhraseRenderState` (mix / applied の bookkeeping だけを使う)。
    fn empty_state(total: usize) -> PhraseRenderState {
        let version = common::voicevox_engine_info::EngineVersion { engine: String::new(), cores: Vec::new() };
        let engine = common::voicevox_engine_info::EngineInfo { version, sing_styles: Vec::new() };
        PhraseRenderState {
            voices: Vec::new(),
            mix: MixBuffer::new(total),
            retired: Vec::new(),
            last_publish: Instant::now(),
            total: 0,
            done: 0,
            outstanding_clips: HashMap::new(),
            cell_bases: HashMap::new(),
            arrangement_limit_sample: u64::MAX,
            note_offsets: HashMap::new(),
            drawn: Drawn { engine, generation: 0, voices: 0 },
            samples_per_beat: f64::from(SR) * 60.0 / f64::from(BPM),
            xf: fade_half(SR),
            rt_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    #[test]
    fn mix_buffer_incremental_equals_full_remix() {
        // フレーズを 1 本ずつ (publish のたびに) 加算した buffer と、最後にまとめて
        // 加算した buffer が一致すること。`applied` の bookkeeping が壊れると
        // 二重加算 (音量 2 倍) か取りこぼし (無音) になる。
        let w = windows(&[(0.0, 1.0), (2.0, 1.0), (4.0, 1.0)]);
        let mk = |i: usize, p: &Placement| PlacedVoice {
            samples: Arc::new((0..p.len).map(|k| (i as f32 + 1.0) + k as f32 * 0.001).collect()),
            placement: p.clone(),
        };
        let total = w
            .iter()
            .map(|p| (p.place + p.len).max(0) as usize)
            .max()
            .unwrap();

        // (a) 1 本積むごとに apply_pending (= publish_if_due が毎フレーズ呼ぶ形)。
        // 追加で「何も足していないのにもう一度 apply しても変わらない」も見る
        // (= applied が二重加算を防いでいることの直接の検査)。
        let mut incremental = empty_state(total);
        for (i, p) in w.iter().enumerate() {
            incremental.voices.push(mk(i, p));
            incremental.apply_pending();
            let snapshot = incremental.mix.buf.clone();
            incremental.apply_pending();
            assert_eq!(incremental.mix.buf, snapshot, "冪等: 二重加算しない");
        }

        // (b) 全部積んでから 1 回だけ apply_pending。
        let mut batched = empty_state(total);
        for (i, p) in w.iter().enumerate() {
            batched.voices.push(mk(i, p));
        }
        batched.apply_pending();

        assert_eq!(incremental.mix.buf.len(), batched.mix.buf.len());
        for (i, (a, b)) in incremental
            .mix
            .buf
            .iter()
            .zip(batched.mix.buf.iter())
            .enumerate()
        {
            assert!((a - b).abs() < 1e-9, "sample {i}: {a} vs {b}");
        }
        // 休符の両端で欠落 (0 の穴) が無いこと。
        for t in [w[1].keep.start as usize, w[0].keep.end as usize] {
            assert!(
                incremental.mix.buf[t - 1] != 0.0 && incremental.mix.buf[t] != 0.0,
                "継ぎ目で音が途切れない (sample {t})"
            );
        }
    }

    #[test]
    fn priority_order_starts_at_the_playhead() {
        let phs: Vec<Phrase> = [(0.0, 1.0), (4.0, 1.0), (8.0, 1.0), (12.0, 1.0)]
            .iter()
            .map(|&(s, d)| phrase(s, d))
            .collect();
        // ヒント無し = start_beat 昇順。
        assert_eq!(order_by_priority(&phs, None), vec![0, 1, 2, 3]);
        // 再生位置 8.5 拍 = phrase 2 の中 → 2 → 後ろ (3) → 前 (1, 0)。
        assert_eq!(order_by_priority(&phs, Some(8.5)), vec![2, 3, 1, 0]);
    }

    /// r.md #87: ランチャーのセルは曲の終端より後ろの仮想区間へ置かれる。
    /// **アレンジの読み出し上限がセルの実配置より手前に来る**ことを固定する
    /// (走査を落として `u64::MAX` のままになると、playhead を曲の後ろへ動かした
    /// だけで撃っていないセルが歌い出す — ビルドもテストも素通りする種類の欠陥)。
    #[test]
    fn cell_regions_bound_the_arrangement_read() {
        use common::voicevox::DEFAULT_SINGER_ID;

        let mk = |note_id: u32, clip_id: u32, start: f64, base: f64| NoteMetadata {
            note_id,
            start_beat: start,
            duration_beats: 0.5,
            pitch: 60,
            velocity: 100,
            lyric: "ら".into(),
            clip_id,
            speaker_id: DEFAULT_SINGER_ID,
            cell_base_beat: base,
        };
        // アレンジ (clip 1) は 0..1 拍、セル (clip 2) は原点 40 拍の区間に 0..1 拍。
        let entries = vec![
            mk(0, 1, 0.0, 0.0),
            mk(1, 1, 0.5, 0.0),
            mk(2, 2, 40.0, 40.0),
            mk(3, 2, 40.5, 40.0),
        ];
        let talk: Vec<TalkSynthSpec> = Vec::new();
        let link = FakeEngine::start().link();
        let engine = Engine::identify(&link, &|| false).expect("engine");
        let job = job(entries, talk);
        let r = PhraseRenderer::new(&engine, &job, None, Arc::default());
        let limit = r.state.arrangement_limit_sample;
        assert_ne!(limit, u64::MAX, "セルを走査し落としている");

        // アレンジのフレーズ (index 0) は上限より手前で完結し、セルのフレーズ
        // (index 1) は上限のところから始まる。
        let arrangement = &r.solo[0].placement;
        let cell = &r.solo[1].placement;
        assert!(
            arrangement.place + arrangement.len <= limit as i64,
            "アレンジのフレーズが上限を越えている: {arrangement:?} limit={limit}"
        );
        assert_eq!(limit as i64, cell.place, "上限はセルの実配置ちょうど");

        // セルが無ければ従来どおり buffer 末尾まで読める。
        let only_arrangement = vec![mk(0, 1, 0.0, 0.0)];
        let only_arrangement = SynthJob { entries: only_arrangement, ..job };
        let r2 = PhraseRenderer::new(&engine, &only_arrangement, None, Arc::default());
        assert_eq!(r2.state.arrangement_limit_sample, u64::MAX);
    }

    // ---- 実 engine を要する統合テスト (既定では走らせない) -------------------

    fn db_sigma(ratios: &[f64]) -> f64 {
        let mean = ratios.iter().sum::<f64>() / ratios.len() as f64;
        (ratios.iter().map(|d| (d - mean).powi(2)).sum::<f64>() / ratios.len() as f64).sqrt()
    }

    /// 受け入れ条件を機械で測る: 同じ楽譜を
    ///   (a) 全体 1 クエリ + 全体 frame_synthesis
    ///   (b) 60 秒の塊クエリ + フレーズ単位 frame_synthesis
    /// で描き、フレーズごとの RMS のばらつき (dB) の σ が **(a) を 2 回描いたときのばらつきと
    /// 同じくらい** (= 分けたことによる揺れが、エンジンの揺れに埋もれる) であること。
    /// クエリが非決定的なので bit 一致では比べない。揺れの大きさは版で違う (0.25.2 は σ 0.41 dB、
    /// 0.27 は 0.7〜0.8 dB) ので、決め打ちの閾値にもしない。
    ///
    /// **この条件が保証するのは「一貫した塊分けで一度に描いたとき」だけ**。実運用では
    /// キャッシュが効き、**別々の塊構成で合成されたフレーズが 1 本の buffer に混ざる**
    /// (それがこの設計の狙いでもある)。その patchwork 状態の音量ばらつきは **まだ
    /// 測っていない** — 塊構成をキーに入れない以上、測れる形にするには「編集を繰り返した
    /// 曲」を再現する必要があり、それは実機 sign-off に回す。数字が無いまま閾値を作らない。
    #[test]
    #[ignore = "requires a running VOICEVOX engine at localhost:50021"]
    fn chunked_render_varies_no_more_than_the_engine_itself() {
        use common::voicevox::DEFAULT_SINGER_ID;

        // 2 拍ごとに 4 音の小節を 30 個 = 120 音、間に休符 → 30 フレーズ。
        let mut entries: Vec<NoteMetadata> = Vec::new();
        let mut id = 0u32;
        let mut beat = 0.0;
        for _ in 0..30 {
            for k in 0..4 {
                entries.push(NoteMetadata {
                    note_id: id,
                    start_beat: beat + f64::from(k) * 0.5,
                    duration_beats: 0.5,
                    pitch: 60 + (k as u8),
                    velocity: 100,
                    lyric: "ら".into(),
                    clip_id: 1,
                    speaker_id: DEFAULT_SINGER_ID,
                    cell_base_beat: 0.0,
                });
                id += 1;
            }
            beat += 4.0;
        }
        let phrases = split_into_phrases(&entries, 120.0);
        assert!(phrases.len() >= 10, "分割できている: {}", phrases.len());

        let link = EngineLink::real_without_cache();
        let engine = Engine::identify(&link, &|| false).expect("engine");
        let render = |query: FrameQuery| engine.sing(0, DEFAULT_SINGER_ID, || Ok(query)).expect("synth");

        // (a) 全体 1 クエリ + 全体合成 (2 回)。
        let notes: Vec<Note> = entries
            .iter()
            .map(|e| Note {
                id: 0,
                start_beat: e.start_beat,
                duration_beats: e.duration_beats,
                pitch: e.pitch,
                velocity: e.velocity,
                lyric: Some(e.lyric.clone()),
                muted: false,
                probability: 100,
            })
            .collect();
        let whole_score = build_sing_query(&notes, 120.0);
        // クエリも、頼むたびに少し違う。
        let render_whole =
            || render(engine.sing_query(DEFAULT_SINGER_ID, &whole_score.json).expect("whole query"));
        let (whole, again) = (render_whole(), render_whole());
        // 全体合成 wav の frame 0 は「曲の先頭 note の REST_FRAMES 手前」。
        let whole_head = sing_place_samples(notes[0].start_beat, 120.0, SR);
        let rms = |v: &[f32]| -> f64 {
            (v.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>() / v.len().max(1) as f64).sqrt()
        };
        let ratio_db = |a: &[f32], b: &[f32]| {
            let (a, b) = (rms(a), rms(b));
            (a > 1e-6 && b > 1e-6).then(|| 20.0 * (b / a).log10())
        };

        // (b) 塊クエリ + フレーズ合成。
        let chunks = group_into_chunks(&phrases, 120.0, 60.0);
        let mut by_phrase: Vec<f64> = Vec::new();
        let mut by_repeat: Vec<f64> = Vec::new();
        for chunk in chunks {
            let cq = build_chunk_query(&phrases[chunk.clone()], 120.0);
            let reply = engine.sing_query(DEFAULT_SINGER_ID, &cq.json).expect("chunk query");
            for (local, i) in chunk.enumerate() {
                let part = render(reply.cut(&cq.cut(local)));
                // 同じ区間を全体合成からも切り出して RMS を比べる。
                let head = sing_place_samples(phrases[i].start_beat, 120.0, SR);
                let rest_s = frames_to_samples(f64::from(REST_FRAMES), SR).round() as i64;
                let pad_s = frames_to_samples(PHRASE_PAD_FRAMES as f64, SR).round() as i64;
                let lo = (head + rest_s - pad_s - whole_head).max(0) as usize;
                let hi = (lo + part.len()).min(whole.len()).min(again.len());
                if hi <= lo {
                    continue;
                }
                by_phrase.extend(ratio_db(&whole[lo..hi], &part[..hi - lo]));
                by_repeat.extend(ratio_db(&whole[lo..hi], &again[lo..hi]));
            }
        }
        assert!(by_phrase.len() >= 10, "比較できたフレーズ数: {}", by_phrase.len());
        let (split, repeat) = (db_sigma(&by_phrase), db_sigma(&by_repeat));
        println!("σ: フレーズ単位 {split:.3} dB / 全体をもう 1 回 {repeat:.3} dB");
        // 30 標本の σ 同士なので、比は 2 割ほど揺れる。
        assert!(split <= (repeat * 1.5).max(0.5), "σ = {split:.3} dB (もう 1 回描くと {repeat:.3} dB)");
    }

    /// 5 分 (= 単発 frame_synthesis が HTTP 500 になる長さ) の楽譜でも、全フレーズが
    /// 合成できること。
    #[test]
    #[ignore = "requires a running VOICEVOX engine at localhost:50021"]
    fn five_minute_song_renders_every_phrase() {
        use common::voicevox::DEFAULT_SINGER_ID;

        // 120 bpm で 600 拍 = 300 秒。2 拍ごとに 2 音 + 休符。
        let mut entries: Vec<NoteMetadata> = Vec::new();
        let mut id = 0u32;
        let mut beat = 0.0;
        while beat < 600.0 {
            for k in 0..2 {
                entries.push(NoteMetadata {
                    note_id: id,
                    start_beat: beat + f64::from(k) * 0.5,
                    duration_beats: 0.5,
                    pitch: 62,
                    velocity: 100,
                    lyric: "ら".into(),
                    clip_id: 1,
                    speaker_id: DEFAULT_SINGER_ID,
                    cell_base_beat: 0.0,
                });
                id += 1;
            }
            beat += 2.0;
        }
        let link = EngineLink::real_without_cache();
        let engine = Engine::identify(&link, &|| false).expect("engine");
        let job = job(entries, Vec::new());
        let mut renderer = PhraseRenderer::new(&engine, &job, None, Arc::default());
        let mut mem = MemoryCache::new();
        for item in renderer.place_cached(&mut mem).expect("cache") {
            assert_eq!(renderer.draw(item, &mut mem).expect("5 分の曲が完走する"), None);
        }
        let state = &renderer.state;
        assert_eq!(state.pending(), 0);
        assert!(state.total() > 100, "フレーズ数: {}", state.total());
        assert_eq!(state.drawn().voices, state.total() as usize);
    }
}
