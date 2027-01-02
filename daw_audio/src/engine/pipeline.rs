//! 1 project の描き溜め (`docs/plan_anticipative_render.md`)。進行役 (デバイスの callback) だけが呼ぶ。
//!
//! - **計画** ([`ProjectRt::plan_block`]): transport / 変調 / ランチャーを 1 ブロック進め、手が読む値をその slot へ写して
//!   pool へ流す。
//! - **消費** ([`ProjectRt::play`]): 一番古いブロックの完成を待って出し、画面へ見せる物 (メーター / transport / scope …) と
//!   録音の範囲をここで出す — どれも「いま聞こえているブロック」の値になる。
//!
//! 流れているブロックの手が触る物 (`scratch` / `cached_schedule` / slot / 便の `Arc` の中身) に、進行役は触らない。
//! 差し替えは流れが空のとき ([`ProjectRt::install_pending`])、便の旧い `Arc` は使っていたブロックが終わってから返す。

mod loop_edge;
mod present;
mod slot;
mod takes;
mod turn;

use self::slot::{BlockSlot, slot_index};
use super::*;
use crate::audio_worker::{Waited, buffer_period, spin_budget};
use crate::graph::follower::FOLLOWER_LAG_TICKS;
use crate::graph::notes::{NoteBlock, run_modulation};
use crate::graph::prepare_block;
use crate::graph::native::ScopeSink;
use crate::graph::render_graph::BLOCK_SLOTS;
use crate::graph::step::{BlockEvents, BlockIo, BufferParams, FlushNotes, LiveNotes, MasterMeters, run_serial};
use crate::launcher::LauncherBlock;
use crate::mixer::{HeldJob, LiveTracks, MAX_FRAMES, TrackOut, add_into};
use crate::mod_tick::{ModBlock, tick_of};
use crate::sequencer::NoteClock;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::time::{Duration, Instant};

/// 再生中に描き溜める長さ。
const AHEAD_MS: u64 = 100;
/// 停止中と、ランチャーにセルのある曲で描き溜める長さ (操作の遅れを短く保つ)。どの長さでも 2 回分は持つ。
const AHEAD_INTERACTIVE_MS: u64 = 20;
const AHEAD_MIN: u64 = 2;
/// Play / seek の後、描き溜めを待って無音を出してよい上限。
const PRIME_MS: u64 = 100;
/// 鍵盤で弾いたトラックを「生で弾いている」とみなし続ける長さ。
const HOT_SECS: u64 = 10;
/// 同時に覚える「生で弾いている」トラックの数。
const MAX_HOT: usize = 16;
/// 1 ブロックに積む鍵盤プレビューのノートの上限。
const MAX_PREVIEWS: usize = 256;
/// 使い終わりを待つ旧い便の数。満杯の間は新しい便を取り込まない。
const MAX_RETIRED: usize = 16;
/// Stop / seek の fade。
const FADE_MS: usize = 5;


/// 途切れずに再生している区間。
#[derive(Clone, Copy)]
struct Run {
    /// 頭の位置。
    start: u64,
    /// 次に続く位置。
    next: u64,
    /// 走り出したとき、もう曲末かその後ろだった。
    past_end: bool,
}

/// 描き溜めの状態。ブロックは通し番号で数え、器は `番号 % BLOCK_SLOTS`。
pub struct Pipeline {
    slots: Box<[BlockSlot]>,
    /// 次に計画する番号 / 次に出す番号。
    next: u64,
    play: u64,
    /// `play` のブロックのうち出し終えたフレーム数。
    offset: usize,
    /// 回の途中で切れたブロック (`loop_edge`) の後の、その回の残り (frames)。`0` = 次のブロックは新しい回の頭から。
    rest: usize,
    /// 回の途中で間に合わなかった: 残りのブロックを、次の回の同じ所から出す (回の頭とのそろいを保つ)。
    resume_at: usize,
    /// 下の bit から順に、次からブロックの終わりを待つ (捨てたブロックなら終わったかを見る) 1 度ごとに、まだ終わらないことにするか。
    #[cfg(test)]
    late: std::sync::atomic::AtomicU32,
    /// 次に計画するブロックは、前のブロックと辺でつながらない。
    fresh: bool,
    /// 流しているブロックが使う rig。
    rig: Option<Arc<WorkerRig>>,
    pending: Option<RtBundle>,
    /// `(この番号より前のブロックが使いうる, 旧い便)`。
    retired: Vec<(u64, RtBundle)>,
    /// 別のファイルを開いた回数。前の曲のブロックの値は、id が同じでも別の物なので画面へ出さない。
    opened: u64,
    flush_next: FlushNotes,
    clear_next: bool,
    /// 次のブロックで、鳴りかけのクリックを捨てる ([`BlockSlot::drop_click`])。
    drop_click_next: bool,
    fade_in_next: bool,
    /// `(トラックの id, ノート)`。
    previews_next: Vec<(u32, NoteTransition)>,
    /// 生で弾いているトラックの id と、そうみなす期限 (`planned_frames` の時計)。
    hot: Vec<(u32, u64)>,
    /// 描き溜めを待って無音にしている残り (frames)。
    priming: u64,
    planned_frames: u64,
    /// 前のブロックから続けて再生している区間 (`None` = 次の再生ブロックで始め直す)。
    run: Option<Run>,
    /// テンポの写像で位置を引き直した回数 ([`Self::tempo_changed`])。
    tempo_epoch: u64,
    /// 直前に出したブロックは録音中だった。
    recorded: bool,
    /// 直近に始めた録音の、録る範囲がもう聞こえた。
    record_heard: bool,
    /// 直近の回の長さと、同じ長さが続いた回数。
    period: (usize, u32),
    /// 試聴シーケンスの時計 (frames) と作業場。
    audition_frames: u64,
    audition: Vec<(u32, NoteTransition)>,
    /// 計画では曲末に着いて止まったが、まだ聞こえていない。
    ended: bool,
}

impl Pipeline {
    pub fn new(max_frames: usize) -> Self {
        Self {
            slots: (0..BLOCK_SLOTS).map(|_| BlockSlot::new(max_frames)).collect(),
            next: 0,
            play: 0,
            offset: 0,
            rest: 0,
            resume_at: 0,
            #[cfg(test)]
            late: std::sync::atomic::AtomicU32::new(0),
            fresh: true,
            rig: None,
            pending: None,
            retired: Vec::with_capacity(MAX_RETIRED),
            opened: 0,
            flush_next: FlushNotes::Keep,
            clear_next: false,
            drop_click_next: false,
            fade_in_next: false,
            previews_next: Vec::with_capacity(MAX_PREVIEWS),
            hot: Vec::with_capacity(MAX_HOT),
            priming: 0,
            planned_frames: 0,
            run: None,
            tempo_epoch: 0,
            recorded: false,
            record_heard: false,
            period: (0, 0),
            audition_frames: 0,
            audition: Vec::with_capacity(MAX_PREVIEWS),
            ended: false,
        }
    }

    fn slot(&self, seq: u64) -> &BlockSlot {
        &self.slots[slot_index(seq)]
    }

    fn slot_mut(&mut self, seq: u64) -> &mut BlockSlot {
        &mut self.slots[slot_index(seq)]
    }

    fn pool(&self) -> Option<&crate::audio_worker::AudioWorkerPool> {
        self.rig.as_deref().and_then(|r| r.pool.as_ref())
    }

