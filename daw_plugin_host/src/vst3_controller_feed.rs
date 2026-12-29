#![allow(unsafe_op_in_unsafe_fn)]

//! 発音側 (`process()`) から画面側 (`IEditController`) へ返す param の値。VST3 は両者が別物で、間を運ぶのはホストの仕事
//! (`gui_param_edits` の逆向き)。返さないと、automation で動く値もメーターもエディタの絵に出ない。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use com_scrape_types::Class;
use vst3::ComWrapper;
use vst3::Steinberg::Vst::{
    IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait, ParamID, ParamValue,
};
use vst3::Steinberg::{int32, kInvalidArgument, kResultOk, tresult};

use crate::process_scaffold::ParamMap;

/// 返す値が無い枠 (NaN の 1 つなので、有限の値とは重ならない)。
const NONE: u64 = u64::MAX;

/// param ごとに最後の値だけを持つ枠。溢れないので、書き出しのように発音側が速くても最新の値が残る。確保は作るときだけ。
pub struct ControllerFeed {
    index: ParamMap<usize>,
    slots: Vec<(u32, AtomicU64)>,
    pending: AtomicBool,
}

impl ControllerFeed {
    pub fn new(ids: impl Iterator<Item = u32>) -> Self {
        let slots: Vec<_> = ids.map(|id| (id, AtomicU64::new(NONE))).collect();
        let index = slots.iter().enumerate().map(|(i, slot)| (slot.0, i)).collect();
        Self { index, slots, pending: AtomicBool::new(false) }
    }

    /// 新しい並びの枠。まだ返していない値は引き継ぐ (`process()` の来ない間に作る)。
    pub fn refitted(&self, ids: impl Iterator<Item = u32>) -> Self {
        let next = Self::new(ids);
        for (id, slot) in &self.slots {
            let bits = slot.load(Ordering::Relaxed);
            if bits != NONE {
                next.set(*id, f64::from_bits(bits));
            }
        }
        next
    }

    /// RT 安全。知らない param と有限でない値は捨てる。
    pub fn set(&self, id: u32, value: f64) {
        if let Some(&i) = self.index.get(&id)
            && value.is_finite()
        {
            self.slots[i].1.store(value.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
            self.pending.store(true, Ordering::Release);
        }
    }

    /// 画面で動かした値の方が新しい: まだ返していない古い値を捨てる (RT 安全)。
    pub fn forget(&self, id: u32) {
        if let Some(&i) = self.index.get(&id) {
            self.slots[i].1.store(NONE, Ordering::Relaxed);
        }
    }

    /// 前回から変わった値を 1 回ずつ (plugin-main)。`held` の param の値は、次まで取っておく。
    pub fn drain(&self, held: impl Fn(u32) -> bool, mut f: impl FnMut(u32, f64)) {
        if !self.pending.swap(false, Ordering::Acquire) {
            return;
        }
        for (id, slot) in &self.slots {
            if slot.load(Ordering::Relaxed) != NONE && held(*id) {
                self.pending.store(true, Ordering::Release);
                continue;
            }
            let bits = slot.swap(NONE, Ordering::Relaxed);
            if bits != NONE {
                f(*id, f64::from_bits(bits));
            }
        }
    }
}

/// `ProcessData.outputParameterChanges`: プラグインが書いた値をそのまま [`ControllerFeed`] へ入れる。書く口は param ごとに
/// 作っておく (1 buffer に何個書かれても確保しない)。書かれた列は貯めないので、読み返しには空と答える。
pub struct Vst3OutParamChanges {
    feed: Arc<ControllerFeed>,
    queues: Vec<ComWrapper<OutQueue>>,
}

struct OutQueue {
    feed: Arc<ControllerFeed>,
    id: u32,
}

impl Vst3OutParamChanges {
    pub fn new(feed: Arc<ControllerFeed>) -> Self {
        let queue = |slot: &(u32, AtomicU64)| ComWrapper::new(OutQueue { feed: Arc::clone(&feed), id: slot.0 });
        Self { queues: feed.slots.iter().map(queue).collect(), feed }
    }
}

impl Class for Vst3OutParamChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for Vst3OutParamChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        0
    }

    unsafe fn getParameterData(&self, _index: int32) -> *mut IParamValueQueue {
        std::ptr::null_mut()
    }

    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut int32) -> *mut IParamValueQueue {
        let Some(&i) = id.as_ref().and_then(|id| self.feed.index.get(id)) else {
            return std::ptr::null_mut();
        };
        if let Some(index) = index.as_mut() {
            *index = i32::try_from(i).unwrap_or(i32::MAX);
        }
        // 借用ポインタを渡す: 本体は `queues` が持ち続ける (`Vst3InParamChanges::getParameterData` と同じ)。
        self.queues[i].to_com_ptr::<IParamValueQueue>().map_or(std::ptr::null_mut(), |p| p.as_ptr())
    }
}

impl Class for OutQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for OutQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }

    unsafe fn getPointCount(&self) -> int32 {
        0
    }

    unsafe fn getPoint(&self, _index: int32, _sample_offset: *mut int32, _value: *mut ParamValue) -> tresult {
        kInvalidArgument
    }

    unsafe fn addPoint(&self, _sample_offset: int32, value: ParamValue, index: *mut int32) -> tresult {
        self.feed.set(self.id, value);
        if let Some(index) = index.as_mut() {
            *index = 0;
        }
        kResultOk
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_output_reaches_the_controller_side_once() {
        let feed = Arc::new(ControllerFeed::new([7, 9].into_iter()));
        let out = ComWrapper::new(Vst3OutParamChanges::new(Arc::clone(&feed)));
        let changes = out.to_com_ptr::<IParameterChanges>().unwrap();
        let mut at = 0;
        unsafe {
            assert!(changes.addParameterData(&8, &mut at).is_null(), "知らない param");
            let queue = vst3::ComRef::from_raw(changes.addParameterData(&9, &mut at)).unwrap();
            for v in [0.25, 0.5] {
                assert_eq!(queue.addPoint(0, v, &mut at), kResultOk);
            }
        }
        feed.set(7, 0.75);
        feed.forget(7);
        let mut got = Vec::new();
        feed.drain(|id| id == 9, |id, v| got.push((id, v)));
        assert!(got.is_empty(), "掴んでいる間は渡さない: {got:?}");
        for _ in 0..2 {
            feed.drain(|_| false, |id, v| got.push((id, v)));
        }
        assert_eq!(got, [(9, 0.5)], "離した後に 1 回だけ");
    }
}
