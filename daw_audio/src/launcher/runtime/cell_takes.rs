//! セルへの録音の台帳 (`docs/plan_session_cell_recording.md` §4)。
//!
//! いつ始まりいつ終わるかは行の予約 ([`QueueTarget::Record`] / [`QueueTarget::FinishRecord`]) として、ほかのランチャーの操作と
//! 同じ道で解く。録音 1 つの段階・始まり・聞こえた所までは、行とは別にここが持つ: 行はトラックを消す・無効にすると丸ごと消えるので、
//! 閉じるかどうかは毎ブロック台帳の側から行を見て決める ([`LauncherRuntime::settle_takes`])。
//!
//! 先読みのブロックは、聞こえる前に捨てることがある。ブロックの中で起きた切り替えは [`BlockTakes`] に控え、捨てたら新しい方から
//! 戻す ([`LauncherRuntime::undo_takes`])。操作そのもの (予約を置く・取り消す) は戻さない — 捨てたブロックで読んだ操作も、押したことに
//! 変わりはない。
//!
//! 録る範囲は、実際に出した音 ([`LauncherRuntime::hear_takes`]) で数える。曲が止まってデバイスだけが進んだ時間は入らない。

use std::sync::Arc;

use common::cell_take::{CellTakeEnd, MAX_CELL_TAKE_SECS, MAX_CELL_TAKES};
use common::note_value::beats_per_bar;

use super::*;
use crate::audio_rec::cell::{CellTakeCtl, HeardMark};
use crate::device::clock::DeviceClock;

/// 印を打つ小節の頭ちょうどとみなす拍の誤差 (足し引きの丸めより大きく、1 サンプルよりずっと短い)。
const BAR_EPS: f64 = 1e-6;
/// 前の印からの直線と、これだけずれたら印を打つ (秒)。
const STRAY_SECS: f64 = 0.25e-3;
/// 1 ブロックに控える切り替えの数。行の切り替えは 1 ブロックに 1 回、1 回に関わる録音は 2 つまで。
const MAX_UNDO: usize = MAX_CELL_TAKES * 2;

/// 動いている録音。
#[derive(Debug)]
pub(super) struct CellTakes {
    entries: [Option<Entry>; MAX_CELL_TAKES],
    block: Block,
    undo: Vec<Undo>,
    /// 1 回の長さの上限 (秒)。
    max_secs: f64,
}

/// いま計画しているブロック。
#[derive(Debug, Clone, Copy)]
struct Block {
    span: BufferSpan,
    /// 曲が進む (再生中で、count-in でない)。
    rolling: bool,
    /// このブロックまで出し終えたことになる通し番号。
    done_at: u64,
    sample_rate: u32,
    /// 曲の 1 小節の拍数。
    bar: f64,
}

impl Block {
    /// 小節の区切りちょうどとみなす拍の誤差 = 1 サンプル。再生の始まり・seek・ループの戻り先はサンプルに丸めて届くので、拍に戻すと
    /// 小節の頭より半サンプルまで後ろに居る。過ぎたとみなすと、始まりも終わりも 1 小節逃げ、短いループの中では来ない。
    /// ほかのセルの [`super::quantize::GRID_EPSILON_BEATS`] まで広げないのは、始まりが遅れた分だけ、録った音の頭が欠けるから。
    fn slack(&self) -> f64 {
        self.span.beats_per_frame.max(BAR_EPS)
    }
}

#[derive(Debug)]
struct Entry {
    ctl: Arc<CellTakeCtl>,
    key: RowKey,
    stage: Stage,
    heard: Heard,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    /// 届いただけ (予約の操作を待っている)。
    Arrived,
    /// 行に予約がある。
    Reserved,
    Recording(Range),
    /// 終わる拍が決まった。`done_at` 番目の前のブロックまで出したら知らせる。
    Ended { range: Range, end: CellTakeEnd, done_at: u64 },
}