    fn is_done(&self, lane: usize, seq: u64) -> bool {
        self.pool().is_none_or(|p| p.is_done(lane, slot_index(seq)))
    }

    #[cfg(test)]
    fn told_late(&self) -> bool {
        let bits = self.late.load(Ordering::Relaxed);
        self.late.store(bits >> 1, Ordering::Relaxed);
        bits & 1 == 1
    }

    /// テンポの写像が替わって、再生位置を `from` から `to` へ引き直した。流し済みのブロックの位置は古い写像の値
    /// ([`ProjectRt::slot_sample`])。
    pub(super) fn tempo_changed(&mut self, from: u64, to: u64) {
        self.tempo_epoch += 1;
        self.run = self.run.filter(|r| r.next == from).map(|r| Run { start: to, next: to, ..r });
    }

    /// 捨てていないブロックのうち、`from` 以後で一番早い物。
    fn first_live(&self, from: u64) -> Option<u64> {
        (from..self.next).find(|&q| !self.slot(q).is_cancelled())
    }

    /// ブロックごとの、生で弾くトラックの一覧の器。
    pub(super) fn swap_live(&mut self, new: &mut [LiveTracks]) {
        for (slot, new) in self.slots.iter_mut().zip(new) {
            if new.held.capacity() > slot.live.held.capacity() {
                std::mem::swap(&mut slot.live, new);
            }
        }
    }

    /// ブロックごとの行の器。
    pub(super) fn outs(&mut self) -> impl Iterator<Item = &mut Vec<TrackOut>> {
        self.slots.iter_mut().map(|s| &mut s.outs)
    }

    /// 別の曲になった: 鍵盤で弾いた物も、弾いていたトラックも、前の曲の物。
    pub(super) fn forget_played(&mut self) {
        self.previews_next.clear();
        self.hot.clear();
    }

    /// 次のブロックへ渡す鍵盤プレビューの数。
    #[cfg(test)]
    pub(crate) fn previews_waiting(&self) -> usize {
        self.previews_next.len()
    }

    /// 流れているブロックの手が、project の物に触っているかもしれない。
    pub fn open(&self, lane: usize) -> bool {
        self.pool().is_some_and(|p| p.lane_open(lane))
    }

    /// 札を取っていない手を流す (`monitor` の手も含めるか)。
    fn release_held(&mut self, lane: usize, seq: u64, monitor: bool) {
        let i = slot_index(seq);
        let mut k = 0;
        while let Some(h) = self.slots[i].live.held.get(k).copied() {
            if h.monitor && !monitor {
                k += 1;
                continue;
            }
            self.slots[i].live.held.swap_remove(k);
            if let Some(pool) = self.pool() {
                pool.release(lane, i, h.job);
            }
        }
    }
}

/// [`ProjectRt::play`] の結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Played {
    Ok,
    /// 再生中のブロックが間に合わず無音を出した。
    Missed,
}

impl ProjectRt {
    pub(super) fn lane(&self) -> usize {
        self.telemetry_slot
    }

    /// pool に見捨てられたブロックを、止まった runner がまだ持っている。RT はこの間 project に触らない。
    #[must_use]
    pub fn is_frozen(&self) -> bool {
        self.pipe.pool().is_some_and(|p| p.is_stalled() && p.lane_open(self.lane()))
    }

    /// 流れているブロックが project の物に触りうる (返却・解放してはいけない)。
    #[must_use]
    pub fn in_flight(&self) -> bool {
        self.pipe.open(self.lane())
    }

    /// 描き溜めを全部捨てる (閉じる / 書き出しに譲る / デバイスを止める)。
    pub fn cancel_all(&mut self) {
        if self.is_frozen() {
            return;
        }
        self.rewind(false);
        // 途中まで出した回の、まだ出していないブロックも残る。出す回はもう来ないかもしれないので、留めた手はここで流す
        // (流さないと、閉じた project を返せず、書き出しも始められない)。
        let lane = self.lane();
        for seq in self.pipe.play..self.pipe.next {
            self.pipe.release_held(lane, seq, true);
        }
    }

    /// 書き出し中の 1 回: 描き溜めを捨て (plugin を書き出しに譲る)、今の位置だけを見せる。
    pub(super) fn idle_for_export(&mut self, telemetry: &ProjectTelemetry, io: crate::device::input::DeviceIo<'_>, n: usize) {
        self.cancel_all();
        self.skip_cancelled();
        // r.md #87: 書き出し中に届いたローンチ操作は捨てる。溜めておくと、書き出し明けに全部同時に発火する。
        self.launcher.close_takes();
        self.launcher.clear_requests();
        let playhead = self.shared.playhead.load(Ordering::Acquire);
        // r.md #156: 進行中のオーディオ入力の録音を閉じる。
        self.take.observe(TakeBlock {
            live: false,
            playhead,
            beat: self.playhead_beats,
            out_frame: io.out_frame,
            frames: n as u32,
            latency: 0,
            pdc: 0,
        });
        TransportSnapshot {
            playhead,
            beat: self.playhead_beats,
            playing: self.playing,
            preroll: self.count_in.left,
            recording_live: false,
        }
        .publish(telemetry);
    }

    /// 描き溜めを捨てて、transport を捨てた先頭の位置へ戻す。`keep_turn` なら次に出す回だけは残して fade-out する。
    fn rewind(&mut self, keep_turn: bool) {
        if std::mem::take(&mut self.pipe.ended) {
            // 計画では曲末で止まっていた: まだ聞こえていないので、止まる前に戻す (止めるなら呼び側が止める)。
            self.playing = true;
            for seq in self.pipe.play..self.pipe.next {
                self.pipe.slot_mut(seq).ends = false;
            }
        }
        // 前の巻き戻しで捨てたブロックは、手が終わるまで列に残っている: 数えない (位置も戻さない)。
        let Some(head) = self.pipe.first_live(self.pipe.play) else { return };
        let partly = self.pipe.offset > 0;
        // Play / seek の後の無音の間は、まだ何も聞こえていない: 残すと、行かなかった位置の音が一瞬だけ鳴る。
        let unheard = self.pipe.priming > 0 && self.pipe.slot(head).playing && !self.pipe.slot(head).last;
        let keep = partly || (keep_turn && !unheard);
        let first = if keep { self.keep_turn(head) } else { Some(head) };
        let Some(first) = first else { return };
        let waiting = self.pipe.previews_next.len();
        self.undo_takes(first);
        for seq in first..self.pipe.next {
            self.cancel_block(seq);
        }
        // 引き継いだノートは、次のブロックに積んである物より前に起きたこと。
        self.pipe.previews_next.rotate_left(waiting);
        self.restore_transport(first);
        if keep {
            // 残した回の続きには描かない。
            self.pipe.rest = 0;
        }
    }

    /// ブロック `seq` を捨てる。走ったかもしれない手の後始末は次のブロックへ引き継ぐ。
    fn cancel_block(&mut self, seq: u64) {
        let i = slot_index(seq);
        let pipe = &mut self.pipe;
        let s = &mut pipe.slots[i];
        if s.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        pipe.clear_next |= s.clear_ledger;
        pipe.drop_click_next |= s.drop_click;
        // 鍵盤のノートは、まだ走っていないと分かる物は全部、走ったかもしれない物は Off だけ (On を二度鳴らさない)。
        for &(track_id, ev) in s.previews.iter().chain(s.live_notes.notes()) {
            let fresh = s.live.held.iter().any(|h| h.track_id == track_id);
            if (fresh || matches!(ev, NoteTransition::Off { .. })) && pipe.previews_next.len() < MAX_PREVIEWS {
                pipe.previews_next.push((track_id, ev));
            }
        }
        let lane = self.lane();
        self.pipe.release_held(lane, seq, true);
    }

