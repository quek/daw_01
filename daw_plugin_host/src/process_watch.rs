//! `process()` から戻らない plugin を見分ける。
//!
//! 固まった `process()` はロックを握っていることがあり、同じロックを取る main thread の呼び出し (タイマー・`on_main_thread()`・
//! 設定の保存など) へ入ると、plugin-main ごと止まる。worker が `process()` に入った時刻を残し、plugin-main はこちらから呼ぶ
//! 前にそれを見て、中に居れば出てくるまで待たせる ([`ProcessWatch::reach`])。長さで見切ってから止めるのでは、見切るまでの間に
//! 来たタイマー 1 つで止まる。
//!
//! 引き換えに、再生中の `process()` の中で main thread の仕事 (`on_main_thread()` やタイマー) の終わりを待つ plugin は、待ち合った
//! まま固まる (書き出しの間だけは [`GIVEN_UP`] まで配る)。音を作るスレッドで main thread を待つのは規格の外で、見つかっていない。

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use common::protocol::DeviceAddr;

/// 待たせている間に次の block へ進んだ plugin には、中に居ても、入ってからこれだけの間は呼ぶ (負荷が高く、ほぼ入ったままの
/// plugin を待たせ続けない)。
const FRESH: Duration = Duration::from_millis(1);
/// daw_audio が待つのを諦める長さ。ここまで戻らなければ、もう鳴っていない。
const GIVEN_UP: Duration = Duration::from_millis(common::plugin_ref::DISPATCH_TIMEOUT_MS as u64);
/// [`ProcessWatch::settle`] が、block の終わりを待つ長さ。重いだけの plugin の block より長く取る。
const PATIENCE: Duration = Duration::from_millis(100);
/// 出てきたかを見る間隔。入ったままの長さに合わせて延ばす。
const RECHECK_MIN: Duration = Duration::from_millis(1);
const RECHECK_MAX: Duration = Duration::from_millis(50);

thread_local! {
    static RENDERING: Cell<bool> = const { Cell::new(false) };
}

/// 書き出し・焼き込みの最中か。plugin-main が呼ぶ。
pub(crate) fn set_rendering(rendering: bool) {
    RENDERING.set(rendering);
}

/// 1 つの instance の `process()` の出入り。
pub struct ProcessWatch {
    epoch: Instant,
    /// `process()` に入った時刻 (`epoch` からの µs + 1)。0 = 中に居ない。
    entered: AtomicU64,
    /// 待たせ始めたときの `entered`。plugin-main だけが触る。
    held: AtomicU64,
    /// 戻らないまま手放した。
    abandoned: AtomicBool,
    /// 普通に畳んだ。worker の控えは、畳んだ後もしばらくこれを握っている。
    retired: AtomicBool,
    device: OnceLock<DeviceAddr>,
}

impl Default for ProcessWatch {
    fn default() -> Self {
        Self { epoch: Instant::now(), entered: AtomicU64::new(0), held: AtomicU64::new(0), abandoned: AtomicBool::new(false), retired: AtomicBool::new(false), device: OnceLock::new() }
    }
}

impl ProcessWatch {
    /// worker が、この instance のコードに入る直前に呼ぶ (RT)。
    pub fn enter(&self) {
        let now = u64::try_from(self.epoch.elapsed().as_micros()).unwrap_or(u64::MAX - 1);
        self.entered.store(now + 1, Ordering::Release);
    }

    /// 戻ってきた直後に呼ぶ (RT)。
    pub fn leave(&self) {
        self.entered.store(0, Ordering::Release);
    }

    /// `at` ([`Self::entered`]) に入ってからの長さ。
    fn since(&self, at: u64) -> Duration {
        self.epoch.elapsed().saturating_sub(Duration::from_micros(at - 1))
    }

    /// いま plugin のコードに入ってよいか。
    pub fn reach(&self) -> Reach {
        if self.abandoned.load(Ordering::Acquire) {
            return Reach::Gone;
        }
        let at = self.entered.load(Ordering::Acquire);
        if at == 0 {
            self.held.store(0, Ordering::Relaxed);
            return Reach::Open;
        }
        let inside = self.since(at);
        let open = if RENDERING.get() {
            // `process()` の中で main thread の仕事を待つ plugin を、こちらが止めてしまわないように。
            inside < GIVEN_UP
        } else {
            let held = self.held.load(Ordering::Relaxed);
            if held == 0 {
                self.held.store(at, Ordering::Relaxed);
            }
            held != 0 && held != at && inside < FRESH
        };
        if open { Reach::Open } else { Reach::Held((inside / 2).clamp(RECHECK_MIN, RECHECK_MAX)) }
    }

    /// 待っても短い仕事のために、いま処理している block が終わるのを待つ。`false` = 終わらないので、この回は飛ばす。固まった plugin で
    /// 待つのは最初の 1 回だけ。
    pub fn settle(&self) -> bool {
        self.wait_for_block(PATIENCE)
    }

