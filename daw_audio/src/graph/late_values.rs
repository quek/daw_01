//! 遅れのある所のつまみの値を、そこを流れる音と同じだけ遅らせる器。
//!
//! レーンと変調の値は曲の位置から決まるが、device や音量に届く音は、そこまでの遅れのぶん前の位置のもの。値も同じ長さの
//! 遅延線に通せば、ループの折り返し・seek・テンポの変化・セルの切り替え・描き溜めの破棄のどれも、音と同じだけ遅れて届く
//! (曲の位置を逆算しないので、特別扱いが要らない)。遅れの無い所には線を置かず、今の値をそのまま読む。
//!
//! - **手で動かすつまみは遅らせない**。つまみが決めている間 (レーンが無い・録音中) は、今のつまみの値を読む。線はその間も、
//!   カーブになるはずの値 (そのときのつまみの値) を運んでおくので、録り終えた後は、録ったとおりの動きが音と一緒に出てくる
//!   (値を自分で持つ plugin だけは、録った分の音が通り過ぎるまで、最後のつまみの値のまま)。
//! - **線の長さ** (= そのつまみが効く所の位置) と置く場所は `compile::knobs` が決める。
//! - 線を進めるのは、その program の区間を走らせる手 (`graph::step`)。読むのは [`ValuePlane`]。
//!
//! RT 規約: 進める・読む・引き継ぐのどれも、確保・ロック・I/O なし。

use std::collections::HashMap;

use common::automation::LaneReader;
use common::mod_graph::{ModNode, NoteParams};
use common::mod_plane::ModTickPlaneRef;
use common::model::{AutomationLane, AutomationTarget, ClipContent, ContentId, Device, LoopRegion, MASTER_TRACK_ID, ModRouting, ParamStoreAt, PluginInstance, Song};
use common::song_index::{LaneView, ParamStore, ParamSubject, SongIndex};

use super::delay_line::DelayLine;
use super::late_transport::{LateTransport, Moment};
use crate::automation::is_recording;
use crate::engine_shared::RecordingLanes;
use crate::launcher::render::{phase_at_frame, read_curve, read_lane};
use crate::launcher::{RowSourceTable, RowTimeSource, TrackRows};
use crate::mixer::MAX_FRAMES;
use crate::native_dsp::CONTROL;

/// 1 ブロックぶんの値を、決まった長さだけ遅らせる線。
struct Line<T> {
    past: DelayLine<T>,
    /// このブロックの frame ごとの、遅らせた値。
    out: Vec<T>,
    /// 値が入ったことがある。最初の値は線の全体を満たす (それより前の値は無い)。
    primed: bool,
}

impl<T: Copy> Line<T> {
    fn new(delay: u32, blank: T) -> Option<Self> {
        (delay > 0).then(|| Self { past: DelayLine::filled(delay as usize, blank), out: vec![blank; MAX_FRAMES], primed: false })
    }

    /// 1 ブロックぶん進める。値は `span` が決める所で引き直し、間は保つ。
    fn advance(&mut self, span: Span, mut value: impl FnMut(u32) -> T) {
        let (mut start, n) = (0, span.frames.min(self.out.len()));
        while start < n {
            let held = value(start as u32);
            if !self.primed {
                self.start_from(held);
            }
            let end = span.renews_after(start).min(n);
            for out in &mut self.out[start..end] {
                *out = self.past.push(held);
            }
            start = end;
        }
    }

    /// これまでずっと `value` だったことにする。
    fn start_from(&mut self, value: T) {
        self.past.fill(value);
        self.primed = true;
    }

    fn at(&self, frame: u32) -> Option<T> {
        self.out.get(frame as usize).copied()
    }

    fn delay(&self) -> u32 {
        self.past.len() as u32
    }

    /// 再 compile を跨いで引き継ぐ。線が伸びたぶんは、手元の一番古い値が続いていたことにする。
    fn adopt(&mut self, old: &mut Self) {
        if !old.primed {
            return;
        }
        if self.past.len() > old.past.len() {
            self.past.fill(old.past.oldest());
        }
        self.past.adopt(&mut old.past);
        self.primed = true;
    }
}

/// 両方に在る線だけを引き継ぐ。
fn adopt_line<T: Copy>(new: &mut Option<Line<T>>, old: &mut Option<Line<T>>) {
    if let (Some(new), Some(old)) = (new, old) {
        new.adopt(old);
    }
}