    /// 捨てたブロック `first` の頭の時点へ transport を戻す。
    fn restore_transport(&mut self, first: u64) {
        let s = self.pipe.slot(first);
        let (playhead, beat, playing, preroll, jumped, rest) =
            (self.slot_sample(s, s.playhead, s.beat), s.beat, s.playing, s.preroll, s.jumped, s.rest);
        self.mod_tick.wrapped = s.wrapped;
        self.shared.playhead.store(playhead, Ordering::Release);
        // 戻しはユーザーの seek ではない: 位置の跳びとして検出させず、ランチャーの時計は捨てた分の跳びだけを戻す。
        self.last_known_playhead = playhead;
        self.playhead_beats = beat;
        self.playing = playing;
        self.launcher.rewind_to(jumped);
        self.pipe.rest = rest;
        self.mod_tick.request_locate();
        // 打ち切った count-in には戻らない。
        if self.count_in.total > 0 {
            self.count_in.left = preroll;
        }
        // 捨てたブロックで鳴り始めたかもしれない音を止める。
        self.pipe.flush_next = FlushNotes::All;
        self.pipe.run = None;
    }

    /// slot の位置 `sample` (拍 `beat`) を、今のテンポの写像の位置で返す。
    fn slot_sample(&self, s: &BlockSlot, sample: u64, beat: f64) -> u64 {
        if s.tempo_epoch == self.pipe.tempo_epoch {
            sample
        } else {
            self.tempo_map.beat_to_samples(beat, self.last_sample_rate)
        }
    }

    /// 走っているか (count-in 込み。描き溜めに残っている分も含む) — デバイスの idle park 判定用。
    #[must_use]
    pub fn is_rolling(&self) -> bool {
        self.playing
            || self.count_in.left > 0
            || (self.pipe.play..self.pipe.next).any(|q| {
                let s = self.pipe.slot(q);
                s.playing && !s.is_cancelled()
            })
    }

    /// 1 回の前段: 便の受け取りと transport の要求の消費。**書き出し gate より前に、全 project について**呼ぶ
    /// (r.md #51 — 要求を溜めたまま return すると溜まった Play が後で勝手に発火する)。
    pub(super) fn begin_buffer(&mut self) {
        self.return_retired();
        self.receive_bundles();
        self.consume_transport_requests();
    }

    /// GUI からの seek と Play / Stop の要求を消費する。seek を `playhead` に反映するのは audio thread だけ
    /// (`ProjectShared::pending_seek` の doc)。`swap` で消費する (多重要求は last-wins)。
    pub(super) fn consume_transport_requests(&mut self) {
        let shared = Arc::clone(&self.shared);
        let desired = PlaybackCommand::from_u8(shared.playback.load(Ordering::Acquire));
        let seek = shared.pending_seek.swap(NO_PENDING_SEEK, Ordering::AcqRel);
        let count_in = shared.pending_count_in.swap(NO_PENDING_COUNT_IN, Ordering::AcqRel);
        if count_in == 0 {
            self.count_in = CountIn::default();
        }
        let stop = desired == PlaybackCommand::Stop && (self.playing || self.pipe.ended);
        if seek != NO_PENDING_SEEK || stop {
            self.rewind(true);
            // 跳び越した Off は二度と出ないので、seek でも Stop と同じ一括消音を通す。
            self.pipe.flush_next = FlushNotes::All;
        }
        if seek != NO_PENDING_SEEK {
            shared.playhead.store(seek, Ordering::Release);
            self.pipe.drop_click_next = true;
            self.prime();
        }
        match (self.playing, desired) {
            // 計画が先に曲末へ着いただけで、`playback` はまだ Play のまま (聞こえたときに下ろす)。
            (false, _) if self.pipe.ended => {}
            (false, cmd @ (PlaybackCommand::Play | PlaybackCommand::PlayContinue)) => {
                self.playing = true;
                let total = if count_in == NO_PENDING_COUNT_IN { 0 } else { count_in };
                self.count_in = CountIn { total, left: total };
                // r.md #87 §1.4: 再生の起点は **ユーザーが最後に撃った状態**。r.md #118: 「停止位置から続ける」 は
                // 撃ち直さない — 走行状態は停止中も残っている。
                if cmd == PlaybackCommand::Play {
                    self.launcher.arm_reseed();
                }
                // 止まっている間に評価した刻みは、その時のセルとカーブの値。鳴らし始めの分は今の値で作り直す。
                self.mod_tick.request_locate();
                // Play は現在の playhead からそのまま再生する (頭出しは GUI が所有する)。`pending_offs` は捨てない
                // (r.md #131: 実行から外れている行の予約が残っている)。
                self.pipe.clear_next = true;
                self.prime();
            }
            (true, PlaybackCommand::Stop) => {
                self.playing = false;
                self.launcher.close_takes();
                self.pipe.priming = 0;
                // count-in は「再生中」の一形態なので、止めたら一緒に捨てる。
                self.count_in = CountIn::default();
            }
            _ => {}
        }
    }

    /// ランチャーの操作を積む。
    pub(super) fn push_launch(&mut self, req: crate::launcher::runtime::LaunchRequest) {
        use common::protocol::RowRecording;
        let starts = matches!(req, crate::launcher::runtime::LaunchRequest::Recording { recording, .. } if recording != RowRecording::Off);
        // 録音がもう聞こえていれば、返した行はアレンジのまま鳴っていた: 描き溜めはそのまま出す。
        if self.launcher.push_request(req) && !self.pipe.record_heard {
            self.rewind(true);
        }
        self.pipe.record_heard &= !starts;
    }

    fn prime(&mut self) {
        self.pipe.priming = u64::from(self.last_sample_rate) * PRIME_MS / 1000;
    }

    /// 鍵盤プレビュー: 札で留めてある一番早いブロックへ、無ければ次に計画するブロックへ。
    pub(super) fn push_preview(&mut self, track_id: u32, ev: NoteTransition) {
        self.mark_hot(track_id);
        for seq in self.pipe.play..self.pipe.next {
            let s = self.pipe.slot(seq);
            if !s.is_cancelled() && s.live.held.iter().any(|h| h.track_id == track_id) {
                // SAFETY: この track の手は札で留まっている。
                unsafe { s.live_notes.push(track_id, ev) };
                return;
            }
        }
        if self.pipe.previews_next.len() < MAX_PREVIEWS {
            self.pipe.previews_next.push((track_id, ev));
        }
    }

    /// トラック `track_id` を「生で弾いている」とみなす期限を延ばす。
    fn mark_hot(&mut self, track_id: u32) {
        let until = self.pipe.planned_frames + u64::from(self.last_sample_rate) * HOT_SECS;
        if let Some(h) = self.pipe.hot.iter_mut().find(|h| h.0 == track_id) {
            h.1 = until;
        } else if self.pipe.hot.len() < MAX_HOT {
            self.pipe.hot.push((track_id, until));
        }
    }

