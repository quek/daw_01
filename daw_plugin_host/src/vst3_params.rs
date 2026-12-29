#![allow(unsafe_op_in_unsafe_fn)]

//! Host-side `IParameterChanges` / `IParamValueQueue` for feeding parameter
//! automation into a VST3 plugin's `process()` (`ProcessData.
//! inputParameterChanges`).
//!
//! Mirrors `vst3_events.rs`: the host owns reusable `ComWrapper` instances
//! for the plugin's lifetime and refills them via `set_changes` before every
//! `process()`. `UnsafeCell` keeps the audio-thread access lock-free; the
//! audio thread is single-threaded so there is no real sharing.

use std::cell::UnsafeCell;
use std::sync::Arc;

use com_scrape_types::Class;
use vst3::ComWrapper;
use vst3::Steinberg::{
    int32, kInvalidArgument, kResultFalse, kResultOk, tresult,
    Vst::{
        IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait,
        ParamID, ParamValue,
    },
};

use crate::plugin_instance::{ParamEventKind, TimedParamEvent};
use crate::param_board::ParamBoard;
use crate::param_fold::{FoldedParam, ModLedger};
use crate::process_scaffold::{GestureHold, ParamMap};
use crate::vst3_controller_feed::ControllerFeed;

/// 窓の編集のうち 1 buffer に載せる param の数。残りは次の buffer へ回る (`GuiParamEdits::take_into`)。
pub const MAX_EDITS_PER_BUFFER: usize = 64;

/// Max distinct parameters in a single buffer: 64 automated / modulated ones
/// plus a full load of window edits, so neither crowds out the other.
/// Pre-allocated pool size so `set_changes` never heap-allocates in the audio
/// thread. Real automation rarely touches more than a handful of params per
/// buffer; excess distinct params in one buffer are dropped (logged once via
/// the caller).
pub const MAX_PARAM_QUEUES: usize = 64 + MAX_EDITS_PER_BUFFER;

/// One parameter's automation points for the current buffer. The host fills
/// it via `reset` + `push`; the plugin reads it through the
/// `IParamValueQueue` vtable during `process()`.
pub struct Vst3ParamValueQueue {
    param_id: UnsafeCell<u32>,
    /// `(sampleOffset, normalized value)`. Pushed in event order; daw_audio
    /// emits param events in ascending time so offsets stay monotonic
    /// (VST3 spec requirement for a value queue).
    points: UnsafeCell<Vec<(i32, f64)>>,
}

// SAFETY: only the audio thread touches a queue during `process()`; the
// host fills it on the same thread immediately before. Same contract as
// `Vst3InEventList`.
unsafe impl Send for Vst3ParamValueQueue {}
unsafe impl Sync for Vst3ParamValueQueue {}

impl Vst3ParamValueQueue {
    fn new() -> Self {
        Self {
            param_id: UnsafeCell::new(0),
            points: UnsafeCell::new(Vec::with_capacity(64)),
        }
    }

    fn reset(&self, id: u32) {
        let points = unsafe { &mut *self.points.get() };
        points.clear();
        unsafe { *self.param_id.get() = id };
    }

    fn push(&self, sample_offset: i32, value: f64) {
        let points = unsafe { &mut *self.points.get() };
        // RT 安全: 事前確保 capacity (64) を超える push は realloc になる。
        // 1 buffer に 64 点超の同一 param 自動化点は drop (CLAP collector /
        // process_server の append と同じ invariant、 review)。
        if points.len() < points.capacity() {
            points.push((sample_offset, value));
        }
    }

    fn id_value(&self) -> u32 {
        unsafe { *self.param_id.get() }
    }
}