/// 録っている範囲。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Range {
    /// 始まりの拍と、始めたときの 1 小節の拍数。
    start: f64,
    bar: f64,
    /// いま計画しているブロックの中の範囲 (frames)。
    from: u32,
    to: u32,
}

impl Range {
    /// 拍 `beat` までの長さ。小節の倍数との差が `slack` ([`Block::slack`]) までなら、ちょうどにする。
    fn length_at(&self, beat: f64, slack: f64) -> f64 {
        let len = (beat - self.start).max(0.0);
        let whole = (len / self.bar).round() * self.bar;
        if (len - whole).abs() <= slack { whole } else { len }
    }

    /// `now` 以降で最初の、始まりから数えて小節の倍数になる長さ (1 小節から)。
    fn finish_length(&self, now: f64, slack: f64) -> f64 {
        ((now - self.start - slack) / self.bar).ceil().max(1.0) * self.bar
    }
}

/// 聞こえた所まで。計画を巻き戻しても戻らない。
#[derive(Debug, Clone, Copy, Default)]
struct Heard {
    started: bool,
    /// 始まりからの拍と、出したフレーム数。
    beat: f64,
    frames: u64,
    /// 続きが出るはずのデバイスのフレーム。
    next_out: u64,
    clock: DeviceClock,
    /// 出したフレームが聞こえるまでの遅れと、それと同時に鳴った音が入力に届くまで (始まりの値で固定。途中で変えると、録れた長さが
    /// 変わる)。
    late: u64,
    input_late: u64,
    /// 最後に打った印の拍・聞こえるフレームと、そこの速さ。
    mark: Option<(f64, u64)>,
    beats_per_frame: f64,
    /// 次に印を打つ拍の頭。
    next_mark: f64,
}

/// 計画したブロックの中の、録音 1 つの範囲。
#[derive(Debug, Clone, Copy)]
struct Span {
    take_id: u64,
    from: u32,
    to: u32,
    /// `from` の、録音の始まりからの拍。
    beat: f64,
    beats_per_frame: f64,
}

/// ブロックの中で起きた切り替えの前の値。
#[derive(Debug, Clone)]
struct Undo {
    take_id: u64,
    stage: Stage,
    row: RowRuntime,
}

/// 計画したブロック 1 つぶんの写し。
#[derive(Debug)]
pub struct BlockTakes {
    spans: Vec<Span>,
    undo: Vec<Undo>,
}

impl Default for BlockTakes {
    fn default() -> Self {
        Self { spans: Vec::with_capacity(MAX_CELL_TAKES), undo: Vec::with_capacity(MAX_UNDO) }
    }
}

impl BlockTakes {
    pub fn clear(&mut self) {
        self.spans.clear();
        self.undo.clear();
    }
}

/// ブロックの中の、いま出した部分。
#[derive(Debug, Clone, Copy)]
pub struct HeardPiece {
    /// ブロックの中の範囲。
    pub offset: usize,
    pub frames: usize,
    /// `offset` のフレームがデバイスへ渡る番号。
    pub out_frame: u64,
    /// 渡ってから聞こえるまで (出力のレイテンシと、曲の遅延補償)。
    pub late: u64,
    /// 入力のレイテンシ。
    pub input_late: u64,
    pub clock: DeviceClock,
    pub sample_rate: u32,
}

