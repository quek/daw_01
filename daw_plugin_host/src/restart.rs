//! plugin が頼む作り直し (CLAP `request_restart` / VST3 `restartComponent`)。
//!
//! 頼みは印だけ付け ([`Restarts::note`])、plugin-main の周回が 1 周に 1 回まとめて行う ([`PluginHost::run_due_restarts`])。
//! 作り直すたびにまた頼む plugin があるので、[`WINDOW`] に [`MAX_IN_WINDOW`] 回まで。超えた頼みは捨てずに、枠が空くまで
//! 待たせる: 最後の頼みを捨てると、その plugin の遅れの補正が途中の値のまま残る。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use common::protocol::DeviceAddr;

use crate::host_notify::RestartKind;
use crate::{PluginHost, clean_state};

const WINDOW: Duration = Duration::from_secs(10);
const MAX_IN_WINDOW: usize = 3;

/// 後の値ほど、前の値の分も含む。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Wanted {
    /// 遅れを聞き直す。
    Latency,
    /// 遅れを聞き直し、前と同じなら [`Self::LatencyByRebuild`]。
    ChangedLatency,
    /// 遅れが変わったと言うのに、答えが前と同じ: 止めて動かし直してから聞く。新しい遅れは `setActive(true)` の後に返せば
    /// よい (`ivsteditcontroller.h` の `kLatencyChanged`)。
    LatencyByRebuild,
    /// 止めて動かし直す。
    Rebuild,
}

/// 1 つの plugin が頼んだ作り直しの帳簿。
pub(crate) struct Restarts {
    wanted: Option<Wanted>,
    /// 頼まれて作り直した時刻 (新しい方から [`MAX_IN_WINDOW`] 個)。
    done: VecDeque<Instant>,
    /// 最後に activate した間 (読み込み・作り直し・初期化)。
    activated: (Instant, Instant),
    /// 遅れのために作り直しても、答えが変わらなかった時刻。
    futile: Option<Instant>,
}

impl Restarts {
    /// `started` に読み込みを始めて、いま載せた plugin。
    pub(crate) fn loaded_since(started: Instant) -> Self {
        Self { wanted: None, done: VecDeque::new(), activated: (started, Instant::now()), futile: None }
    }

    /// `started` から activate し直した。それまでの頼みは、これで済んだ。
    pub(crate) fn activated_since(&mut self, started: Instant) {
        self.wanted = None;
        self.activated = (started, Instant::now());
    }

    /// 次に作り直してよい時刻 (`None` = いつでも)。
    fn free_at(&self) -> Option<Instant> {
        (self.done.len() == MAX_IN_WINDOW).then(|| self.done[0] + WINDOW)
    }

    fn is_free(&self, now: Instant) -> bool {
        self.free_at().is_none_or(|at| now >= at)
    }

    /// `at` に頼まれた。activate の間の頼みは、枠が空いていなければ捨てる — 待たせると、activate のたびに頼む plugin を
    /// 作り直し続ける。遅れの知らせは、activate の間の物と、作り直しても変わらなかったばかりの物なら、聞き直すだけにする
    /// (Melda の製品は、動かし直すたびに知らせてくる)。
    fn note(&mut self, mut wanted: Wanted, at: Instant, now: Instant) {
        let (from, to) = self.activated;
        let while_activating = (from..=to).contains(&at);
        if wanted == Wanted::Rebuild && while_activating && !self.is_free(now) {
            tracing::warn!("plugin asks for a restart on every activation; ignored");
            return;
        }
        let futile = self.futile.is_some_and(|t| now < t + WINDOW);
        if wanted == Wanted::ChangedLatency && (while_activating || futile) {
            wanted = Wanted::Latency;
        }
        self.wanted = self.wanted.max(Some(wanted));
    }
}

impl PluginHost {
    pub(crate) fn note_restart(&mut self, device: DeviceAddr, kind: RestartKind, at: Instant, now: Instant) {
        use vst3::Steinberg::Vst::RestartFlags_ as Flags;
        let Some(rec) = self.instances.get_mut(&device) else { return };
        let wanted = match kind {
            RestartKind::Full => Wanted::Rebuild,
            RestartKind::Vst3(flags) if flags & (Flags::kReloadComponent | Flags::kIoChanged) != 0 => Wanted::Rebuild,
            RestartKind::Vst3(flags) if flags & Flags::kLatencyChanged != 0 => Wanted::ChangedLatency,
            RestartKind::Vst3(_) => return,
        };
        rec.restarts.note(wanted, at, now);
    }