    /// 試聴シーケンスを 1 回ぶん進め、鍵盤で弾いたのと同じ口 ([`Self::push_preview`]) へ流す。
    ///
    /// 計画でなく出す回に進めるので、描き溜めを捨てても試聴は欠けない。鳴らすトラックが先のブロックまで描き終わって
    /// いる間は、留められるブロックが来るまで待つ (ノートの間隔が詰まらない)。
    fn step_audition(&mut self, ctx: &mut DeviceCtx<'_>, coming: u64, n: usize) {
        if let Some(id) = self.preview_sequence.as_deref().map(|q| q.track_id)
            && let Some(at) = self.song_index.track_pos(id)
        {
            self.mark_hot(id);
            let holds = |q: u64| self.pipe.slot(q).live.held.iter().any(|h| h.track_id == id);
            let can_hold = self.cached_schedule.graph.process_job(at as u32).is_some();
            if can_hold && self.pipe.first_live(coming).is_some_and(|q| !holds(q)) {
                return;
            }
        }
        let mut out = std::mem::take(&mut self.pipe.audition);
        ctx.sampler_rt.step_preview_sequence(
            self.key,
            self.preview_sequence.as_deref(),
            Some(&self.song_index),
            &mut out,
            self.pipe.audition_frames,
            n,
        );
        self.pipe.audition_frames += n as u64;
        for (track_id, ev) in out.drain(..) {
            self.push_preview(track_id, ev);
        }
        self.pipe.audition = out;
    }

    /// 使い終わった旧い便を off-thread へ返す。出し終えるまで待つ — slot が便の中の `Arc` を写して持っている間に返すと、
    /// 最後の参照を RT で落としうる。
    fn return_retired(&mut self) {
        while let Some(&(mark, _)) = self.pipe.retired.first() {
            if self.bundle_recycle_tx.is_full() || self.pipe.play < mark {
                return;
            }
            let (_, bundle) = self.pipe.retired.remove(0);
            let _ = self.bundle_recycle_tx.push(bundle);
        }
    }

    /// 届いた便を 1 つに畳む (`RtBundle::supersede`)。まだ誰も使っていない残骸はすぐ返す。
    fn receive_bundles(&mut self) {
        while !self.bundle_recycle_tx.is_full() {
            let Ok(mut bundle) = self.bundle_rx.pop() else { break };
            if let Some(skipped) = self.pipe.pending.take() {
                let _ = self.bundle_recycle_tx.push(bundle.supersede(skipped));
            }
            self.pipe.pending = Some(bundle);
        }
        // 別のファイルを開いた: 前の曲の描き溜めは鳴らさない。
        if self.pipe.pending.as_ref().is_some_and(|b| b.reset_song_scoped_state) {
            self.rewind(true);
        }
    }

    /// 待っている便と rig を差し込む。`false` = 流れているブロックが使っているので、空くまで計画を止める。
    fn install_pending(&mut self, worker: Option<&Arc<WorkerRig>>, recycle: &mut rtrb::Producer<DeviceBundle>) -> bool {
        let open = self.pipe.open(self.lane());
        if !same_arc(self.pipe.rig.as_ref(), worker) {
            if open || recycle.is_full() {
                return false;
            }
            let old = std::mem::replace(&mut self.pipe.rig, worker.cloned());
            let _ = recycle.push(DeviceBundle { worker: old, sampler: None });
            self.pipe.fresh = true;
        }
        self.install_deliveries(open)
    }

    /// 待っている便とストレッチ済み素材を差し込む (`open` = 流れているブロックがある)。
    fn install_deliveries(&mut self, open: bool) -> bool {
        if let Some(b) = &self.pipe.pending {
            let swaps_shared = b.schedule.is_some()
                || b.scratch_growth.is_some()
                || b.launcher_growth.is_some()
                || b.mod_plan.is_some()
                || b.follower_maps.is_some()
                || b.input_stage.is_some()
                || !Arc::ptr_eq(&b.chord_audition, &self.chord_audition);
            if (swaps_shared && open) || self.pipe.retired.len() == MAX_RETIRED {
                return false;
            }
            if let Some(b) = self.pipe.pending.take() {
                self.pipe.opened += u64::from(b.reset_song_scoped_state);
                let new_schedule = b.schedule.is_some();
                let old = self.install_bundle(b);
                self.pipe.fresh |= new_schedule;
                let mark = self.pipe.next;
                self.pipe.retired.push((mark, old));
            }
        }
        // 行がまだ届いていない便は取り込まない (`refresh_stretch_pools`)。
        if self.stretch_pool_rx.peek().is_ok() {
            if open {
                return false;
            }
            self.refresh_stretch_pools();
        }
        true
    }

    /// 1 回の前段の、便の部分だけ (流れているブロックの無い project で)。
    #[cfg(test)]
    pub(crate) fn refresh_bundle(&mut self) {
        self.receive_bundles();
        assert!(self.install_deliveries(false));
        self.return_retired();
    }

    /// 変調の写しの器を slot と入れ替える ([`Self::install_bundle`] の一部。流れが空のときだけ)。描き終えて聞こえるのを
    /// 待っているブロックは、画面へ出す値を引き継ぐ。
    pub(super) fn swap_mod_blocks(&mut self, new: &mut [ModBlock]) {
        for seq in self.pipe.play..self.pipe.next {
            let i = slot_index(seq);
            if let Some(new) = new.get_mut(i) {
                new.keep_shown(&self.pipe.slots[i].mods);
            }
        }
        for (slot, new) in self.pipe.slots.iter_mut().zip(new) {
            std::mem::swap(&mut slot.mods, new);
        }
    }

    /// ランチャーの写しの器を slot と入れ替える (同上)。
    pub(super) fn swap_launcher_blocks(&mut self, new: &mut [LauncherBlock]) {
        for (slot, new) in self.pipe.slots.iter_mut().zip(new) {
            std::mem::swap(&mut slot.launcher, new);
        }
    }

    /// 今の schedule が運んできた GR の器を、中身を引き継いで slot と入れ替える (流れが空のときだけ)。
    pub(super) fn swap_meter_bufs(&mut self) {
        for (owner, bufs) in &mut self.cached_schedule.meter_bufs {
            for (slot, buf) in self.pipe.slots.iter_mut().zip(bufs) {
                let gr = if *owner == crate::graph::schedule::MASTER_OWNER {
                    Some(&mut slot.meters.readouts)
                } else {
                    slot.outs.get_mut(*owner as usize).map(|o| &mut o.readouts)
                };
                if let Some(gr) = gr.filter(|gr| gr.capacity() < buf.capacity()) {
                    buf.extend_from_slice(gr);
                    std::mem::swap(gr, buf);
                }
            }
        }
    }

    /// 変調の値面を作るのに、流したブロックの結果 (envelope follower / 最新ノート) が要る曲か。
    fn reads_rendered(&self) -> bool {
        self.follower_maps.env_of_slot.iter().any(|&i| i != u16::MAX) || self.mod_tick.plan.reads_notes()
    }

    /// 次のブロック (`playhead` から `n` フレーム) は、流れているブロックが終わるまで計画できない。
    ///
    /// 最新ノートは直前のブロックが決めるので、全部終わるのを待つ。envelope follower は決まった刻みだけ
    /// ([`FOLLOWER_LAG_TICKS`]) 遅れて読むので、読む刻みを書くブロックさえ終わっていれば、その後のブロックは流れていて
    /// よい。読む刻みが続けて再生している区間の外に出る間は、どの記録に当たるかが描く順で変わるので全部待つ。
    fn waits_for_rendered(&self, playhead: u64, n: usize) -> bool {
        let lane = self.lane();
        if !self.pipe.open(lane) {
            return false;
        }
        if self.pipe.fresh || self.mod_tick.plan.reads_notes() {
            return true;
        }
        if !self.reads_rendered() {
            return false;
        }
        let first = tick_of(playhead) - FOLLOWER_LAG_TICKS;
        let last = tick_of(playhead + (n as u64).saturating_sub(1)) + 1 - FOLLOWER_LAG_TICKS;
        if last < 0 {
            // 曲頭より前は、記録を見ずに無音。
            return false;
        }
        let Some(Run { start, .. }) = self.pipe.run.filter(|r| self.playing && r.next == playhead) else { return true };
        first <= tick_of(start)
            || (self.pipe.play..self.pipe.next)
                .any(|q| !self.pipe.is_done(lane, q) && tick_of(self.pipe.slot(q).playhead) < last)
    }