impl CellTakes {
    pub(super) fn new() -> Self {
        Self {
            entries: std::array::from_fn(|_| None),
            block: Block {
                span: BufferSpan { start_beat: 0.0, beats_per_frame: 0.0, frames: 0 },
                rolling: false,
                done_at: 0,
                sample_rate: 0,
                bar: 4.0,
            },
            undo: Vec::with_capacity(MAX_UNDO),
            max_secs: f64::from(MAX_CELL_TAKE_SECS),
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.iter().all(Option::is_none)
    }

    fn position(&self, take_id: u64) -> Option<usize> {
        self.entries.iter().position(|e| e.as_ref().is_some_and(|e| e.ctl.take_id == take_id))
    }

    /// 行 `key` のセル `clip_id` の、まだ終わっていない録音。
    fn open_on(&self, key: RowKey, clip_id: u32) -> Option<usize> {
        self.entries.iter().position(|e| {
            e.as_ref().is_some_and(|e| {
                e.key == key && e.ctl.clip_id == clip_id && !matches!(e.stage, Stage::Ended { .. })
            })
        })
    }

    /// 録音 `at` を台帳から外して知らせる。`end` は、始まりが聞こえていたときの終わり方。
    ///
    /// 最後の印は、読む側が追いついていれば必ず入る。`Arc` の最後の参照は [`crate::audio_rec::RecHub`] が持つので、ここでは解放に
    /// ならない。
    fn finish(&mut self, at: usize, end: CellTakeEnd) {
        let Some(mut e) = self.entries[at].take() else { return };
        if e.heard.started {
            e.heard.mark_here(&e.ctl);
            e.ctl.finish(end);
        } else {
            e.ctl.finish(CellTakeEnd::Withdrawn);
        }
    }

    /// 曲の位置が跳んだ。始まりから数える拍は変えない。
    pub(super) fn shift(&mut self, delta_beats: f64) {
        for e in self.entries.iter_mut().flatten() {
            if let Stage::Recording(range) = &mut e.stage {
                range.start += delta_beats;
            }
        }
    }

    /// 行 `key` が録っているセル `clip_id` の、始まりの拍。
    pub(super) fn start_beat(&self, key: RowKey, clip_id: u32) -> Option<f64> {
        match self.entries[self.open_on(key, clip_id)?].as_ref()?.stage {
            Stage::Recording(range) => Some(range.start),
            _ => None,
        }
    }
}

impl Heard {
    /// 始まりから拍 `beat` までの秒数 (今の速さが続くとして)。
    #[allow(clippy::cast_precision_loss)]
    fn secs_at(&self, beat: f64, beats_per_frame: f64, sample_rate: u32) -> f64 {
        (self.frames as f64 + (beat - self.beat) / beats_per_frame) / f64::from(sample_rate.max(1))
    }

    /// いまの所に印を打つ。
    fn mark_here(&mut self, ctl: &CellTakeCtl) {
        let heard_frame = self.next_out + self.late;
        if self.mark != Some((self.beat, heard_frame))
            && ctl.push_mark(HeardMark { beat: self.beat, frame: self.frames, heard_frame, clock: self.clock })
        {
            self.mark = Some((self.beat, heard_frame));
        }
    }

    /// `span` のうち、いま出した `lo..hi` を進める。
    #[allow(clippy::cast_precision_loss)]
    fn advance(&mut self, ctl: &CellTakeCtl, span: &Span, (lo, hi): (u32, u32), out: u64, piece: &HeardPiece) {
        let beat = span.beat + f64::from(lo - span.from) * span.beats_per_frame;
        let jumped = self.started && (out != self.next_out || piece.clock.epoch != self.clock.epoch);
        if jumped {
            // 曲が止まっていた。途切れの前と後ろに打たないと、止まっていた時間が小節全体に薄く配られる。
            self.mark_here(ctl);
        }
        if !self.started {
            (self.started, self.late, self.input_late, self.next_mark) = (true, piece.late, piece.input_late, 0.0);
        }
        (self.beat, self.next_out, self.clock) = (beat, out, piece.clock);
        let strays = self.mark.is_none_or(|(marked_beat, marked_at)| {
            let straight = marked_at as f64 + (beat - marked_beat) / self.beats_per_frame;
            ((out + self.late) as f64 - straight).abs() > STRAY_SECS * f64::from(piece.sample_rate)
        });
        if jumped || beat + BAR_EPS >= self.next_mark || strays {
            self.mark_here(ctl);
            while self.next_mark <= beat + BAR_EPS {
                self.next_mark += 1.0;
            }
        }
        self.beats_per_frame = span.beats_per_frame;
        self.frames += u64::from(hi - lo);
        self.next_out += u64::from(hi - lo);
        self.beat += f64::from(hi - lo) * span.beats_per_frame;
    }
}

impl RowRuntime {
    /// セルへ録っている (始まり待ちを含む)。フォローアクションでも、曲の値への撃ち直しでも動かさない。
    pub(super) fn takes_cell(&self) -> bool {
        matches!(self.phase, RowPhase::Recording { .. }) || self.records_next()
    }