    /// 設定を聞くために待つ。`false` = daw_audio も諦める長さまで戻らない。
    pub fn settle_or_give_up(&self) -> bool {
        self.wait_for_block(GIVEN_UP)
    }

    fn wait_for_block(&self, limit: Duration) -> bool {
        if self.abandoned.load(Ordering::Acquire) {
            return false;
        }
        let at = self.entered.load(Ordering::Acquire);
        if at != 0 && RENDERING.get() {
            // 待つと、main thread の仕事を待つ `process()` と待ち合ってしまう ([`Self::reach`])。
            return self.since(at) < GIVEN_UP;
        }
        while at != 0 && self.entered.load(Ordering::Acquire) == at {
            if self.since(at) >= limit {
                return false;
            }
            std::thread::sleep(RECHECK_MIN);
        }
        true
    }

    /// 載せた先。
    pub fn belongs_to(&self, device: DeviceAddr) {
        let _ = self.device.set(device);
    }

    pub fn abandon(&self) {
        self.abandoned.store(true, Ordering::Release);
    }

    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }
}

/// [`ProcessWatch::reach`] の答え。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    Open,
    /// `process()` から戻るまで呼ばない。中身 = 次に見るまでの間。
    Held(Duration),
    /// 戻らないまま手放した物しか居ない。
    Gone,
}

/// 1 つ以上の instance が分け合う呼び出し先 (instance の context、VST3 の DSO の context と frame) へ、いま入ってよいか。
/// 呼んでよい instance が 1 つでも居れば呼ぶ: 分け合う相手には、どの instance の仕事かが見えない。
#[derive(Clone, Default)]
pub struct Gate(Arc<Mutex<Vec<Weak<ProcessWatch>>>>);

impl Gate {
    pub fn of(watch: &Arc<ProcessWatch>) -> Self {
        let gate = Self::default();
        gate.join(watch);
        gate
    }

    /// 普通に畳んだ instance は数えなくなる。手放した instance は残る (record を drop しない)。
    pub fn join(&self, watch: &Arc<ProcessWatch>) {
        let mut watches = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        watches.retain(|w| w.strong_count() > 0);
        watches.push(Arc::downgrade(watch));
    }

    /// 呼び出し先の持ち主。分け合っているときは、`process()` の中に居る物 (戻らなくなるなら、それを待つ所)。
    pub fn owner(&self) -> Option<DeviceAddr> {
        let watches = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let live = watches.iter().filter_map(Weak::upgrade).filter(|w| !w.retired.load(Ordering::Acquire));
        let owner = live.max_by_key(|w| w.entered.load(Ordering::Acquire) != 0)?;
        owner.device.get().copied()
    }

    pub fn reach(&self) -> Reach {
        let watches = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        watches.iter().filter_map(Weak::upgrade).filter(|w| !w.retired.load(Ordering::Acquire)).map(|w| w.reach()).min().unwrap_or(Reach::Open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_that_does_not_come_out_is_waited_for_only_once() {
        let watch = ProcessWatch::default();
        assert!(watch.settle());
        watch.enter();
        assert!(!watch.settle());
        let again = Instant::now();
        assert!(!watch.settle());
        assert!(again.elapsed() < PATIENCE / 2, "もう待たない");
        watch.leave();
        assert!(watch.settle());
    }

    #[test]
    fn a_busy_plugin_is_still_reached_in_its_next_block() {
        let watch = ProcessWatch::default();
        watch.enter();
        assert!(matches!(watch.reach(), Reach::Held(_)));
        watch.leave();
        // 次の block。出ていた間は見ていない。
        std::thread::sleep(Duration::from_millis(2));
        watch.enter();
        assert_eq!(watch.reach(), Reach::Open);
        std::thread::sleep(FRESH);
        assert!(matches!(watch.reach(), Reach::Held(_)));
    }

    #[test]
    fn while_rendering_a_plugin_waiting_for_the_main_thread_is_reached() {
        let watch = ProcessWatch::default();
        set_rendering(true);
        watch.enter();
        assert_eq!(watch.reach(), Reach::Open);
        assert!(watch.settle());
        set_rendering(false);
        assert!(matches!(watch.reach(), Reach::Held(_)));
    }

    #[test]
    fn a_gate_is_open_while_any_of_its_plugins_is() {
        let (a, b) = (Arc::new(ProcessWatch::default()), Arc::new(ProcessWatch::default()));
        let gate = Gate::of(&a);
        gate.join(&b);
        a.abandon();
        assert_eq!(gate.reach(), Reach::Open);
        b.enter();
        assert!(matches!(gate.reach(), Reach::Held(_)));
        b.retire();
        assert_eq!(gate.reach(), Reach::Gone, "畳んだ物は、握っている所が残っていても数えない");
    }
}