    /// 今、先のブロックを描き溜めている。
    #[must_use]
    pub fn is_ahead(&self) -> bool {
        self.pipe.first_live(self.pipe.play).is_some()
    }

    /// 次に出すブロックの順番 (`RenderCtx::due`)。
    #[must_use]
    pub fn head_due(&self) -> Option<u32> {
        self.pipe.first_live(self.pipe.play).map(|q| self.pipe.slot(q).due)
    }

    /// 次のブロックを計画して流す (`period` = デバイスの 1 回の長さ。ブロックはそれか、ループの端で割った長さ)。
    /// `at` = すぐ出すブロックなら、この回の中の位置。`false` = 今は計画できない (差し替え待ち / 前のブロック待ち / 器が無い)。
    fn plan_block(&mut self, ctx: &mut DeviceCtx<'_>, sample_rate: u32, period: usize, at: usize) -> bool {
        if self.pipe.next - self.pipe.play >= BLOCK_SLOTS as u64 - 1 {
            return false;
        }
        if !self.install_pending(ctx.worker, ctx.device_recycle) {
            // 流れているブロックを早く終わらせる: 留めたままだと、差し替えた後に描き溜めが 1 つも残らない。
            let lane = self.lane();
            for seq in self.pipe.play..self.pipe.next {
                self.pipe.release_held(lane, seq, false);
            }
            return false;
        }
        let rest = self.pipe.rest;
        let room = if rest > 0 { rest.min(period) } else { period };
        if self.waits_for_rendered(self.shared.playhead.load(Ordering::Acquire), room) {
            return false;
        }
        let seq = self.pipe.next;
        let due = ctx.tick.wrapping_add(self.pipe.turns() as u32);
        let song_arc = self.cached_song.clone();
        let song = song_arc.as_deref();
        let playhead = self.shared.playhead.load(Ordering::Acquire);
        let preroll = self.count_in.left;
        let playing = self.playing;
        let counting_in = preroll > 0 && playing;
        // count-in のブロックも、出発する位置の拍を持つ。
        self.advance_transport_head(song, playhead, sample_rate);
        self.last_known_playhead = playhead;
        let head = song.filter(|_| !counting_in).and_then(|s| self.mod_head(s, playhead, sample_rate));
        // count-in もその終わりで割る: 曲は最後のクリックのちょうど 1 拍後から始まる。
        let to_song = usize::try_from(preroll).unwrap_or(usize::MAX);
        let n = if counting_in { room.min(to_song) } else { self.block_len(song, head, playhead, room, period, sample_rate) };
        self.pipe.rest = room - n;
        {
            let (flush, clear) =
                (std::mem::take(&mut self.pipe.flush_next), std::mem::take(&mut self.pipe.clear_next));
            let fade_in = std::mem::take(&mut self.pipe.fade_in_next) && !playing;
            let (opened, tempo_epoch) = (self.pipe.opened, self.pipe.tempo_epoch);
            let s = &mut self.pipe.slots[slot_index(seq)];
            s.previews.clear();
            std::mem::swap(&mut s.previews, &mut self.pipe.previews_next);
            s.live_notes.clear();
            s.live.held.clear();
            s.live.monitored.clear();
            s.scope.clear();
            s.takes.clear();
            s.scope_watch = self.device_scope_watch;
            *s.cancelled.get_mut() = false;
            (s.frames, s.playing, s.playhead, s.preroll, s.opened) = (n, playing, playhead, 0, opened);
            (s.click, s.ends, s.last, s.fade_out, s.fade_in, s.rendered) = (false, false, false, None, fade_in, false);
            (s.due, s.tempo_epoch, s.jumped) = (due, tempo_epoch, self.launcher.jump_mark());
            (s.rest, s.left, s.input_at, s.wrapped) = (rest, room - n, at, self.mod_tick.wrapped);
            // count-in の次は曲の位置へ跳ぶ。
            s.cut = counting_in && n == to_song;
            s.latency = self.cached_schedule.master_latency_samples;
            s.time_sig = song.map_or((4, 4), |s| s.time_sig);
            (s.flush_notes, s.clear_ledger) = (flush, clear);
            s.drop_click = std::mem::take(&mut self.pipe.drop_click_next);
            s.l[..n].fill(0.0);
            s.r[..n].fill(0.0);
        }
        self.pipe.next += 1;
        self.pipe.planned_frames += n as u64;

        // Phase 7 B4 Step C: count-in — 曲は描かずクリックだけ。Stop が届いていればここには来ない。
        if counting_in {
            let elapsed = self.count_in.total.saturating_sub(preroll);
            self.count_in.left = preroll.saturating_sub(n as u64);
            // count-in 中のローンチ操作は溜めない (録音の開始で返す行だけは預かる)。
            self.launcher.hold_through_count_in();
            let (beat, bpm) = (self.playhead_beats, song.map_or(120.0, |s| s.bpm).max(1.0));
            let s = &mut self.pipe.slots[slot_index(seq)];
            (s.click, s.click_at, s.preroll, s.bpm) = (true, elapsed, preroll, bpm);
            (s.beat, s.end_playhead, s.end_beat) = (beat, playhead, beat);
            self.launcher.snapshot_shown(&mut s.launcher);
            // 手を流さないので、頭で起きることは最初の本物のブロックへ残す (離した鍵の Off を失くさない)。
            std::mem::swap(&mut s.previews, &mut self.pipe.previews_next);
            (self.pipe.flush_next, self.pipe.clear_next) = (s.flush_notes, s.clear_ledger);
            // 手を流さないブロックが挟まるので、次のブロックは前の手とつながらない。
            self.pipe.fresh = true;
            self.pipe.run = None;
            return true;
        }

        if let Some(head) = head {
            self.playhead_beats = head.beat;
        }
        // Tempo lane を録音中は curve eval を skip して constant fallback。
        let tempo_recording = self
            .recording_lanes
            .contains(&(common::model::MASTER_TRACK_ID, common::model::AutomationTarget::SongTempo));
        #[allow(clippy::cast_possible_truncation)]
        let bpm: f32 = match song {
            Some(s) if tempo_recording => s.bpm,
            _ => head.map_or(120.0, |h| h.bpm as f32),
        };
        let beat = self.playhead_beats;
        {
            let s = self.pipe.slot_mut(seq);
            (s.beat, s.bpm) = (beat, bpm);
            s.click = playing;
        }
        let run = self.pipe.run.filter(|r| r.next == playhead);
        let run = run.unwrap_or_else(|| Run { start: playhead, next: playhead, past_end: self.at_song_end(playhead, beat) });
        self.pipe.run = playing.then_some(Run { next: playhead + n as u64, ..run });
        match song {
            Some(song) => self.submit_block(ctx, song, seq, sample_rate, n, bpm),
            None => self.pipe.fresh = true,
        }
        self.advance_transport_tail(song, seq, playhead, n, bpm, sample_rate);
        true
    }