/// 進めるブロックの長さと、値を引き直す間隔。
#[derive(Clone, Copy)]
struct Span {
    frames: usize,
    first_sample: u64,
    step: u64,
}

impl Span {
    /// `frame` の次に引き直す所。遅れの無い所の読み方 (`native::run_native` の区切り) と同じく、曲の中のサンプル位置で数える。
    fn renews_after(self, frame: usize) -> usize {
        frame + (self.step - (self.first_sample + frame as u64) % self.step) as usize
    }
}

/// つまみの値を引き直す間隔: ミキサーのつまみは 1 サンプルずつ、device のつまみは内蔵 device が値を使う刻みで (plugin と Limiter は
/// これより粗く読む)。
fn step_of(target: &AutomationTarget) -> u64 {
    if matches!(target, AutomationTarget::TrackBuiltin(_)) { 1 } else { CONTROL as u64 }
}

/// つまみが効く流れ。同じ所でも、音とノートは遅れが違う (ノートは受け取る側が遅らせる)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Flow {
    Audio,
    /// ノートの行き先を決めるつまみ (Selector) だけが使う。
    Notes,
}

/// レーンが決める値。
#[derive(Clone, Copy)]
enum LaneAt {
    /// カーブの値。録音中は、そのときのつまみの値 (カーブになるはずの値)。
    Curve(f64),
    /// クリップの外 (いまの曲の、レーンの既定値)。
    Default,
    /// 録音中で、つまみの値を plugin だけが持つ。
    Held,
}

/// 変調の深さ。
#[derive(Clone, Copy)]
struct DepthAt {
    /// 実効の深さ。面に無い間は NaN。
    value: f32,
    /// そのうち、変調が足した分。
    added: f64,
}

/// レーン 1 本。
struct LaneLine {
    key: (u32, Flow),
    target: AutomationTarget,
    curve: Line<LaneAt>,
}

/// 変調の配線 1 本。
struct RoutingLine {
    key: (u32, Flow),
    source_id: u32,
    step: u64,
    /// ソースの値。面に無い間は NaN。
    scalar: Option<Line<f32>>,
    /// 深さ (深さが動く配線だけ)。
    depth: Option<Line<DepthAt>>,
    /// いま、深さをつまみが決めているか (レーンが無いか、録音中)。
    depth_by_knob: bool,
    /// ノート起点のソースのつまみ。面に無い間は `None`。
    note: Option<Line<Option<NoteParams>>>,
}

/// レーンの値が動きうるか (クリップもセルも無いレーンは、既定値のまま)。
pub fn lane_moves(lane: &AutomationLane) -> bool {
    lane.enabled && !(lane.clips.is_empty() && lane.session_clips.is_empty())
}

/// 変調のソース (compile 時に見る性質)。
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceTrait {
    /// 値がもう遅れている量 (envelope follower: 聴いている音の位置)。
    pub lag: u32,
    pub per_note: bool,
}

/// 1 つの program (か送り 1 本) が読む値の線。`lanes` と `routings` は `key` (id と流れ) の昇順。
#[derive(Default)]
pub struct LateValues {
    lanes: Vec<LaneLine>,
    routings: Vec<RoutingLine>,
    /// 同じ所に届く音の、曲の位置。
    pub transport: LateTransport,
}

static NOTHING_LATE: LateValues = LateValues { lanes: Vec::new(), routings: Vec::new(), transport: LateTransport::NONE };

/// 線を進めるのに要る、このブロックの曲の側。
#[derive(Clone, Copy)]
pub struct BlockValues<'a> {
    pub song: &'a Song,
    /// `song` の索引。
    pub index: &'a SongIndex,
    pub rows: &'a RowSourceTable,
    pub plane: ModTickPlaneRef<'a>,
    pub recording_lanes: &'a RecordingLanes,
    pub playing: bool,
    pub playhead_beats: f64,
    pub bpm: f32,
    pub loop_region: LoopRegion,
    pub sample_rate: u32,
    pub frames: u32,
}