    /// 予約が録音のもの。
    pub(super) fn records_next(&self) -> bool {
        self.queued.is_some_and(|q| matches!(q.target, QueueTarget::Record(_) | QueueTarget::FinishRecord(_)))
    }
}

fn reservation(target: QueueTarget) -> Queued {
    // 拍は [`LauncherRuntime::settle_takes`] が毎ブロック決める (曲の位置が跳んでも、跳んだ先から見た次の区切りになる)。
    Queued { target, at_beat: f64::INFINITY, legato: false, from_repeat: false, start_phase: 0.0 }
}

impl LauncherRuntime {
    /// 録音が届いた (予約の操作より先に来る)。空きが無ければ断る。
    pub fn install_take(&mut self, ctl: Arc<CellTakeCtl>) {
        let Some(slot) = self.takes.entries.iter_mut().find(|e| e.is_none()) else {
            ctl.finish(CellTakeEnd::Refused);
            return;
        };
        let key = RowKey::track(ctl.track_id);
        *slot = Some(Entry { ctl, key, stage: Stage::Arrived, heard: Heard::default() });
    }

    #[cfg(test)]
    pub fn set_take_limit(&mut self, secs: f64) {
        self.takes.max_secs = secs;
    }

    /// 動いている録音が 1 つも無いか。
    #[must_use]
    pub fn takes_idle(&self) -> bool {
        self.takes.is_empty()
    }

    /// [`Self::update`] の前に、これから計画するブロックを伝える。`rolling` = 曲が進む、`seq` = ブロックの通し番号。
    pub fn begin_takes(&mut self, span: BufferSpan, rolling: bool, seq: u64, sample_rate: u32) {
        self.takes.block = Block { span, rolling, done_at: seq + 1, sample_rate, ..self.takes.block };
        self.takes.undo.clear();
        for e in self.takes.entries.iter_mut().flatten() {
            if let Stage::Recording(range) = &mut e.stage {
                (range.from, range.to) = (0, span.frames);
            }
        }
    }

    /// [`Self::update`] の後に、このブロックの録音の範囲と、起きた切り替えを写す。
    pub fn snapshot_takes(&mut self, block: &mut BlockTakes) {
        block.clear();
        std::mem::swap(&mut block.undo, &mut self.takes.undo);
        let Block { span, done_at, .. } = self.takes.block;
        for e in self.takes.entries.iter().flatten() {
            let range = match e.stage {
                Stage::Recording(range) => range,
                Stage::Ended { range, done_at: at, .. } if at == done_at => range,
                _ => continue,
            };
            let beat = span.start_beat + f64::from(range.from) * span.beats_per_frame - range.start;
            let beats_per_frame = span.beats_per_frame;
            block.spans.push(Span { take_id: e.ctl.take_id, from: range.from, to: range.to, beat, beats_per_frame });
        }
    }

    /// 計画したブロックを捨てた: その中で起きた切り替えを戻す。後から来た操作 (今の予約) は残す。
    pub fn undo_takes(&mut self, block: &mut BlockTakes) {
        while let Some(Undo { take_id, stage, row: before }) = block.undo.pop() {
            // もう閉じた録音の行は戻さない (戻すと、録る物の無い「録音中」になる)。
            let Some(e) = self.takes.position(take_id).and_then(|at| self.takes.entries[at].as_mut()) else { continue };
            e.stage = stage;
            let clip_id = e.ctl.clip_id;
            if let Some(row) = self.rows.iter_mut().find(|r| r.key == before.key) {
                // 始まる前へ戻ったなら、終わりの予約はまだ置けない。始まりの予約からやり直す。
                let unstarted = stage == Stage::Reserved;
                let later = row.queued.filter(|q| !(unstarted && q.target == QueueTarget::FinishRecord(clip_id)));
                *row = RowRuntime {
                    queued: later.or(before.queued),
                    held_clip_id: row.held_clip_id,
                    repeating: row.repeating,
                    recorded: row.recorded,
                    seeded: row.seeded,
                    ..before
                };
            }
        }
    }

