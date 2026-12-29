//! VST3 の窓でユーザーが動かした param を、画面側 (edit controller) から発音側の `process()` へ運ぶ (r.md #4)。VST3 は両者が
//! 別物で、間を運ぶのはホストの仕事 — 運ばないと、つまみの絵だけが動いて音が変わらない。逆向きは
//! [`crate::vst3_controller_feed`]。CLAP は UI と DSP が同じインスタンス、LV2 は制御ポートの写し (`lv2::audio::ControlShared`)
//! なので要らない。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::plugin_instance::HostCallbacks;
use crate::process_scaffold::GestureHold;
use crate::vst3_params::MAX_EDITS_PER_BUFFER;

/// 覚えられる param の種類。1 つの instance で触る種類としては十分に多い (1 つ 16 byte)。
const CAPACITY: usize = 8192;

/// 溜まった値を [`GuiParamEdits::take_into`] が渡し終えるのに要る block の数 (最初の 1 つは、編集の前に始まっていた block)。
pub const BLOCKS_TO_TAKE_ALL: u64 = CAPACITY.div_ceil(MAX_EDITS_PER_BUFFER) as u64 + 1;

/// 渡す値が無い枠 (NaN の 1 つなので、有限の値とは重ならない)。
const NONE: u64 = u64::MAX;

struct Slot {
    id: AtomicU32,
    value: AtomicU64,
}

/// 動かした param ごとに、最後の値だけを持つ表。`process()` が来ない間 (バイパス中) に何回動かしても、最後の値が残る。枠は
/// 最初に動かした順に埋まり、param が後から増えるプラグインでもそのまま入る。
///
/// 書くのは画面側 (UI のスレッド)、取り出すのは RT。取り出す側は確保もロックもしない。
pub struct GuiParamEdits {
    /// param id → 枠。書く側だけが見る。
    index: Mutex<HashMap<u32, usize>>,
    slots: Box<[Slot]>,
    /// 使っている枠の数。
    used: AtomicUsize,
    /// 取り出していない値がある。
    pending: AtomicBool,
    /// r.md #140: `beginEdit`〜`endEdit` の間の param。RT 側はこの間の変調を畳まない。
    pub gestures: GestureHold,
}

impl GuiParamEdits {
    pub fn new() -> Self {
        Self {
            index: Mutex::default(),
            slots: (0..CAPACITY).map(|_| Slot { id: AtomicU32::new(0), value: AtomicU64::new(NONE) }).collect(),
            used: AtomicUsize::new(0),
            pending: AtomicBool::new(false),
            gestures: GestureHold::default(),
        }
    }

    /// 次の `process()` で発音側へ渡す。有限でない値は捨てる。
    pub fn set(&self, param_id: u32, value: f64) {
        if !value.is_finite() {
            return;
        }
        let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        let next = index.len();
        let i = *index.entry(param_id).or_insert(next);
        let Some(slot) = self.slots.get(i) else {
            tracing::warn!(param_id, "VST3: too many distinct parameters edited in the plugin window; edit dropped");
            return;
        };
        slot.value.store(value.to_bits(), Ordering::Relaxed);
        if i == next {
            slot.id.store(param_id, Ordering::Relaxed);
            self.used.store(i + 1, Ordering::Release);
        }
        self.pending.store(true, Ordering::Release);
    }

    /// 取り出していない値があるか。
    pub fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// 残っている値を `out` の空きの分だけ移す (RT)。入らない分は残して、次の呼び出しで渡す。
    pub fn take_into(&self, out: &mut Vec<(u32, f64)>) {
        if !self.pending.swap(false, Ordering::Acquire) {
            return;
        }
        for slot in &self.slots[..self.used.load(Ordering::Acquire)] {
            if slot.value.load(Ordering::Relaxed) == NONE {
                continue;
            }
            if out.len() == out.capacity() {
                self.pending.store(true, Ordering::Release);
                return;
            }
            let bits = slot.value.swap(NONE, Ordering::Relaxed);
            out.push((slot.id.load(Ordering::Relaxed), f64::from_bits(bits)));
        }
    }

    /// まだ渡していない値を `current` (画面側の今の値) で置き換える。画面側がまとめて変わると (プリセットの切り替え)、溜まって
    /// いた値は古い。
    pub fn refresh(&self, current: impl Fn(u32) -> f64) {
        for slot in &self.slots[..self.used.load(Ordering::Acquire)] {
            let old = slot.value.load(Ordering::Relaxed);
            if old == NONE {
                continue;
            }
            let value = current(slot.id.load(Ordering::Relaxed));
            if value.is_finite() {
                // RT が先に取り出していたら、何も残さない。
                let _ = slot.value.compare_exchange(old, value.to_bits(), Ordering::Relaxed, Ordering::Relaxed);
            }
        }
    }

    /// まだ渡していない値を全部捨てる (設定を読み込んだ)。
    pub fn clear(&self) {
        // 値より先に降ろす: 並んで入った値を、印の無いまま残さない。
        self.pending.store(false, Ordering::Release);
        for slot in &self.slots[..self.used.load(Ordering::Acquire)] {
            slot.value.store(NONE, Ordering::Relaxed);
        }
    }

    /// 窓で値を動かした (`performEdit`)。(1) daw_gui の値の cache へ、(2) 次の `process()` で DSP へ、(3) 中身が変わった報告
    /// (r.md #160 — 値はプラグインの中にしか無い)。
    pub fn perform_edit(&self, callbacks: &HostCallbacks, param_id: u32, value: f64, what: &'static str) {
        (callbacks.on_param_value)(param_id, value);
        self.set(param_id, value);
        callbacks.report_user_change(what);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(edits: &GuiParamEdits, room: usize) -> Vec<(u32, f64)> {
        let mut out = Vec::with_capacity(room);
        edits.take_into(&mut out);
        out
    }

    /// `process()` が来ない間に何回動かしても、最後の値が 1 回だけ届く。
    #[test]
    fn the_last_of_many_edits_arrives_once() {
        let edits = GuiParamEdits::new();
        for i in 0..1000 {
            edits.set(7, f64::from(i) / 1000.0);
        }
        edits.set(3, 0.5);
        assert_eq!(take(&edits, 8), [(7, 0.999), (3, 0.5)]);
        assert_eq!(take(&edits, 8), []);
    }

    /// 1 回に入り切らない分は、捨てずに次から渡す。
    #[test]
    fn edits_that_do_not_fit_one_buffer_arrive_in_the_next_ones() {
        let edits = GuiParamEdits::new();
        (0..100).for_each(|id| edits.set(id, 0.25));
        let mut ids: Vec<u32> = (0..3).flat_map(|_| take(&edits, 40)).map(|(id, _)| id).collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..100).collect::<Vec<_>>());
    }

    /// 捨てた後は、編集を待っている plugin に見えない (設定の保存が、来ない編集を待たない)。
    #[test]
    fn nothing_waits_after_the_edits_are_cleared() {
        let edits = GuiParamEdits::new();
        edits.set(7, 0.5);
        edits.clear();
        assert!(!edits.has_pending());
        assert_eq!(take(&edits, 8), []);
    }
}