impl Class for Vst3ParamValueQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Vst3ParamValueQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        *self.param_id.get()
    }

    unsafe fn getPointCount(&self) -> int32 {
        (*self.points.get()).len() as int32
    }

    unsafe fn getPoint(
        &self,
        index: int32,
        sample_offset: *mut int32,
        value: *mut ParamValue,
    ) -> tresult {
        if sample_offset.is_null() || value.is_null() || index < 0 {
            return kInvalidArgument;
        }
        let points = &*self.points.get();
        let Some(&(so, v)) = points.get(index as usize) else {
            return kInvalidArgument;
        };
        *sample_offset = so;
        *value = v;
        kResultOk
    }

    unsafe fn addPoint(
        &self,
        _sample_offset: int32,
        _value: ParamValue,
        _index: *mut int32,
    ) -> tresult {
        // Host-owned input queue: the plugin must not add points to it.
        kResultFalse
    }
}

/// Host-side `IParameterChanges` handed to the plugin via
/// `ProcessData.inputParameterChanges`. Owns a fixed pool of
/// `Vst3ParamValueQueue` (one per automated param this buffer). The audio
/// thread refills it via `set_changes` before each `process()`; the plugin
/// reads it during `process()`.
pub struct Vst3InParamChanges {
    queues: Vec<ComWrapper<Vst3ParamValueQueue>>,
    /// Number of queues active this buffer (`<= queues.len()`).
    used: UnsafeCell<usize>,
}

unsafe impl Send for Vst3InParamChanges {}
unsafe impl Sync for Vst3InParamChanges {}

impl Vst3InParamChanges {
    pub fn new() -> Self {
        let mut queues = Vec::with_capacity(MAX_PARAM_QUEUES);
        for _ in 0..MAX_PARAM_QUEUES {
            queues.push(ComWrapper::new(Vst3ParamValueQueue::new()));
        }
        Self {
            queues,
            used: UnsafeCell::new(0),
        }
    }

    /// Group `events` by `param_id` into the pre-allocated queues. Steady
    /// state allocates nothing (queue `Vec`s retain capacity). Distinct
    /// params beyond the pool size are dropped; returns `true` when that
    /// happened so the caller can warn.
    pub fn set_changes(&self, events: &[TimedParamEvent]) -> bool {
        let mut n_used: usize = 0;
        let mut overflowed = false;
        for ev in events {
            // Reuse the queue already assigned to this param_id this buffer.
            let qi = self.queues[..n_used].iter().position(|q| q.id_value() == ev.param_id);
            let idx = match qi {
                Some(i) => i,
                None => {
                    if n_used >= self.queues.len() {
                        overflowed = true;
                        continue;
                    }
                    let i = n_used;
                    self.queues[i].reset(ev.param_id);
                    n_used += 1;
                    i
                }
            };
            let so = ev.time.min(i32::MAX as u32) as i32;
            self.queues[idx].push(so, ev.value);
        }
        unsafe { *self.used.get() = n_used };
        overflowed
    }
}

impl Class for Vst3InParamChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for Vst3InParamChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        *self.used.get() as int32
    }

    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        let used = *self.used.get();
        if index < 0 || index as usize >= used {
            return std::ptr::null_mut();
        }
        // Borrowed pointer per VST3 spec: the queue is owned by this changes
        // object for the duration of `process()`. The temporary `ComPtr`
        // releases its addRef on drop, but the `ComWrapper` keeps its own ref
        // so the object stays alive (same idiom as `Vst3InEventList` →
        // `inputEvents` in `vst3_plugin.rs::process`).
        match self.queues[index as usize].to_com_ptr::<IParamValueQueue>() {
            Some(p) => p.as_ptr(),
            None => std::ptr::null_mut(),
        }
    }

    unsafe fn addParameterData(
        &self,
        _id: *const ParamID,
        _index: *mut int32,
    ) -> *mut IParamValueQueue {
        // Host input is read-only from the plugin's perspective.
        std::ptr::null_mut()
    }
}

/// VST3 には変調の口が無いので、変調 (正規化 offset) を基準値に畳んだ値の列にして渡す。確保は作るときだけ。
pub struct ParamFold {
    /// normalized。知らない param は足さない (RT で確保しない)。
    params: ParamMap<FoldedParam>,
    mods: ModLedger,
    folded: Vec<TimedParamEvent>,
    /// 画面側へ返す値 (変調を畳む前)。
    feed: Arc<ControllerFeed>,
    /// 聞き直した値を受け取る口。
    pub board: Arc<ParamBoard>,
}