    /// ブロックの `piece` の部分を出した。
    pub fn hear_takes(&mut self, block: &BlockTakes, piece: HeardPiece) {
        #[allow(clippy::cast_possible_truncation)]
        let (from, to) = (piece.offset as u32, (piece.offset + piece.frames) as u32);
        for span in &block.spans {
            let (lo, hi) = (span.from.max(from), span.to.min(to));
            let Some(at) = self.takes.position(span.take_id).filter(|_| lo < hi) else { continue };
            if let Some(Entry { ctl, heard, .. }) = &mut self.takes.entries[at] {
                let out = piece.out_frame + u64::from(lo - from);
                heard.advance(ctl, span, (lo, hi), out, &piece);
                if let Some(spans) = &ctl.audio {
                    let at = out + heard.late + heard.input_late;
                    spans.add(at, at + u64::from(hi - lo));
                }
            }
        }
    }

    /// コールバックの終わりに: `play` 番目のブロックの手前まで出し終えた。最後まで出た録音を知らせ、閉じるよう頼まれた物を閉じる。
    pub fn report_takes(&mut self, play: u64) {
        for at in 0..MAX_CELL_TAKES {
            let Some(e) = &self.takes.entries[at] else { continue };
            match e.stage {
                Stage::Ended { end, done_at, .. } if done_at <= play => self.takes.finish(at, end),
                _ if e.ctl.is_cut() => self.close_take(at),
                _ => {}
            }
        }
    }

    /// 動いている録音を、聞こえている所で全部閉じる (停止・書き出し・project を閉じる)。
    pub fn close_takes(&mut self) {
        if self.takes.is_empty() {
            return;
        }
        self.inbox.retain(|r| !matches!(r, LaunchRequest::Record { .. } | LaunchRequest::CancelRecord { .. }));
        for at in 0..MAX_CELL_TAKES {
            let recorded = self.recorded_cell(at);
            self.close_take(at);
            // 曲がこのセルを行に書いて届くまで無音にしておくと、止まっている間、撃つのを待っているように見える。
            if let Some((key, cell)) = recorded
                && let Some(row) = self.rows.iter_mut().find(|r| r.key == key)
            {
                row.phase = cell;
            }
        }
    }

    /// 録っている録音 `at` を今の所で閉じたときに出来る、次の小節の区切りまで伸ばしたセル。
    fn recorded_cell(&self, at: usize) -> Option<(RowKey, RowPhase)> {
        let e = self.takes.entries[at].as_ref().filter(|e| e.heard.started)?;
        let Stage::Recording(range) = e.stage else { return None };
        let loop_len = range.finish_length(range.start + e.heard.beat, self.takes.block.slack());
        let cell = RowPhase::Cell { clip_id: e.ctl.clip_id, launch_beat: range.start, loop_len, cell_start_beat: 0.0, looping: true };
        Some((e.key, cell))
    }

    /// 録音 `at` を聞こえている所で閉じる。録っていた行は無音にする (続きから再生しても録音に戻らない)。
    fn close_take(&mut self, at: usize) {
        let Some(e) = &self.takes.entries[at] else { return };
        let (key, clip_id) = (e.key, e.ctl.clip_id);
        let end = match e.stage {
            Stage::Ended { end, .. } => end,
            Stage::Recording(range) => CellTakeEnd::Closed { length_beats: range.length_at(range.start + e.heard.beat, self.takes.block.slack()) },
            Stage::Arrived | Stage::Reserved => CellTakeEnd::Withdrawn,
        };
        if !matches!(e.stage, Stage::Ended { .. })
            && let Some(row) = self.rows.iter_mut().find(|r| r.key == key)
        {
            row.queued = row.queued.filter(|q| !matches!(q.target, QueueTarget::Record(id) | QueueTarget::FinishRecord(id) if id == clip_id));
            if row.phase == (RowPhase::Recording { clip_id }) {
                row.phase = RowPhase::Silent;
            }
        }
        self.takes.finish(at, end);
    }