    /// seek / ループ / Play で位置が跳んでいたら、拍・ランチャー・変調の位相を張り直す。
    fn advance_transport_head(&mut self, song: Option<&Song>, playhead: u64, sample_rate: u32) {
        if playhead == self.last_known_playhead {
            return;
        }
        // 跳びの起点は **前のブロックの末尾** (`last_known_playhead`)。
        let prev_beats = self.tempo_map.samples_to_beat(self.last_known_playhead, sample_rate);
        self.playhead_beats = self.tempo_map.samples_to_beat(playhead, sample_rate);
        // r.md #87: 跳んだぶんだけランチャーの絶対拍も動かす。
        self.launcher.on_transport_jump(self.playhead_beats - prev_beats);
        // r.md #89: 積分 tier は位相表の breakpoint から同じ漸化式で前進するので、どこから再生しても同じ位相。
        self.locate_mod(song, playhead, sample_rate);
    }

    /// slot `i` へ描く前に、今の schedule が実行しない行を無音にする ([`TrackOut::set_idle`])。
    pub(super) fn silence_idle_rows(&mut self, i: usize) {
        let programs = &self.cached_schedule.track_programs;
        for (row, out) in self.pipe.slots[i].outs.iter_mut().enumerate() {
            out.set_idle(crate::mixer::row_is_idle(programs.get(row)));
        }
    }

    /// 手が読む値を slot へ写し、文脈を組んで流す (pool が無ければその場で直列に描く)。
    fn submit_block(&mut self, ctx: &mut DeviceCtx<'_>, song: &Song, seq: u64, sample_rate: u32, n: usize, bpm: f32) {
        let (lane, i) = (self.lane(), slot_index(seq));
        let playing = self.playing;
        // r.md #87: 行ごとの時間軸。r.md #161: フォローアクションの on/off は「聴き方」(Song の外)。
        let span = crate::launcher::runtime::BufferSpan::new(self.playhead_beats, bpm, sample_rate, n as u32);
        self.launcher.set_follow_enabled(self.shared.follow_actions_enabled.load(Ordering::Acquire));
        let recording = playing && self.shared.recording_requested.load(Ordering::Acquire);
        self.launcher.hold_recorded_rows(song, &self.song_index, recording, &self.recording_lanes);
        self.launcher.begin_takes(span, playing, seq, sample_rate);
        self.launcher.update(song, &self.song_index, span, song.global_launch_quantize, self.was_playing);
        self.launcher.snapshot_takes(&mut self.pipe.slots[i].takes);
        self.was_playing = playing;
        self.pipe.slots[i].index = Some(Arc::clone(&self.song_index));
        self.pipe.slots[i].jumped = self.launcher.jump_mark();
        self.pipe.slots[i].launcher.rows.copy_from(self.launcher.rows());
        self.run_mod_ticks(song, seq, n as u32, bpm, sample_rate);
        self.mod_tick.snapshot_into(&mut self.pipe.slots[i].mods);
        let tempo = self.mod_tick.buffer_tempo(bpm, self.pipe.slots[i].playhead, n as u32, sample_rate);
        self.silence_idle_rows(i);
        self.hold_live_tracks(song, i, ctx.scope.is_some());
        if self.pipe.pool().is_none() {
            // この場で描くので、入力も今写す。
            self.fill_input(ctx, i, self.pipe.slots[i].input_at);
        }

        let fresh = std::mem::take(&mut self.pipe.fresh);
        let sampler_tap = SamplerRt::snapshot_request(ctx.sampler, Some(&self.song_index));
        let native_io = NativeIo {
            sc_listen: self.shared.sc_listen_device.load(Ordering::Acquire),
            delta: std::array::from_fn(|k| self.shared.delta_devices[k].load(Ordering::Acquire)),
            rings_bypassed: true,
            ..NativeIo::default()
        };
        let master_gain = f32::from_bits(self.shared.master_gain.load(Ordering::Relaxed));
        let schedule = &raw mut self.cached_schedule;
        let scratch = (self.scratch.as_mut_ptr(), self.scratch.len());
        let limiter = &raw mut self.master_limiter;
        let rig = self.pipe.rig.as_deref().map(std::ptr::from_ref);
        let slot = &raw mut self.pipe.slots[i];
        // SAFETY: 文脈が指す物は全部 heap の project の中か、便の `Arc` の中身で、このブロックが終わるまで動かさない・
        // 返さない (`install_pending` は流れが空のときだけ差し替え、旧い便は `return_retired` まで持つ。project 自身は
        // `in_flight` の間は返さない)。slot の可変な借用は互いに別の field。
        let ctx_block = unsafe {
            let s = &mut *slot;
            s.rendered = true;
            let params = BufferParams {
                sample_rate,
                frames: n as u32,
                playing,
                any_solo: false,
                recording_lanes: &*Arc::as_ptr(&self.recording_lanes),
                current_bpm: bpm,
                tempo,
                playhead_beats: s.beat,
                loop_region: self.loop_region,
                mod_plane: s.mods.plane(&*Arc::as_ptr(&self.mod_tick.plan)),
                follower_drive: s.mods.follower_drive(&*std::ptr::from_ref(&self.follower_maps.cols[..]), s.playhead),
                rows: &s.launcher.rows,
                native_io: NativeIo {
                    scopes: ctx.scope.is_some().then_some(DeviceScopeTap { sink: &s.scope, watch: &s.scope_watch }),
                    input: (!s.live.monitored.is_empty()).then_some(&*std::ptr::from_ref(&self.input_stage)),
                    chord_audition: Some(&*Arc::as_ptr(&self.chord_audition)),
                    ..native_io
                },
                transpose: 0,
                master_gain,
            };
            let io = BlockIo {
                outs: &mut s.outs,
                master_l: &mut s.l[..n],
                master_r: &mut s.r[..n],
                meters: &mut s.meters,
                events: BlockEvents {
                    flush_notes: s.flush_notes,
                    clear_ledger: s.clear_ledger,
                    previews: &s.previews,
                    live: Some(&s.live_notes),
                    monitored: &s.live.monitored,
                    sampler_tap,
                    number: seq,
                    ends_at: self.loop_region.wraps_at(),
                },
                cancelled: Some(&s.cancelled),
                due: s.due,
                next_slot: Some((i + 1) % BLOCK_SLOTS),
            };
            prepare_block(
                &*std::ptr::from_ref(song),
                &*Arc::as_ptr(&self.song_index),
                schedule,
                scratch,
                io,
                limiter,
                &*Arc::as_ptr(&self.plugin_refs),
                &*Arc::as_ptr(&self.audio_clip_renderer),
                rig.map(|r| &*r),
                params,
            )
        };
        match self.pipe.pool() {
            Some(pool) => {
                let held = &self.pipe.slots[i].live.held;
                if !pool.submit(lane, i, ctx_block, fresh, |j| held.iter().any(|h| h.job == j)) {
                    // stall した pool: 無音のブロック (立て直した rig が届くまで)。
                    self.pipe.fresh = true;
                    let s = &mut self.pipe.slots[i];
                    s.live.held.clear();
                    s.silence();
                }
            }
            None => {
                self.pipe.fresh = true;
                self.pipe.slots[i].live.held.clear();
                run_serial(&ctx_block);
            }
        }
    }