impl BlockValues<'_> {
    /// 置き場 `at` のレーン `view` を録音中か。
    fn records(&self, at: ParamStoreAt, target: &AutomationTarget) -> bool {
        is_recording(self.recording_lanes, self.song.store_owner(at).unwrap_or(MASTER_TRACK_ID), target)
    }

    /// 録音中のレーン `view` の、いまの値。
    fn knob(&self, at: ParamStoreAt, view: LaneView<'_>) -> LaneAt {
        let value = match view.lane.target {
            // Song が値を持つ plugin は、つまみを動かすとレーンの既定値も動く。
            AutomationTarget::PluginParam { device_id, .. } => (self.index.device(self.song, device_id))
                .and_then(Device::as_plugin)
                .is_some_and(PluginInstance::song_owns_param_values)
                .then_some(view.lane.default_value),
            ref target => self.index.knob_value(self.song, at, target),
        };
        value.map_or(LaneAt::Held, LaneAt::Curve)
    }
}

impl LateValues {
    /// 1 つの置き場 (`lanes` / `routings`) の線を作る (off-RT)。`lag` = つまみが効く所の、その流れの位置 (0 = 線を置かない)、
    /// `depth_lag` = その配線の深さを動かすものが、もう遅れている量 (`None` = 動かない)。
    pub fn build(
        lanes: &[AutomationLane],
        routings: &[ModRouting],
        lag: impl Fn(&AutomationTarget, Flow) -> u32,
        source: impl Fn(u32) -> SourceTrait,
        depth_lag: impl Fn(u32) -> Option<u32>,
    ) -> Self {
        let mut out = Self::default();
        for flow in [Flow::Audio, Flow::Notes] {
            // 動かないレーンには置かない (編集のたびに作り直すので、クリップかセルが入れば付く)。
            for lane in lanes.iter().filter(|l| lane_moves(l)) {
                if let Some(curve) = Line::new(lag(&lane.target, flow), LaneAt::Default) {
                    out.lanes.push(LaneLine { key: (lane.id, flow), target: lane.target.clone(), curve });
                }
            }
            for r in routings.iter().filter(|r| r.enabled) {
                let (lag, source) = (lag(&r.target, flow), source(r.source_id));
                let depth = depth_lag(r.id).map_or(0, |already| lag.saturating_sub(already));
                let note = if source.per_note && matches!(r.target, AutomationTarget::PluginParam { .. }) { lag } else { 0 };
                let line = RoutingLine {
                    key: (r.id, flow),
                    source_id: r.source_id,
                    step: step_of(&r.target),
                    // 先の音は聴けないので、聴いている音の方が遅ければ今の値のまま。
                    scalar: Line::new(lag.saturating_sub(source.lag), f32::NAN),
                    depth: Line::new(depth, DepthAt { value: 0.0, added: 0.0 }),
                    depth_by_knob: true,
                    note: Line::new(note, None),
                };
                if line.scalar.is_some() || line.depth.is_some() || line.note.is_some() {
                    out.routings.push(line);
                }
            }
        }
        // 未採番の id は重なりうる (引くときも並びの先頭)。
        out.lanes.sort_by_key(|l| l.key);
        out.lanes.dedup_by_key(|l| l.key);
        out.routings.sort_by_key(|r| r.key);
        out.routings.dedup_by_key(|r| r.key);
        out
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty() && self.routings.is_empty()
    }

    /// 置き場 `at` の線を 1 ブロックぶん進める。
    pub fn advance(&mut self, at: ParamStoreAt, now: &BlockValues<'_>) {
        self.transport.advance(now.frames, || Moment {
            playing: now.playing,
            first_sample: now.plane.first_sample() as i64,
            beat: now.playhead_beats,
            bpm: now.bpm,
            loop_region: now.loop_region,
            row: now.rows.store_rows(at).track(),
            sample_rate: now.sample_rate,
        });
        if self.is_empty() {
            return;
        }
        let store = now.index.store(now.song, at);
        let span = |step| Span { frames: now.frames as usize, first_sample: now.plane.first_sample(), step };
        let beats_per_frame = f64::from(now.bpm.max(0.0)) / (60.0 * f64::from(now.sample_rate.max(1)));
        for line in &mut self.lanes {
            let span = span(step_of(&line.target));
            let Some(view) = store.lane_by_id(line.key.0) else {
                line.curve.advance(span, |_| LaneAt::Default);
                continue;
            };
            if now.records(at, &line.target) {
                let knob = now.knob(at, view);
                // 録った分は送り直せないので、それより前のカーブの値も送らない (手で動かした値を上書きしたまま残る)。
                if matches!(knob, LaneAt::Held) && !matches!(line.curve.past.newest(), LaneAt::Held) {
                    line.curve.past.fill(LaneAt::Held);
                }
                line.curve.advance(span, |_| knob);
                continue;
            }
            let src = now.rows.store_rows(at).lane(view.pos);
            let mut reader = LaneReader::new(view.lane, &now.song.clip_contents);
            line.curve.advance(span, |f| {
                let beat = now.playhead_beats + f64::from(f) * beats_per_frame;
                read_curve(&mut reader, view, phase_at_frame(src, f), beat).map_or(LaneAt::Default, LaneAt::Curve)
            });
        }
        for line in &mut self.routings {
            let (id, source, span) = (line.key.0, line.source_id, span(line.step));
            if let Some(scalar) = &mut line.scalar {
                scalar.advance(span, |f| now.plane.scalar_at_frame_opt(source, f).unwrap_or(f32::NAN));
            }
            if let Some(depth) = &mut line.depth {
                let target = AutomationTarget::ModRoutingDepth { routing_id: id };
                line.depth_by_knob = store.enabled_lane(&target).is_none() || now.records(at, &target);
                depth.advance(span, |f| {
                    let value = now.plane.depth_at_frame(id, f).unwrap_or(f32::NAN);
                    let base = now.plane.depth_base_at_frame(id, f).unwrap_or(value);
                    DepthAt { value, added: f64::from(value) - f64::from(base) }
                });
            }
            if let Some(note) = &mut line.note {
                note.advance(span, |f| now.plane.note_params_at(source, f).map(|(_, p)| p));
            }
        }
    }