    /// [`LaunchRequest::Record`]: 始まっていなければ始まりの予約、録っていれば終わりの予約を置く。
    pub(super) fn record_cell(&mut self, index: &SongIndex, take_id: u64) {
        let Some(at) = self.takes.position(take_id) else { return };
        let Some(e) = &mut self.takes.entries[at] else { return };
        let clip_id = e.ctl.clip_id;
        let target = match e.stage {
            Stage::Arrived | Stage::Reserved => QueueTarget::Record(clip_id),
            Stage::Recording(_) => QueueTarget::FinishRecord(clip_id),
            Stage::Ended { .. } => return,
        };
        let key = e.key;
        if e.stage == Stage::Arrived {
            e.stage = Stage::Reserved;
        }
        // 行が無ければ、[`Self::settle_takes`] が閉じる。
        let Some(row) = self.row_idx(index, key).map(|i| &mut self.rows[i]) else { return };
        row.queued = Some(reservation(target));
        // もうセルを握っていない。残すと、押したままのセルを離したときに Gate の停止がこの予約を置き換える。
        (row.held_clip_id, row.repeating) = (0, false);
    }

    /// [`LaunchRequest::CancelRecord`]: 始まっていなければやめる。もう始まっていれば、次の区切りで終える。
    pub(super) fn cancel_record(&mut self, index: &SongIndex, take_id: u64) {
        let Some(at) = self.takes.position(take_id) else { return };
        match self.takes.entries[at].as_ref().map(|e| e.stage) {
            Some(Stage::Arrived | Stage::Reserved) => self.close_take(at),
            _ => self.record_cell(index, take_id),
        }
    }

    /// 操作を予約に落とした後: 行が録音から離れていたら閉じ、録音の予約の拍を決める。
    ///
    /// 拍は毎ブロック決め直す: 始まりは今から見た次の小節の頭、終わりは始まりから数えた次の小節の区切り。どちらも曲の位置が跳んでも
    /// 正しいままで、区切りを通り過ぎることも無い (区切りを含むブロックで必ず発火する)。
    pub(super) fn settle_takes(&mut self, song: SongRef<'_>) {
        if self.takes.is_empty() {
            return;
        }
        let bar = beats_per_bar(song.time_sig).max(BAR_EPS);
        self.takes.block.bar = bar;
        let slack = self.takes.block.slack();
        let Block { span, rolling, sample_rate, .. } = self.takes.block;
        for at in 0..MAX_CELL_TAKES {
            let Some(e) = &self.takes.entries[at] else { continue };
            let (clip_id, heard) = (e.ctl.clip_id, e.heard);
            let row = self.row_idx(song.index, e.key);
            let on_row = row.map(|i| (self.rows[i].phase, self.rows[i].queued.map(|q| q.target)));
            let due = match (e.stage, on_row) {
                (Stage::Arrived | Stage::Ended { .. }, _) => continue,
                (Stage::Reserved, Some((_, Some(QueueTarget::Record(id))))) if rolling && id == clip_id => {
                    ((span.start_beat - slack) / bar).ceil() * bar
                }
                (Stage::Recording(range), Some((RowPhase::Recording { clip_id: id }, queued))) if id == clip_id => {
                    let length = range.finish_length(span.start_beat, slack);
                    // その次の区切りでは上限を越えるなら、ここで終える。
                    let past = heard.secs_at(length + range.bar, span.beats_per_frame, sample_rate) > self.takes.max_secs;
                    if queued.is_none()
                        && past
                        && let Some(i) = row
                    {
                        self.rows[i].queued = Some(reservation(QueueTarget::FinishRecord(clip_id)));
                    }
                    range.start + length
                }
                _ => {
                    self.close_take(at);
                    continue;
                }
            };
            if let Some(q) = row.and_then(|i| self.rows[i].queued.as_mut())
                && matches!(q.target, QueueTarget::Record(id) | QueueTarget::FinishRecord(id) if id == clip_id)
            {
                q.at_beat = due;
            }
        }
    }