/// 渡した値と答えを同じとみなす幅 (normalized)。
const TOLERANCE: f64 = 1e-4;

impl ParamFold {
    /// `values` = 全 param の今の値。`echoes` = 渡した値が controller の答えになる ([`ParamBoard::new`])。
    pub fn new(values: &[(u32, f64)], echoes: bool, feed: Arc<ControllerFeed>) -> Self {
        use common::process_data::{MAX_PARAM_MODS, MAX_RT_EVENT_BUFFER};
        Self {
            params: values.iter().enumerate().map(|(row, &(id, value))| (id, FoldedParam::new(value.clamp(0.0, 1.0), row))).collect(),
            mods: ModLedger::default(),
            // 届いた event + 窓の編集 + 外れた変調を戻す分 (`ModLedger` が覚える数まで)。
            folded: Vec::with_capacity(MAX_RT_EVENT_BUFFER + MAX_EDITS_PER_BUFFER + 2 * MAX_PARAM_MODS),
            feed,
            board: Arc::new(ParamBoard::new(values.iter().map(|v| (v.0, TOLERANCE)), echoes)),
        }
    }

    /// 表を `values` の param に合わせる。残る param の基準値と変調は引き継ぐ (`process()` の来ない間に呼ぶ)。
    pub fn refit(&mut self, values: &[(u32, f64)], feed: Arc<ControllerFeed>) {
        let old = std::mem::take(&mut self.params);
        let row = |(row, &(id, value)): (usize, &(u32, f64))| {
            let mut p = old.get(&id).copied().unwrap_or_else(|| FoldedParam::new(value.clamp(0.0, 1.0), row));
            p.row = row;
            (id, p)
        };
        self.params = values.iter().enumerate().map(row).collect();
        self.mods.retain(|id| self.params.contains_key(&id));
        self.board = Arc::new(self.board.refitted(values.iter().map(|v| (v.0, TOLERANCE)), |_| true));
        self.feed = feed;
    }

    /// 画面側へ渡した値が DSP へ書かれうるとき、[`Self::fold`] の後に呼ぶ: 変調の掛かっている param は返さない (変調前の
    /// 値が鳴ってしまう)。停止中の JUCE の controller (`juce_VST3_Wrapper.cpp` の `Param::setNormalized`) と、controller と
    /// processor が同じオブジェクトのプラグイン (再生中も)。
    pub fn hold_back_modulated(&self, events: &[TimedParamEvent]) {
        events.iter().filter(|e| e.kind == ParamEventKind::Mod).for_each(|e| self.feed.forget(e.param_id));
    }