    /// 頼まれた作り直しのうち、いま行ってよい物を行う。描いている間は行わない (途中で外すと、その音が抜ける)。
    pub(crate) fn run_due_restarts(&mut self, now: Instant) {
        if self.rendering {
            return;
        }
        let due: Vec<DeviceAddr> = self.instances.iter().filter(|(_, r)| r.restarts.wanted.is_some()).map(|(d, _)| *d).collect();
        for device in due {
            let Some(asked) = self.instances.get(&device).and_then(|r| r.restarts.wanted) else { continue };
            if asked >= Wanted::LatencyByRebuild {
                self.rebuild_if_free(device, now);
                continue;
            }
            // plugin は active のままなので聞ける。
            let changed = self.requery_latency_and_emit(device);
            let rebuilds = asked == Wanted::ChangedLatency && !changed;
            if let Some(rec) = self.instances.get_mut(&device) {
                rec.restarts.wanted = rebuilds.then_some(Wanted::LatencyByRebuild);
            }
            if rebuilds {
                self.rebuild_if_free(device, now);
            }
        }
    }

    /// 頼まれた作り直しを、枠が空いていれば行う。
    fn rebuild_if_free(&mut self, device: DeviceAddr, now: Instant) {
        let Some(rec) = self.instances.get_mut(&device).filter(|r| r.restarts.is_free(now)) else { return };
        let for_latency = rec.restarts.wanted.take() == Some(Wanted::LatencyByRebuild);
        let before = rec.latency;
        if rec.restarts.done.len() == MAX_IN_WINDOW {
            rec.restarts.done.pop_front();
        }
        rec.restarts.done.push_back(now);
        if !self.reactivate_attached(device) {
            return;
        }
        tracing::info!(?device, "plugin restart: reinitialised");
        if let Some(rec) = self.instances.get_mut(&device) {
            rec.restarts.futile = (for_latency && rec.latency == before).then_some(now);
        }
    }

    /// 待たせている作り直しの、いちばん早い時刻。
    pub(crate) fn next_restart(&self) -> Option<Instant> {
        if self.rendering {
            return None;
        }
        let waiting = self.instances.values().filter(|r| r.restarts.wanted.is_some());
        waiting.filter_map(|r| r.restarts.free_at()).min()
    }

    /// 載っている plugin を worker から外して activate し直す。registry に居ない (初期化し直しに失敗して外れたまま) なら対象外。
    pub(crate) fn reactivate_attached(&mut self, device: DeviceAddr) -> bool {
        let Ok(Some(entry)) = self.detach_and_quiesce(device) else { return false };
        let Some(rec) = self.instances.get_mut(&device) else { return false };
        let started = Instant::now();
        if let Err(e) = clean_state::reactivate(&mut *rec.plugin, f64::from(self.session.sample_rate), self.session.max_frames) {
            // 失敗した plugin は republish しない (ゾンビ防止)。
            self.emit_lost(device, &e);
            return false;
        }
        rec.restarts.activated_since(started);
        self.republish(device, entry);
        self.requery_latency_and_emit(device);
        true
    }
}

#[cfg(test)]
mod tests {
    use common::protocol::{PluginEvent, ProjectKey};
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::tests::{set_silence, test_host};

    fn restarted(events: &mut UnboundedReceiver<PluginEvent>) -> usize {
        let said = std::iter::from_fn(|| events.try_recv().ok());
        said.filter(|e| matches!(e, PluginEvent::PluginLatencyChanged { .. })).count()
    }

    /// 続けて頼んでも作り直しは [`WINDOW`] に [`MAX_IN_WINDOW`] 回までで、最後の頼みは枠が空いたときに 1 回だけ行う。
    #[test]
    fn the_last_restart_request_waits_for_the_window_instead_of_being_dropped() {
        let (mut host, mut events) = test_host();
        let a = DeviceAddr::new(ProjectKey(1), 7_831);
        set_silence(&mut host, a);
        restarted(&mut events);
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let mut done = Vec::new();
        for secs in 0..=30 {
            if secs < 5 {
                host.note_restart(a, RestartKind::Full, at(secs), at(secs));
            }
            host.run_due_restarts(at(secs));
            done.extend((0..restarted(&mut events)).map(|_| secs));
            assert_eq!(host.next_restart(), (3..10).contains(&secs).then(|| at(10)), "{secs} 秒: そのときに起きる");
        }
        assert_eq!(done, [0, 1, 2, 10]);
        host.shutdown();
    }

    /// activate のたびに頼む plugin を、作り直し続けない。
    #[test]
    fn a_plugin_that_asks_on_every_activation_stops_at_the_limit() {
        let (mut host, mut events) = test_host();
        let a = DeviceAddr::new(ProjectKey(1), 7_832);
        set_silence(&mut host, a);
        restarted(&mut events);
        let start = Instant::now();
        let mut done = 0;
        for secs in 0..30 {
            let now = start + Duration::from_secs(secs);
            // 最後に activate した間に頼んだ物が、いま届く。
            let asked = host.instances[&a].restarts.activated.0;
            host.note_restart(a, RestartKind::Full, asked, now);
            host.run_due_restarts(now);
            let ran = restarted(&mut events);
            done += ran;
            if ran == 0 {
                break;
            }
        }
        assert_eq!((done, host.next_restart()), (MAX_IN_WINDOW, None));
        host.shutdown();
    }
}