    /// 再 compile を跨いで線の中身を引き継ぐ (RT 上)。引き継がないと、曲を編集し続けている間、値が止まる。
    pub fn adopt_state_from(&mut self, old: &mut Self) {
        self.transport.adopt(&mut old.transport);
        for new in &mut self.lanes {
            // つまみを替えたレーンの値は単位が違う。
            let found = old.lanes.binary_search_by_key(&new.key, |l| l.key).ok().map(|i| &mut old.lanes[i]);
            if let Some(o) = found.filter(|o| o.target == new.target) {
                new.curve.adopt(&mut o.curve);
            }
        }
        for new in &mut self.routings {
            let found = old.routings.binary_search_by_key(&new.key, |r| r.key).ok().map(|i| &mut old.routings[i]);
            if let Some(o) = found.filter(|o| o.source_id == new.source_id) {
                adopt_line(&mut new.scalar, &mut o.scalar);
                adopt_line(&mut new.depth, &mut o.depth);
                adopt_line(&mut new.note, &mut o.note);
            }
        }
    }

    /// 録音中の plugin のつまみ `target` に、線が新しく付いた (クリップの無いレーンに録っている)。もう録り終えていても、
    /// 録っている間の音が通り過ぎるまでは送らず、手で動かした値を残す (`advance` の録り始めと同じ)。
    pub fn hold_recorded(&mut self, target: &AutomationTarget) {
        let AutomationTarget::PluginParam { .. } = target else { return };
        for line in self.lanes.iter_mut().filter(|l| l.target == *target) {
            line.curve.start_from(LaneAt::Held);
        }
    }

    fn lane(&self, key: (u32, Flow)) -> Option<&LaneLine> {
        self.lanes.binary_search_by_key(&key, |l| l.key).ok().map(|i| &self.lanes[i])
    }

    fn routing(&self, key: (u32, Flow)) -> Option<&RoutingLine> {
        self.routings.binary_search_by_key(&key, |r| r.key).ok().map(|i| &self.routings[i])
    }
}

/// つまみの値の読み口: 今の変調の面と、遅れのある所の線。
#[derive(Clone, Copy)]
pub struct ValuePlane<'a> {
    now: ModTickPlaneRef<'a>,
    late: &'a LateValues,
    flow: Flow,
    /// 鳴っているノートの所の遅れ ([`Self::late_note_time`])。
    notes_lag: u32,
}

/// 遅れの無い読み口。
impl<'a> From<ModTickPlaneRef<'a>> for ValuePlane<'a> {
    fn from(now: ModTickPlaneRef<'a>) -> Self {
        Self::new(now, &NOTHING_LATE)
    }
}

/// レーンの値の読み口。
pub struct LaneValues<'a> {
    /// 遅れて届くなら、その線。
    late: Option<&'a LaneLine>,
    view: LaneView<'a>,
    src: RowTimeSource,
    reader: LaneReader<'a>,
}