    /// 行 `idx` が拍 `at` で `target` へ移る: 録音の始まりと終わりを台帳に書く。戻り値 = 録音の予約なら、移る先の供給元。
    pub(super) fn cross_take_edge(&mut self, idx: usize, target: QueueTarget, at: f64, legato: bool, start_phase: f64) -> Option<RowPhase> {
        let before = &self.rows[idx];
        let leaving = match before.phase {
            RowPhase::Recording { clip_id } => Some(clip_id),
            _ => None,
        };
        if leaving.is_none() && !matches!(target, QueueTarget::Record(_) | QueueTarget::FinishRecord(_)) {
            return None;
        }
        let Block { span, done_at, bar, .. } = self.takes.block;
        let frame = span.frame_of(at);
        let key = before.key;
        let queued = Some(Queued { target, at_beat: at, legato, from_repeat: false, start_phase });
        let before = RowRuntime { queued, ..before.clone() };
        // 1 ブロックに起きる切り替えは控えに収まるが、もし溢れても (RT で) 伸ばさない。
        let note = |takes: &mut CellTakes, at: usize| {
            if let Some(e) = &takes.entries[at]
                && takes.undo.len() < takes.undo.capacity()
            {
                takes.undo.push(Undo { take_id: e.ctl.take_id, stage: e.stage, row: before.clone() });
            }
        };
        let mut looped = None;
        if let Some(open) = leaving.and_then(|id| self.takes.open_on(key, id))
            && let Some(Stage::Recording(range)) = self.takes.entries[open].as_ref().map(|e| e.stage)
        {
            note(&mut self.takes, open);
            let length_beats = range.length_at(at.max(span.start_beat), self.takes.block.slack());
            let end = if leaving.map(QueueTarget::FinishRecord) == Some(target) {
                looped = Some(length_beats);
                CellTakeEnd::Looped { length_beats }
            } else {
                CellTakeEnd::Closed { length_beats }
            };
            if let Some(e) = &mut self.takes.entries[open] {
                e.stage = Stage::Ended { range: Range { to: frame.max(range.from), ..range }, end, done_at };
            }
        }
        match target {
            QueueTarget::Record(clip_id) => {
                let Some(open) = self.takes.open_on(key, clip_id) else { return Some(RowPhase::Silent) };
                note(&mut self.takes, open);
                if let Some(e) = &mut self.takes.entries[open] {
                    e.stage = Stage::Recording(Range { start: at, bar, from: frame, to: span.frames });
                }
                Some(RowPhase::Recording { clip_id })
            }
            QueueTarget::FinishRecord(clip_id) => Some(looped.map_or(RowPhase::Silent, |loop_len| RowPhase::Cell {
                clip_id,
                launch_beat: at,
                loop_len,
                cell_start_beat: 0.0,
                looping: true,
            })),
            _ => None,
        }
    }

    /// count-in のブロック (`update` を呼ばない): 録音の開始を待つ物と、次の小節から録る予約の操作だけを預かり、ほかは
    /// [`Self::clear_requests`] と同じく捨てる。取り消しだけはすぐ効く。
    pub fn hold_through_count_in(&mut self) {
        for i in 0..self.inbox.len() {
            if let LaunchRequest::CancelRecord { take_id } = self.inbox[i]
                && let Some(at) = self.takes.position(take_id)
            {
                self.close_take(at);
            }
        }
        let Self { inbox, takes, .. } = self;
        inbox.retain(|r| match r {
            LaunchRequest::Recording { .. } => true,
            LaunchRequest::Record { take_id } => takes.position(*take_id).is_some(),
            _ => false,
        });
    }
}