    /// r.md #89: ブロック `seq` の変調の値面を作る (行の供給元が要るので `launcher.update` の後)。
    fn run_mod_ticks(&mut self, song: &Song, seq: u64, frames: u32, bpm: f32, sample_rate: u32) {
        let s = &self.pipe.slots[slot_index(seq)];
        let block = NoteBlock {
            song: Some(song),
            index: &self.song_index,
            playing: self.playing,
            frames,
            clock: NoteClock { first_sample: s.playhead, beat: s.beat, wrapped: self.mod_tick.wrapped, bpm, sample_rate },
            transpose: 0,
            chord_audition: Some(&self.chord_audition),
            // 生で弾くノートはまだ無い: 描く手が足し、変調には次のブロックから効く。
            events: BlockEvents {
                flush_notes: s.flush_notes,
                clear_ledger: s.clear_ledger,
                previews: &s.previews,
                number: seq,
                ends_at: self.loop_region.wraps_at(),
                ..BlockEvents::default()
            },
        };
        // ノートを読まない曲は、前のブロックを描いている手を待たずにここへ来る。手が持っている行への参照を作らない。
        let scratch = if self.mod_tick.plan.reads_notes() { &mut self.scratch[..] } else { &mut [] };
        run_modulation(
            &mut self.mod_tick,
            song,
            &self.cached_schedule,
            &self.follower_maps.env_of_slot,
            scratch,
            self.launcher.rows(),
            &self.recording_lanes,
            block,
        );
    }

    /// 生で弾くトラック (入力モニター中 / 録音待機 / 鍵盤で弾いた) の `Process` を札で留める。
    fn hold_live_tracks(&mut self, song: &Song, i: usize, listening: bool) {
        let now = self.pipe.planned_frames;
        self.pipe.hot.retain(|h| h.1 > now);
        let s = &mut self.pipe.slots[i];
        for (t, track) in song.tracks.iter().enumerate() {
            let t = t as u32;
            let monitor = listening && track.monitors_audio_input() && self.input_stage.slot(t).is_some();
            if !(monitor || track.armed || self.pipe.hot.iter().any(|h| h.0 == track.id)) || s.live.held.len() == s.live.held.capacity() {
                continue;
            }
            if let Some(job) = self.cached_schedule.graph.process_job(t) {
                s.live.held.push(HeldJob { track_id: track.id, job, monitor });
                if monitor {
                    s.live.monitored.push(t);
                }
            }
        }
    }

    /// 位置 `sample` (拍 `beat`) が曲末か、その後ろか。拍と sample の選び方は [`Self::advance_transport_tail`]。
    fn at_song_end(&self, sample: u64, beat: f64) -> bool {
        if self.tempo_map.varies() {
            self.song_bounds.reached_at_beat(beat, self.loop_region, false).1
        } else {
            ended_at(self.song_bounds.samples, sample)
        }
    }

    /// 再生位置を進める (曲末の停止 / ループの折返しを含む)。
    fn advance_transport_tail(&mut self, song: Option<&Song>, seq: u64, playhead: u64, n: usize, bpm: f32, sample_rate: u32) {
        let mut new_ph = playhead;
        if self.playing {
            new_ph = playhead + n as u64;
            let head_beat = self.playhead_beats;
            let end = self.mod_tick.mark_at(new_ph, sample_rate).map(|m| m.beat);
            let (loop_bounds, loop_end, song_end) = self.reached_ends(song, new_ph, end, sample_rate);
            // r.md #89: 拍は **刻みが進める**。末尾の拍を入れておくのは、次のブロックの前に plan が差し替わったとき
            // `locate` がこれを起点に張り直すため。song が無いときだけブロック定数で進める。
            if song.is_none() {
                self.playhead_beats += n as f64 * f64::from(bpm) / (60.0 * f64::from(sample_rate.max(1)));
            } else if let Some(end) = end {
                self.playhead_beats = end;
            }
            self.pipe.slot_mut(seq).tail_beat = self.playhead_beats;
            // r.md #87: ランチャーが鳴っている / この先鳴り出す間は曲末で止めない。
            let keep = || {
                self.shared.recording_requested.load(Ordering::Acquire)
                    || song.is_some_and(|s| self.launcher.any_cell_playing_or_due(s, &self.song_index))
            };
            if reached_transport_end(keep, loop_end, song_end) {
                self.pipe.flush_next = if loop_bounds.is_some() { FlushNotes::Wrapped } else { FlushNotes::All };
                if let Some((start, _)) = loop_bounds {
                    let tail = end.filter(|_| self.tempo_map.varies());
                    let tail = tail.unwrap_or_else(|| self.tempo_map.samples_to_beat(new_ph, sample_rate));
                    let tail = (tail, std::mem::replace(&mut new_ph, start));
                    self.pipe.slot_mut(seq).cut = true;
                    self.wrap_to(song, start, tail, bpm, sample_rate);
                } else {
                    self.playing = false;
                    self.pipe.ended = true;
                    let past_end = self.pipe.run.is_some_and(|r| r.past_end);
                    if past_end && self.pipe.run.is_some_and(|r| r.start == playhead) {
                        // 走り出した最初のブロックで止まる。画面には走ったことが出ないので、位置も動かさない (動かすと、再生を
                        // 押すたびに画面の位置から 1 ブロックずつ離れる)。
                        (new_ph, self.playhead_beats) = (playhead, head_beat);
                    }
                    let s = self.pipe.slot_mut(seq);
                    (s.ends, s.past_end) = (true, past_end);
                }
            }
            self.shared.playhead.store(new_ph, Ordering::Release);
        }
        self.last_known_playhead = new_ph;
        let end_beat = self.playhead_beats;
        let s = &mut self.pipe.slots[slot_index(seq)];
        (s.end_playhead, s.end_beat) = (new_ph, end_beat);
        self.launcher.snapshot_shown(&mut s.launcher);
    }

    /// 先頭のブロックの器を手放す。
    fn finish_head(&mut self) {
        // 最後の参照にはならない (今の索引か、まだ返していない旧い便が持っている)。
        self.pipe.slot_mut(self.pipe.play).index = None;
        self.pipe.offset = 0;
        self.pipe.play += 1;
    }

    /// 捨てたブロックを読み飛ばす。まだ終わっていなければ `false` (器を使い回せない)。
    fn skip_cancelled(&mut self) -> bool {
        let lane = self.lane();
        while self.pipe.play < self.pipe.next
            && self.pipe.offset == 0
            && self.pipe.slot(self.pipe.play).is_cancelled()
        {
            #[cfg(test)]
            if self.pipe.told_late() {
                return false;
            }
            if !self.pipe.is_done(lane, self.pipe.play) {
                return false;
            }
            self.finish_head();
        }
        true
    }

    /// 描き溜めが半分できるまで無音で待つ (Play / seek の後だけ)。`true` = まだ待つ。
    fn still_priming(&mut self, ahead: u64, n: usize) -> bool {
        if self.pipe.priming == 0 {
            return false;
        }
        let lane = self.lane();
        let done = (self.pipe.play..self.pipe.next).take_while(|&q| self.pipe.is_done(lane, q));
        let ready = done.filter(|&q| self.pipe.slot(q).left == 0).count() as u64;
        // 生で弾くトラックがあると先のブロックは完成しない: 待っても増えない。
        let held = (self.pipe.play..self.pipe.next).any(|q| !self.pipe.slot(q).live.held.is_empty());
        self.pipe.priming = self.pipe.priming.saturating_sub(n as u64);
        if ahead <= self.ahead_interactive(n) || held || ready >= ahead / 2 {
            self.pipe.priming = 0;
        }
        self.pipe.priming > 0
    }