impl LaneValues<'_> {
    /// `frame` (拍は `beat`) の値。`None` = plugin が持っているつまみの値のまま (録り終えた直後)。
    #[inline]
    pub fn at(&mut self, frame: u32, beat: f64) -> Option<f64> {
        let Some(line) = self.late else {
            return Some(read_lane(&mut self.reader, self.view, phase_at_frame(self.src, frame), beat));
        };
        match line.curve.at(frame) {
            Some(LaneAt::Curve(v)) => Some(v),
            Some(LaneAt::Default) | None => Some(self.view.lane.default_value),
            Some(LaneAt::Held) => None,
        }
    }
}

impl<'a> ValuePlane<'a> {
    #[must_use]
    pub fn new(now: ModTickPlaneRef<'a>, late: &'a LateValues) -> Self {
        Self { now, late, flow: Flow::Audio, notes_lag: 0 }
    }

    /// 音ではなくノートの位置の値を読む口。
    #[must_use]
    pub fn for_notes(self) -> Self {
        Self { flow: Flow::Notes, ..self }
    }

    fn routing(&self, r: &ModRouting) -> Option<&'a RoutingLine> {
        self.late.routing((r.id, self.flow))
    }

    /// buffer 先頭の絶対 song サンプル位置。
    #[must_use]
    pub fn first_sample(&self) -> u64 {
        self.now.first_sample()
    }

    /// `lag` 遅れてノートが届く plugin のための読み口。
    #[must_use]
    pub fn with_notes_late_by(self, lag: u32) -> Self {
        Self { notes_lag: lag, ..self }
    }

    /// `frame` に鳴っているノートの所の時刻 (拍, 秒)。遅れが無ければ `None` (いまの時刻のまま)。
    #[must_use]
    pub fn late_note_time(&self, frame: u32) -> Option<(f64, f64)> {
        (self.notes_lag > 0).then(|| self.late.transport.at(self.notes_lag, frame)).flatten().map(|here| here.note_time())
    }

    /// 遅れて届く音の、再生の状態の記録。
    #[must_use]
    pub fn late_transport(&self) -> &'a LateTransport {
        &self.late.transport
    }

    /// 変調の刻みの頭の frame。
    pub fn starts(&self, frames: u32) -> impl Iterator<Item = u32> + '_ {
        self.now.starts(frames)
    }

    /// `view` (行は `rows`) の値の読み口。
    #[must_use]
    pub fn lane(&self, view: LaneView<'a>, rows: TrackRows<'_>, clip_contents: &'a HashMap<ContentId, ClipContent>) -> LaneValues<'a> {
        LaneValues {
            late: self.late.lane((view.lane.id, self.flow)),
            view,
            src: rows.lane(view.pos),
            reader: LaneReader::new(view.lane, clip_contents),
        }
    }

    /// `lane` の値は遅れて届くか。
    #[must_use]
    pub fn is_late(&self, lane: &AutomationLane) -> bool {
        self.late.lane((lane.id, self.flow)).is_some()
    }

    /// 遅れて届く値が 1 つも無いか。
    #[must_use]
    pub fn all_now(&self) -> bool {
        self.late.is_empty()
    }

    /// 配線 `r` のソースの値。いま面に無いソース (バイパス中など) は `None`。
    #[inline]
    #[must_use]
    pub fn scalar(&self, r: &ModRouting, frame: u32) -> Option<f32> {
        match self.routing(r).and_then(|l| l.scalar.as_ref()) {
            Some(line) => line.at(frame).filter(|v| !v.is_nan() && self.now.has_source(r.source_id)),
            None => self.now.scalar_at_frame_opt(r.source_id, frame),
        }
    }

    /// 配線 `r` の実効の深さ。
    #[inline]
    #[must_use]
    pub fn depth(&self, r: &ModRouting, frame: u32) -> f32 {
        match self.routing(r).and_then(|l| Some((l.depth_by_knob, l.depth.as_ref()?.at(frame)?))) {
            Some((_, depth)) if depth.value.is_nan() => r.depth,
            Some((true, depth)) => (f64::from(r.depth) + depth.added).clamp(-1.0, 1.0) as f32,
            Some((false, depth)) => depth.value,
            None => self.now.depth_at_frame(r.id, frame).unwrap_or(r.depth),
        }
    }

    #[must_use]
    pub fn source_node(&self, source_id: u32) -> Option<&'a ModNode> {
        self.now.source_node(source_id)
    }

    /// ノート起点のソースと、`frame` で効くつまみ。ノート起点でなければ `None`。
    #[must_use]
    pub fn note_params(&self, r: &ModRouting, frame: u32) -> Option<(&'a ModNode, NoteParams)> {
        let (node, now) = self.now.note_params_at(r.source_id, frame)?;
        let late = self.routing(r).and_then(|l| l.note.as_ref()?.at(frame));
        Some((node, late.unwrap_or(Some(now))?))
    }

    /// `subject` のつまみへ遅れて届く値があれば、その遅れ。
    #[must_use]
    pub fn delay_of(&self, store: ParamStore<'_>, subject: ParamSubject) -> Option<u32> {
        if self.late.is_empty() {
            return None;
        }
        let lanes = store.lanes_of(subject).filter_map(|v| self.late.lane((v.lane.id, self.flow))).map(|l| l.curve.delay());
        let routings = store.targets_of(subject).flat_map(|(_, rs)| rs.iter()).filter_map(|r| self.routing(r));
        let moved = routings.flat_map(|l| [l.scalar.as_ref().map(Line::delay), l.depth.as_ref().map(Line::delay)]).flatten();
        lanes.chain(moved).max()
    }
}