    /// 1 buffer ぶん。`edits` = 窓での編集 (frame 0 に、automation より先に入れる)、`events` = 時刻順。`IParamValueQueue`
    /// は時刻が戻らないことを求めるので、出力も時刻順。
    pub fn fold(
        &mut self,
        edits: &[(u32, f64)],
        events: &[TimedParamEvent],
        gestures: &GestureHold,
    ) -> &[TimedParamEvent] {
        let Self { params, mods, folded, feed, board } = self;
        let point = |time, id, value| TimedParamEvent::global(time, id, value, ParamEventKind::Value);
        // r.md #117: VST3 にはノート単位の param 変調が無い (global だけ効く)。
        let global = |e: &&TimedParamEvent| e.kind == ParamEventKind::Value || e.note_id < 0;
        let epoch = mods.begin();
        board.begin(epoch, |id, value| {
            if let Some(p) = params.get_mut(&id) {
                p.base = value.clamp(0.0, 1.0);
            }
        });
        folded.clear();
        for ev in events.iter().filter(global).filter(|e| e.kind == ParamEventKind::Mod) {
            if let Some(p) = params.get_mut(&ev.param_id) {
                p.mark(ev.param_id, mods);
            }
        }
        // 変調が来なくなった param を元の値に戻す (プラグインは最後に畳んだ値を持ち続ける)。窓で掴まれていても同じ
        // (基準値 = 手の値)。1 回きりなので先頭に置く (`Vst3InParamChanges` は param の数が上限を超えると後ろを捨てる)。
        mods.settle(|id, epoch| {
            let Some(p) = params.get_mut(&id) else { return false };
            if p.is_modulated(epoch) {
                return true;
            }
            p.place(epoch, 0, folded.len());
            folded.push(point(0, id, p.base));
            false
        });
        for &(id, _) in edits {
            feed.forget(id);
        }
        let edits = edits.iter().map(|&(id, value)| point(0, id, value));
        for ev in edits.chain(events.iter().filter(global).copied()) {
            let Some(p) = params.get_mut(&ev.param_id) else {
                // 知らない param の変調は、足す相手の値が分からない。
                if ev.kind == ParamEventKind::Value {
                    folded.push(ev);
                }
                continue;
            };
            let held = gestures.is_held(ev.param_id);
            // 基準値は **時刻順に 1 件ずつ**進める (buffer 末の値を全刻みに使わない)。
            match ev.kind {
                ParamEventKind::Value => p.base = ev.value,
                ParamEventKind::Mod => p.set_offset(ev.value),
            }
            // r.md #140: ユーザーが窓で掴んでいる間は畳んだ値を書かない (手の値が届く)。
            if held && ev.kind == ParamEventKind::Mod {
                continue;
            }
            let ev = point(ev.time, ev.param_id, p.value(epoch, held, (0.0, 1.0)));
            if p.is_modulated(epoch) {
                board.folded(p.row, epoch, p.base, ev.value);
            }
            let at = p.place(epoch, ev.time, folded.len());
            if at == folded.len() {
                folded.push(ev);
            } else {
                folded[at] = ev;
            }
        }
        for ev in events.iter().filter(|e| e.kind == ParamEventKind::Value) {
            feed.set(ev.param_id, ev.value);
        }
        folded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(time: u32, param_id: u32, value: f64) -> TimedParamEvent {
        TimedParamEvent::global(time, param_id, value, crate::plugin_instance::ParamEventKind::Value)
    }

    fn fold_of(values: &[(u32, f64)]) -> ParamFold {
        ParamFold::new(values, false, Arc::new(ControllerFeed::new(std::iter::empty())))
    }

    /// r.md #89: 変調は「その時刻までの」automation 値に畳む (buffer 末の値に畳むと、刻みごとに 2 つの値が交互に届く)。
    #[test]
    fn modulation_folds_over_the_automation_value_of_its_time() {
        let mut p = fold_of(&[(1, 0.0)]);
        let ev = |time, value, kind| TimedParamEvent::global(time, 1, value, kind);
        let events = [
            ev(0, 0.25, ParamEventKind::Value),
            ev(0, 0.125, ParamEventKind::Mod),
            ev(512, 0.75, ParamEventKind::Value),
            ev(512, 0.125, ParamEventKind::Mod),
        ];
        let got: Vec<_> = p.fold(&[], &events, &GestureHold::default()).iter().map(|e| (e.time, e.value)).collect();
        assert_eq!(got, [(0, 0.375), (512, 0.875)]);
    }

    /// 動くレーンに、buffer の頭で 1 度だけ届く一定の変調を掛ける: どの点もレーン + 変調。次の buffer で変調が後の刻みから
    /// 変わっても、それまでは前の量が掛かる。
    #[test]
    fn a_steady_modulation_covers_every_point_of_a_moving_lane() {
        let mut p = fold_of(&[(1, 0.0)]);
        let ev = |time, value, kind| TimedParamEvent::global(time, 1, value, kind);
        let lane = |time, value| ev(time, value, ParamEventKind::Value);
        let hold = GestureHold::default();
        let mut got = |events: &[TimedParamEvent]| p.fold(&[], events, &hold).iter().map(|e| (e.time, e.value)).collect::<Vec<_>>();
        let first = [lane(0, 0.25), ev(0, 0.5, ParamEventKind::Mod), lane(64, 0.3125), lane(128, 0.375)];
        assert_eq!(got(&first), [(0, 0.75), (64, 0.8125), (128, 0.875)]);
        let next = [lane(0, 0.375), lane(64, 0.25), ev(64, 0.25, ParamEventKind::Mod)];
        assert_eq!(got(&next), [(0, 0.875), (64, 0.5)]);
    }

    /// 変調の割り当てを消したら、読み込んだ state / automation / 窓の編集で決まった元の値へ 1 回だけ戻す。
    #[test]
    fn dropped_modulation_returns_to_the_base_value() {
        let mut p = fold_of(&[(1, 0.25), (2, 0.5)]);
        let hold = GestureHold::default();
        let wobble = [1, 2].map(|id| TimedParamEvent::global(0, id, 0.25, ParamEventKind::Mod));
        let got = |events: &[TimedParamEvent]| events.iter().map(|e| (e.time, e.param_id, e.value)).collect::<Vec<_>>();
        assert_eq!(got(p.fold(&[], &wobble, &hold)), [(0, 1, 0.5), (0, 2, 0.75)]);
        assert_eq!(got(p.fold(&[], &wobble[1..], &hold)), [(0, 1, 0.25), (0, 2, 0.75)], "外れた方だけ戻す");
        assert_eq!(got(p.fold(&[(2, 0.125)], &[], &hold)), [(0, 2, 0.125)], "手で動かした値を保つ");
        assert!(p.fold(&[], &[], &hold).is_empty());
    }

    #[test]
    fn set_changes_groups_by_param_id_in_order() {
        let changes = Vst3InParamChanges::new();
        // 2 distinct params, param 10 appears twice (ascending offsets).
        let overflow = changes.set_changes(&[
            ev(0, 10, 0.5),
            ev(5, 20, 0.3),
            ev(10, 10, 0.7),
        ]);
        assert!(!overflow);
        assert_eq!(unsafe { *changes.used.get() }, 2);

        // queue 0 → param 10 with 2 points in push order.
        assert_eq!(changes.queues[0].id_value(), 10);
        let p0 = unsafe { &*changes.queues[0].points.get() };
        assert_eq!(p0.as_slice(), &[(0, 0.5), (10, 0.7)]);

        // queue 1 → param 20 with 1 point.
        assert_eq!(changes.queues[1].id_value(), 20);
        let p1 = unsafe { &*changes.queues[1].points.get() };
        assert_eq!(p1.as_slice(), &[(5, 0.3)]);

        assert_eq!(unsafe { changes.getParameterCount() }, 2);
    }

    #[test]
    fn set_changes_reuses_pool_and_clears_between_calls() {
        let changes = Vst3InParamChanges::new();
        changes.set_changes(&[ev(0, 1, 0.1), ev(1, 2, 0.2), ev(2, 3, 0.3)]);
        assert_eq!(unsafe { *changes.used.get() }, 3);
        // 2nd call with fewer params must reset used + reuse queue 0 cleanly.
        let overflow = changes.set_changes(&[ev(0, 7, 0.9)]);
        assert!(!overflow);
        assert_eq!(unsafe { *changes.used.get() }, 1);
        assert_eq!(changes.queues[0].id_value(), 7);
        let p = unsafe { &*changes.queues[0].points.get() };
        assert_eq!(p.as_slice(), &[(0, 0.9)]);
    }

    #[test]
    fn set_changes_overflow_drops_excess_params() {
        let changes = Vst3InParamChanges::new();
        // MAX_PARAM_QUEUES + 5 distinct params → overflow true, used capped.
        let events: Vec<TimedParamEvent> = (0..(MAX_PARAM_QUEUES as u32 + 5))
            .map(|i| ev(0, i, 0.0))
            .collect();
        let overflow = changes.set_changes(&events);
        assert!(overflow);
        assert_eq!(unsafe { *changes.used.get() }, MAX_PARAM_QUEUES);
    }
}
