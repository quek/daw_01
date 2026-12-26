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
use crate::process_scaffold::{GestureHold, ModLedger, ParamMap, fold_mod_offset};
use crate::vst3_controller_feed::ControllerFeed;

/// Max distinct parameters automated in a single buffer. Pre-allocated pool
/// size so `set_changes` never heap-allocates in the audio thread. Real
/// automation rarely touches more than a handful of params per buffer; excess
/// distinct params in one buffer are dropped (logged once via the caller).
const MAX_PARAM_QUEUES: usize = 64;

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

/// 変調を畳む基準値と、最後に変調が来た buffer の番号。
struct ParamBase {
    value: f64,
    mod_epoch: u64,
    /// 最後に絶対値を渡した buffer。
    value_epoch: u64,
}

/// VST3 には変調の口が無いので、変調 (正規化 offset) を基準値に畳んだ値の列にして渡す。確保は作るときと
/// [`Self::set_bases`] だけ。
pub struct ParamFold {
    /// param ごとの、変調を畳む前の値 (normalized)。知らない param は足さない (RT で確保しない)。
    bases: ParamMap<ParamBase>,
    mods: ModLedger,
    folded: Vec<TimedParamEvent>,
    /// 画面側へ返す値 (変調を畳む前)。
    feed: Arc<ControllerFeed>,
}

impl ParamFold {
    pub fn new(feed: Arc<ControllerFeed>) -> Self {
        use common::process_data::{MAX_PARAM_MODS, MAX_RT_EVENT_BUFFER};
        Self {
            bases: ParamMap::default(),
            mods: ModLedger::default(),
            // 届いた event + 窓の編集 + 外れた変調を戻す分 (`ModLedger` が覚える数まで)。
            folded: Vec::with_capacity(MAX_RT_EVENT_BUFFER + 64 + 2 * MAX_PARAM_MODS),
            feed,
        }
    }

    pub fn set_bases(&mut self, values: &[(u32, f64)]) {
        let base = |value: f64| ParamBase { value: value.clamp(0.0, 1.0), mod_epoch: 0, value_epoch: 0 };
        self.bases.extend(values.iter().map(|&(id, value)| (id, base(value))));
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
        let Self { bases, mods, folded, feed } = self;
        let value_at = |time, id, value| TimedParamEvent::global(time, id, value, ParamEventKind::Value);
        let epoch = mods.begin();
        folded.clear();
        for &(id, value) in edits {
            if let Some(base) = bases.get_mut(&id) {
                (base.value, base.value_epoch) = (value, epoch);
            }
            folded.push(value_at(0, id, value));
            feed.forget(id);
        }
        for ev in events {
            // r.md #117: VST3 にはノート単位の param 変調が無い (global だけ効く)。
            if ev.kind == ParamEventKind::Mod && ev.note_id >= 0 {
                continue;
            }
            let base = bases.get_mut(&ev.param_id);
            match ev.kind {
                // 基準値は **時刻順に 1 件ずつ**進める (buffer 末の値を全刻みに使わない)。
                ParamEventKind::Value => {
                    if let Some(base) = base {
                        (base.value, base.value_epoch) = (ev.value, epoch);
                    }
                    folded.push(*ev);
                    feed.set(ev.param_id, ev.value);
                }
                ParamEventKind::Mod => {
                    let base = base.map_or(0.0, |base| {
                        mods.mark(ev.param_id, &mut base.mod_epoch);
                        base.value
                    });
                    // r.md #140: ユーザーが窓で掴んでいる間は畳んだ値を書かない (手の値が届く)。
                    if !gestures.is_held(ev.param_id) {
                        folded.push(value_at(ev.time, ev.param_id, fold_mod_offset(base, ev.value, 0.0, 1.0)));
                    }
                }
            }
        }
        // 変調が来なくなった param を元の値に戻す (プラグインは最後に畳んだ値を持ち続ける)。この buffer で絶対値を渡した
        // param はもう戻っている。窓で掴まれていても同じ (基準値 = 手の値)。
        let sent = folded.len();
        mods.settle(|id, epoch| {
            let Some(base) = bases.get(&id) else { return false };
            let still = base.mod_epoch == epoch;
            if !still && base.value_epoch != epoch {
                folded.push(value_at(0, id, base.value));
            }
            still
        });
        // 1 回きりなので先頭に置く (`Vst3InParamChanges` は param の数が上限を超えると後ろを捨てる)。
        let released = folded.len() - sent;
        folded.rotate_right(released);
        folded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(time: u32, param_id: u32, value: f64) -> TimedParamEvent {
        TimedParamEvent::global(time, param_id, value, crate::plugin_instance::ParamEventKind::Value)
    }

    /// r.md #89: 変調は「その時刻までの」automation 値に畳む (buffer 末の値に畳むと、刻みごとに 2 つの値が交互に届く)。
    #[test]
    fn modulation_folds_over_the_automation_value_of_its_time() {
        let mut p = ParamFold::new(Arc::new(ControllerFeed::new(std::iter::empty())));
        p.set_bases(&[(1, 0.0)]);
        let ev = |time, value, kind| TimedParamEvent::global(time, 1, value, kind);
        let events = [
            ev(0, 0.25, ParamEventKind::Value),
            ev(0, 0.125, ParamEventKind::Mod),
            ev(512, 0.75, ParamEventKind::Value),
            ev(512, 0.125, ParamEventKind::Mod),
        ];
        let got: Vec<_> = p.fold(&[], &events, &GestureHold::default()).iter().map(|e| (e.time, e.value)).collect();
        assert_eq!(got, [(0, 0.25), (0, 0.375), (512, 0.75), (512, 0.875)]);
    }

    /// 変調の割り当てを消したら、読み込んだ state / automation / 窓の編集で決まった元の値へ 1 回だけ戻す。
    #[test]
    fn dropped_modulation_returns_to_the_base_value() {
        let mut p = ParamFold::new(Arc::new(ControllerFeed::new(std::iter::empty())));
        p.set_bases(&[(1, 0.25), (2, 0.5)]);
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