#[cfg(test)]
mod tests {
    use common::plugin_format::PluginFormat;
    use common::model::{AutomationClip, AutomationContent, AutomationCurve, AutomationPoint, Polarity, Track, TrackBuiltinParam};

    use super::*;

    const FRAMES: u32 = 64;
    const PAN: AutomationTarget = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan);
    const DEPTH: AutomationTarget = AutomationTarget::ModRoutingDepth { routing_id: 7 };

    /// 0 拍から 1 拍で 0 → 1 に上がる `target` のレーンを持つ曲。
    fn ramp_song(target: AutomationTarget) -> Song {
        let mut song = Song::default();
        let point = |id, at| AutomationPoint { id, time_beat: at, value: at, curve: AutomationCurve::Linear };
        let curve = AutomationContent { points: vec![point(1, 0.0), point(2, 1.0)], next_point_id: 3 };
        let content_id = song.alloc_content(ClipContent::Automation(curve), String::new());
        let clip = AutomationClip { id: 1, length_beats: 1.0, content_id, ..AutomationClip::default() };
        let lane = AutomationLane { id: 1, clips: vec![clip], ..AutomationLane::new(target, 0.5) };
        song.tracks.push(Track { id: 1, automation_lanes: vec![lane], ..Track::default() });
        song
    }

    fn build(song: &Song, lag: u32) -> LateValues {
        let track = &song.tracks[0];
        let lag = |t: &AutomationTarget, flow| if flow == Flow::Audio && *t != DEPTH { lag } else { 0 };
        LateValues::build(&track.automation_lanes, &track.mod_routings, lag, |_| SourceTrait::default(), |_| Some(0))
    }

    /// `block` 個目のブロックを進める (RT で通る所)。
    fn advance(late: &mut LateValues, song: &Song, index: &SongIndex, plane: ModTickPlaneRef<'_>, rec: &RecordingLanes, block: u32) {
        late.advance(ParamStoreAt::Track(0), &BlockValues {
            song,
            index,
            rows: &RowSourceTable::default(),
            plane,
            recording_lanes: rec,
            playing: true,
            playhead_beats: f64::from(block * FRAMES) / 24_000.0,
            bpm: 120.0,
            loop_region: LoopRegion::default(),
            sample_rate: 48_000,
            frames: FRAMES,
        });
    }

    /// [`advance`] して、レーンの値を `out` に足す。
    fn step(late: &mut LateValues, song: &Song, index: &SongIndex, rec: &RecordingLanes, block: u32, out: &mut Vec<Option<f64>>) {
        let plane = ModTickPlaneRef::default();
        advance(late, song, index, plane, rec, block);
        let view = index.track_store(song, 0).lane_by_id(1).expect("レーン");
        let mut lane = ValuePlane::new(plane, late).lane(view, TrackRows::default(), &song.clip_contents);
        assert!(lane.late.is_some(), "線がある");
        out.extend((0..FRAMES).map(|f| lane.at(f, 0.0)));
    }

    /// 遅れの長さが変わった線は、手元にある過去から続ける。伸びたぶんは一番古い値で待ち、縮んだぶんは飛ばす (音の遅延線と同じ)。
    #[test]
    fn 遅れが変わったら手元の値から続ける() {
        let song = ramp_song(PAN);
        let (index, rec) = (SongIndex::build(&song), RecordingLanes::default());
        let at = |sample: i64| sample.max(0) as f64 / 24_000.0;
        let (mut late, mut got) = (build(&song, 100), Vec::with_capacity(1024));
        (0..4).for_each(|k| step(&mut late, &song, &index, &rec, k, &mut got));
        for (lag, blocks, held) in [(150, 4..8, 156), (30, 8..10, 0)] {
            let mut next = build(&song, lag);
            next.adopt_state_from(&mut late);
            late = next;
            let from = i64::from(blocks.start * FRAMES);
            blocks.for_each(|k| step(&mut late, &song, &index, &rec, k, &mut got));
            for (i, value) in got.iter().enumerate().skip(from as usize) {
                let (value, want) = (value.expect("カーブ"), at((i as i64 - i64::from(lag)).max(held)));
                assert!((value - want).abs() < 1e-9, "遅れ {lag}: {i} サンプル目が {value} (正しくは {want})");
            }
        }
    }

    /// 録り終えた後は、録っている間のつまみの動きが、そのとき流れていた音と一緒に出てくる。
    #[test]
    fn 録音した動きは録った音と一緒に届く() {
        let mut song = ramp_song(PAN);
        let index = SongIndex::build(&song);
        let (none, on) = (RecordingLanes::default(), RecordingLanes::from([(1, PAN)]));
        let (mut late, mut got) = (build(&song, 100), Vec::new());
        for k in 0..8 {
            song.tracks[0].pan = -0.125 * k as f32;
            step(&mut late, &song, &index, if (2..4).contains(&k) { &on } else { &none }, k, &mut got);
        }
        for (i, value) in got.iter().enumerate() {
            let want = match i {
                228..292 => -0.25,
                292..356 => -0.375,
                _ => i.saturating_sub(100) as f64 / 24_000.0,
            };
            assert!((value.expect("カーブ") - want).abs() < 1e-9, "{i} サンプル目が {value:?} (正しくは {want})");
        }
    }

    /// 録り終えた直後、録っている間の音に付くプラグインの値: Song が値を持つ plugin はそのときのつまみの値、自分で持つ plugin
    /// には何も送らない (最後に動かした値のまま)。
    #[test]
    fn 録り終えた直後のプラグインのつまみ() {
        for (format, want) in [(PluginFormat::Builtin, Some(0.25)), (PluginFormat::Clap, None)] {
            let target = AutomationTarget::PluginParam { device_id: 9, param_id: 1, legacy_device_index: None };
            let mut song = ramp_song(target.clone());
            song.tracks[0].devices.push(Device::Plugin(PluginInstance { id: 9, ..PluginInstance::new(String::new(), format) }));
            let index = SongIndex::build(&song);
            let (mut late, mut got) = (build(&song, 100), Vec::new());
            song.tracks[0].automation_lanes[0].default_value = 0.25;
            step(&mut late, &song, &index, &RecordingLanes::from([(1, target)]), 0, &mut got);
            // GUI は録り終えると、レーンの既定値を録る前へ戻す。
            song.tracks[0].automation_lanes[0].default_value = 0.5;
            step(&mut late, &song, &index, &RecordingLanes::default(), 1, &mut got);
            assert_eq!(got[127], want, "{format:?}");
        }
    }

    /// 値を自分で持つ plugin のつまみを遅れより短く録ると、手で動かした値が、録った分の音が通り過ぎるまで残る
    /// (録る前のカーブの値を送ると、それで上書きされる)。
    #[test]
    fn 短く録ったプラグインのつまみは録る前のカーブへ戻らない() {
        let target = AutomationTarget::PluginParam { device_id: 9, param_id: 1, legacy_device_index: None };
        let mut song = ramp_song(target.clone());
        song.tracks[0].devices.push(Device::Plugin(PluginInstance { id: 9, ..PluginInstance::new(String::new(), PluginFormat::Clap) }));
        let index = SongIndex::build(&song);
        let (none, on) = (RecordingLanes::default(), RecordingLanes::from([(1, target)]));
        let (mut late, mut got) = (build(&song, 200), Vec::new());
        // 5 ブロック再生 → 1 ブロックだけ録る → 続き。
        for k in 0..12 {
            step(&mut late, &song, &index, if k == 5 { &on } else { &none }, k, &mut got);
        }
        let (start, end) = (5 * FRAMES as usize, 6 * FRAMES as usize + 200);
        assert!(got[..start].iter().chain(&got[end..]).all(Option::is_some), "録る前と、録った分が通り過ぎた後はカーブ");
        assert!(got[start..end].iter().all(Option::is_none), "録り始めから、録った分が通り過ぎるまで送らない");
    }

    /// 遅れ 100 の所に効く、深さの動く配線を読む。`knob` = つまみの深さ、`now` = 刻みごとの (変調を足す前, 足した後) の深さ。
    fn read_depth(late: &mut LateValues, song: &mut Song, rec: &RecordingLanes, knob: f32, now: [(f32, f32); 2]) -> f32 {
        song.tracks[0].mod_routings[0].depth = knob;
        let (bases, depths) = (now.map(|(base, _)| base), now.map(|(_, depth)| depth));
        let plane = ModTickPlaneRef { depth_bases: &bases, ..ModTickPlaneRef::with_depths(&[1], &[0.0; 2], &[7], &depths, FRAMES) };
        let index = SongIndex::build(song);
        advance(late, song, &index, plane, rec, 0);
        ValuePlane::new(plane, late).depth(&song.tracks[0].mod_routings[0], 0)
    }

    fn depth_song() -> Song {
        let mut song = ramp_song(DEPTH);
        song.tracks[0].mod_routings.push(ModRouting { id: 7, target: PAN, source_id: 1, depth: 0.5, polarity: Polarity::Unipolar, enabled: true });
        song
    }

    /// 変調で動く深さも、手で動かした分はその場で効く。遅れて届くのは変調が足した分だけ。
    #[test]
    fn 深さのつまみは待たずに効く() {
        let mut song = depth_song();
        song.tracks[0].automation_lanes.clear();
        let mut late = build(&song, 100);
        let mut read = |knob, now| read_depth(&mut late, &mut song, &RecordingLanes::default(), knob, [(knob, now); 2]);
        assert_eq!(read(0.5, 0.75), 0.75);
        assert_eq!(read(0.125, 0.375), 0.375, "つまみはすぐ");
        assert_eq!(read(0.125, 0.125), 0.375, "変調が足した分は遅れて");
        assert_eq!([read(0.125, 0.125), read(0.125, 0.125)], [0.375, 0.125]);
    }

    /// 深さのレーンを録り始めたら、手元に残っている前のカーブを待たずにつまみの深さになる。
    #[test]
    fn 深さのレーンも録り始めたらすぐつまみの値になる() {
        let mut song = depth_song();
        let mut late = build(&song, 100);
        let (none, on) = (RecordingLanes::default(), RecordingLanes::from([(1, DEPTH)]));
        // レーン 0.25 とつまみ 0.5 に、変調が 0.125 を足している。
        let (lane, knob) = ((0.25, 0.375), (0.5, 0.625));
        let mut read = |rec, now| read_depth(&mut late, &mut song, rec, 0.5, now);
        assert_eq!(read(&none, [lane; 2]), 0.375, "カーブ");
        // 最初の刻みは、録り始める前に評価してある。
        assert_eq!(read(&on, [lane, knob]), 0.625, "録音の始まり");
        assert_eq!([read(&on, [knob; 2]), read(&on, [knob; 2]), read(&on, [knob; 2])], [0.625; 3], "録音中");
        assert_eq!([read(&none, [knob, lane]), read(&none, [lane; 2])], [0.625; 2], "録り終えて、録っている間の音");
        let joint = read(&none, [lane; 2]);
        assert!(joint > 0.375 && joint < 0.625, "刻みの間はつながる: {joint}");
        assert_eq!(read(&none, [lane; 2]), 0.375, "録り終えた後の音");
    }

    #[cfg(feature = "rt-assert")]
    #[test]
    fn 進めるのも引き継ぐのも確保しない() {
        let song = ramp_song(PAN);
        let (index, rec) = (SongIndex::build(&song), RecordingLanes::default());
        let (mut old, mut out) = (build(&song, 100), Vec::with_capacity(1024));
        let (mut same, mut longer) = (build(&song, 100), build(&song, 900));
        assert_no_alloc::assert_no_alloc(|| {
            step(&mut old, &song, &index, &rec, 0, &mut out);
            same.adopt_state_from(&mut old);
            step(&mut same, &song, &index, &rec, 1, &mut out);
            longer.adopt_state_from(&mut same);
            step(&mut longer, &song, &index, &rec, 2, &mut out);
        });
    }
}
