//! plugin-main がプラグインの呼び出しから戻らないことを、別のスレッドから daw_gui へ知らせる。
//!
//! プラグインの main thread の仕事 (タイマー・設定の保存・窓など) は plugin-main 1 本で行うので、1 つが戻らないと全部が止まる。
//! 止まった本人は知らせられないので、いま何をしているかを共有の場所に書き ([`calling`] / [`asleep`])、見張りがそれを読む。
//! 起こし直すのはユーザーの意思 (`PluginEvent::PluginHostStuck`) — 戻ってくることもある。
//!
//! `process()` から戻らないのは別の話で、`crate::process_watch` が見る。

use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use common::protocol::{DeviceAddr, PLUGIN_STUCK_AFTER, PluginCommand, PluginEvent, ProjectKey, SlotState};
use tokio::sync::mpsc::UnboundedSender;

const POLL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Doing {
    /// OS の待ちで寝ている。
    Asleep,
    /// 仕事をしている。中身 = 呼んでいるプラグイン (分からなければ `None`)。
    Busy(Option<DeviceAddr>),
}

struct State {
    doing: Doing,
    /// `doing` に変わった時刻。
    since: Instant,
    collecting: Option<Collecting>,
}

/// 集めている途中の設定 (`PluginCommand::RequestAllStates`)。
struct Collecting {
    project: ProjectKey,
    request: u64,
    since: Instant,
    entries: Vec<SlotState>,
    /// 途中で送った数。
    sent: usize,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

thread_local! {
    /// 見張られているスレッド (plugin-main) だけが持つ。
    static WATCHED: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    WATCHED.with_borrow(|w| w.as_ref().map(|state| f(&mut lock(state))))
}

/// 落とすと見張りをやめる。
pub(crate) struct Watching;

impl Drop for Watching {
    fn drop(&mut self) {
        WATCHED.take();
    }
}

/// 呼んだスレッドを見張り始める。
pub(crate) fn start(events: UnboundedSender<PluginEvent>) -> Watching {
    let state = Arc::new(Mutex::new(State { doing: Doing::Busy(None), since: Instant::now(), collecting: None }));
    let watched = Arc::downgrade(&state);
    let spawned = std::thread::Builder::new().name("main-watch".into()).spawn(move || watch(&watched, &events));
    if let Err(e) = spawned {
        tracing::error!(error = ?e, "failed to start the plugin-main watch; a stuck plugin will not be reported");
    }
    WATCHED.set(Some(state));
    Watching
}

fn watch(state: &Weak<Mutex<State>>, events: &UnboundedSender<PluginEvent>) {
    // 知らせた仕事の始まり。
    let mut told = None;
    loop {
        std::thread::sleep(POLL);
        let Some(state) = state.upgrade() else { return };
        report(&mut lock(&state), &mut told, Instant::now(), events);
    }
}

fn report(state: &mut State, told: &mut Option<Instant>, now: Instant, events: &UnboundedSender<PluginEvent>) {
    let long = |since: Instant| now.saturating_duration_since(since) >= PLUGIN_STUCK_AFTER;
    // 送れないのは、プロセスが終わるときだけ。
    if let Some(c) = state.collecting.as_mut().filter(|c| long(c.since) && c.entries.len() > c.sent) {
        let entries = c.entries[c.sent..].to_vec();
        c.sent = c.entries.len();
        let _ = events.send(PluginEvent::PluginStatesSoFar { project: c.project, request: c.request, entries });
    }
    let stuck = match state.doing {
        Doing::Busy(device) if long(state.since) => Some((state.since, device)),
        _ => None,
    };
    if stuck.map(|(since, _)| since) == *told {
        return;
    }
    *told = stuck.map(|(since, _)| since);
    let event = match stuck {
        Some((_, device)) => {
            tracing::error!(?device, "plugin-main has not returned from a plugin call");
            PluginEvent::PluginHostStuck { device }
        }
        None => {
            tracing::warn!("plugin-main is responding again");
            PluginEvent::PluginHostBack
        }
    };
    let _ = events.send(event);
}

/// 落とすと、前にしていたことに戻る。
pub(crate) struct Mark {
    back_to: Option<Doing>,
}

impl Drop for Mark {
    fn drop(&mut self) {
        if let Some(doing) = self.back_to {
            with(|s| (s.doing, s.since) = (doing, Instant::now()));
        }
    }
}

fn mark(doing: Doing) -> Mark {
    let previous = with(|s| {
        let previous = std::mem::replace(&mut s.doing, doing);
        s.since = Instant::now();
        previous
    });
    Mark { back_to: previous }
}

/// 戻り値が生きている間、`device` のプラグインを呼んでいる (`None` = どれか分からない)。1 つ済むたびに、戻らない長さは数え直す。
#[must_use]
pub(crate) fn calling(device: Option<DeviceAddr>) -> Mark {
    let same = device.is_some() && with(|s| s.doing) == Some(Doing::Busy(device));
    if same { Mark { back_to: None } } else { mark(Doing::Busy(device)) }
}

/// 戻り値が生きている間、OS の待ちで寝ている。
#[must_use]
pub(crate) fn asleep() -> Mark {
    mark(Doing::Asleep)
}

/// 設定を集め始める。
pub(crate) fn begin_states(project: ProjectKey, request: u64) {
    with(|s| s.collecting = Some(Collecting { project, request, since: Instant::now(), entries: Vec::new(), sent: 0 }));
}

/// `entries` のうち、まだ見張りに渡していない分を渡す。遅いときに、ここまでの分だけでも届くように。
pub(crate) fn share_states(entries: &[SlotState]) {
    with(|s| {
        if let Some(c) = &mut s.collecting {
            c.entries.extend_from_slice(&entries[c.entries.len()..]);
        }
    });
}

/// 集め終えた。
pub(crate) fn end_states() {
    with(|s| s.collecting = None);
}

/// `cmd` が触るプラグイン。
pub(crate) fn device_of(cmd: &PluginCommand) -> Option<DeviceAddr> {
    use PluginCommand::*;
    match cmd {
        SetSlotPlugin { device, .. }
        | RemoveSlotPlugin { device }
        | RefreshKeyNames { device }
        | AskParamTexts { device, .. }
        | ReadParamText { device, .. }
        | OpenSlotGuiEmbedded { device, .. }
        | CloseSlotGui { device }
        | ResizeSlotGui { device, .. }
        | SetBuiltinPluginNoteMetadata { device, .. }
        | PrepareVocalSynth { device, .. }
        | SetupAraDocument { device, .. }
        | ClearAraDocument { device }
        | UpdateAraRegions { device, .. } => Some(*device),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    const A: DeviceAddr = DeviceAddr { project: ProjectKey(1), device_id: 5 };
    const B: DeviceAddr = DeviceAddr { project: ProjectKey(1), device_id: 6 };

    /// 見張りのスレッドの代わりに、時刻を進めて見る。
    struct Watcher {
        told: Option<Instant>,
        tx: UnboundedSender<PluginEvent>,
        rx: UnboundedReceiver<PluginEvent>,
    }

    impl Watcher {
        fn new() -> Self {
            WATCHED.set(Some(Arc::new(Mutex::new(State { doing: Doing::Busy(None), since: Instant::now(), collecting: None }))));
            let (tx, rx) = unbounded_channel();
            Self { told: None, tx, rx }
        }

        fn look(&mut self, later: Duration) -> Vec<PluginEvent> {
            with(|s| report(s, &mut self.told, Instant::now() + later, &self.tx));
            std::iter::from_fn(|| self.rx.try_recv().ok()).collect()
        }
    }

    #[test]
    fn a_call_that_does_not_return_is_told_once_with_its_plugin_and_taken_back() {
        let mut watcher = Watcher::new();
        {
            let _a = calling(Some(A));
            let _b = calling(Some(B));
            assert_eq!(watcher.look(PLUGIN_STUCK_AFTER / 2), []);
            assert_eq!(watcher.look(PLUGIN_STUCK_AFTER), [PluginEvent::PluginHostStuck { device: Some(B) }]);
            assert_eq!(watcher.look(PLUGIN_STUCK_AFTER * 2), []);
        }
        assert_eq!(watcher.look(Duration::ZERO), [PluginEvent::PluginHostBack]);
        let _asleep = asleep();
        assert_eq!(watcher.look(PLUGIN_STUCK_AFTER * 9), []);
    }

    #[test]
    fn a_call_inside_another_to_the_same_plugin_does_not_restart_the_clock() {
        let _watcher = Watcher::new();
        let _outer = calling(Some(A));
        let since = with(|s| s.since);
        std::thread::sleep(Duration::from_millis(1));
        drop(calling(Some(A)));
        assert_eq!(with(|s| s.since), since);
        drop(calling(Some(B)));
        assert_ne!(with(|s| s.since), since);
        assert_eq!(with(|s| s.doing), Some(Doing::Busy(Some(A))));
    }

    #[test]
    fn states_collected_so_far_are_sent_while_the_rest_is_slow() {
        let state = |device_id| SlotState {
            sound: 0,
            device_id,
            data: Some(vec![1]),
            controller_state: None,
            param_keys: vec![],
            ara_archive: None,
            error: None,
            unanswered: false,
            editor_touch: 0,
            window_edits: common::protocol::WindowEdits::Reported,
        };
        let mut watcher = Watcher::new();
        begin_states(ProjectKey(1), 7);
        let mut entries = vec![state(1), state(2)];
        share_states(&entries);
        let _asleep = asleep();
        let so_far = |entries: &[SlotState]| PluginEvent::PluginStatesSoFar { project: ProjectKey(1), request: 7, entries: entries.to_vec() };
        assert_eq!(watcher.look(Duration::ZERO), []);
        assert_eq!(watcher.look(PLUGIN_STUCK_AFTER), [so_far(&entries)]);
        entries.push(state(3));
        share_states(&entries);
        assert_eq!(watcher.look(PLUGIN_STUCK_AFTER), [so_far(&entries[2..])]);
        end_states();
        assert_eq!(watcher.look(PLUGIN_STUCK_AFTER), []);
    }
}