    /// `n` フレームを `out_l` / `out_r` へ足し、描き溜めを先読み量まで補充する。
    pub(super) fn play(
        &mut self,
        mut ctx: DeviceCtx<'_>,
        telemetry: &ProjectTelemetry,
        sample_rate: u32,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> Played {
        let (lane, n) = (self.lane(), out_l.len());
        self.last_sample_rate = sample_rate;
        // 前の回の頭で測ってあるので、前の回の長さだけ進む。
        if let Some((secs, _)) = &mut self.heard_at {
            *secs += self.pipe.period.0 as f64 / f64::from(sample_rate.max(1));
        }
        self.follow_period(n);
        let ahead = self.ahead(ctx.render_ahead, n);
        let mut result = Played::Ok;
        let mut done = 0;
        // Play / seek の直後は先に計画だけ進めて、できあがるのを待つ。
        if self.pipe.priming > 0 {
            // 飛んだ先がまだ聞こえていない。
            self.heard_at = None;
            self.skip_cancelled();
            while self.pipe.turns() < ahead && self.plan_block(&mut ctx, sample_rate, n, 0) {}
            // fade-out と、止まっている間の残り (余韻 / モニター) は出し切る。捨てたブロックは出さないので、見ない。
            let head = self.pipe.first_live(self.pipe.play).map(|q| self.pipe.slot(q));
            let keep_playing = head.is_some_and(|s| s.last || !s.playing);
            if !keep_playing && self.still_priming(ahead, n) {
                done = n;
            }
        }
        if done == 0 {
            done = std::mem::take(&mut self.pipe.resume_at).min(n);
        }
        while done < n {
            if !self.skip_cancelled() {
                // 捨てたブロックの、走りかけの手だけが残っている。
                if self.await_block(&ctx, self.pipe.play) {
                    continue;
                }
                break;
            }
            if self.pipe.play == self.pipe.next && !self.plan_block(&mut ctx, sample_rate, n, done) {
                break;
            }
            let seq = self.pipe.play;
            if self.pipe.offset == 0 {
                self.feed_live(&ctx, seq, done);
            }
            if !self.await_block(&ctx, seq) {
                if self.pipe.slot(seq).playing {
                    result = Played::Missed;
                }
                break;
            }
            if self.pipe.offset == 0 {
                self.present_block(&mut ctx, telemetry, seq, sample_rate, done);
            }
            let offset = self.pipe.offset;
            let s = self.pipe.slot(seq);
            let k = (s.frames - offset).min(n - done);
            add_into(&mut out_l[done..done + k], &s.l[offset..offset + k]);
            add_into(&mut out_r[done..done + k], &s.r[offset..offset + k]);
            self.hear_takes(ctx.io, seq, (offset, k), done, sample_rate);
            done += k;
            self.pipe.offset += k;
            if self.pipe.offset == self.pipe.slot(seq).frames {
                let last = self.pipe.slot(seq).last;
                self.finish_head();
                if last && !self.pipe.first_live(self.pipe.play).is_some_and(|q| self.pipe.slot(q).last) {
                    // 落とし切った。回の残りがあっても、戻した位置の音は次の回から。
                    done = n;
                }
            }
        }
        if done < n {
            self.pipe.resume_at = done;
        }
        self.skip_cancelled();
        self.launcher.report_takes(self.pipe.play);
        while self.pipe.turns() < ahead && self.plan_block(&mut ctx, sample_rate, n, 0) {}
        let coming = self.pipe.play + u64::from(self.pipe.offset > 0);
        self.step_audition(&mut ctx, coming, n);
        // 鍵盤で弾くトラックは、出す 1 回前に走らせ始める。
        if let Some(head) = self.pipe.first_live(coming) {
            for seq in head..=self.pipe.turn_last(head) {
                self.pipe.release_held(lane, seq, false);
            }
        }
        result
    }

    /// 流したブロックの結果を待つ曲で、描き溜めが足りなければ、`ctx.deadline` まで手伝いながら続きを計画する (全部の
    /// project が出し終えた後に呼ぶ)。計画できるのは進行役だけなので、しないと 1 回に 1 回分しか進まない。
    pub(super) fn top_up(&mut self, mut ctx: DeviceCtx<'_>, sample_rate: u32, n: usize) {
        let lane = self.lane();
        let ahead = self.ahead(ctx.render_ahead, n);
        if !self.reads_rendered() {
            return;
        }
        while self.pipe.turns() < ahead {
            if self.plan_block(&mut ctx, sample_rate, n, 0) {
                continue;
            }
            // 留めた手のあるブロックは、出す回まで終わらない。
            let waiting = (self.pipe.play..self.pipe.next).find(|&q| !self.pipe.is_done(lane, q));
            let Some(seq) = waiting.filter(|&q| self.pipe.slot(q).live.held.is_empty()) else { return };
            if !self.await_block(&ctx, seq) {
                return;
            }
        }
    }

    /// デバイスの 1 回の長さが変わった (同じ長さが続いた後で): モニター中なら、前の長さで描き溜めたブロックを捨てる —
    /// 出す回の入力の長さと食い違う。
    fn follow_period(&mut self, n: usize) {
        let (last, repeats) = self.pipe.period;
        if n == last {
            self.pipe.period.1 = repeats.saturating_add(1);
            return;
        }
        self.pipe.period = (n, 0);
        let monitored = (self.pipe.play..self.pipe.next).any(|q| !self.pipe.slot(q).live.monitored.is_empty());
        if monitored && repeats >= BLOCK_SLOTS as u32 {
            self.rewind(false);
        }
    }

    /// `seq` のブロックが終わるのを、手伝いながら待つ。`false` = 締め切りまでに終わらない。
    fn await_block(&self, ctx: &DeviceCtx<'_>, seq: u64) -> bool {
        let lane = self.lane();
        let Some(pool) = self.pipe.pool() else { return true };
        #[cfg(test)]
        if self.pipe.told_late() {
            return false;
        }
        // 先読みしないときは最後まで待つ (進みが止まれば pool が見捨てる)。
        let until = ctx.render_ahead.then_some(ctx.deadline);
        pool.help(lane, slot_index(seq), self.pipe.slot(seq).due, ctx.spin, until) == Waited::Done
    }

    /// 出す回になったので、この回のデバイス入力を写し、留めていた手を流す。
    fn feed_live(&mut self, ctx: &DeviceCtx<'_>, seq: u64, at: usize) {
        let (lane, i) = (self.lane(), slot_index(seq));
        // 前の回に間に合わず出し直すブロックは、もう流してある (受け皿を読んでいるかもしれないので写さない)。
        if self.pipe.slots[i].live.monitored.is_empty() || self.pipe.slots[i].live.held.iter().any(|h| h.monitor) {
            self.fill_input(ctx, i, at);
            self.pipe.release_held(lane, seq, true);
        }
    }
}

/// [`ProjectRt::play`] に渡す締め切りの作り方: 周期の 7 割まで待つ (残りは他の project と後始末)。
#[must_use]
pub fn deadline(started: Instant, frames: usize, sample_rate: u32) -> (Instant, Duration) {
    (started + buffer_period(frames as u32, sample_rate) * 7 / 10, spin_budget(frames as u32, sample_rate))
}

#[cfg(test)]
mod tests;
