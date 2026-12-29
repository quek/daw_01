//! plugin が頼む作り直し (CLAP `request_restart` / VST3 `restartComponent`)。
//!
//! 頼みは印だけ付け ([`Restarts::note`])、plugin-main の周回が 1 周に 1 回まとめて行う ([`PluginHost::run_due_restarts`])。
//! 作り直すたびにまた頼む plugin があるので、[`WINDOW`] に [`MAX_IN_WINDOW`] 回まで。超えた頼みは捨てずに、枠が空くまで
//! 待たせる: 最後の頼みを捨てると、その plugin の遅れの補正が途中の値のまま残る。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use common::protocol::{DeviceAddr, PluginEvent};

use crate::host_notify::{Rescan, RestartKind};
use crate::unprocessed_edits::block_taking_edits;
use crate::{InstanceRecord, PluginHost, clean_state};

const WINDOW: Duration = Duration::from_secs(10);
const MAX_IN_WINDOW: usize = 3;

/// 届いていない編集が [`EDITS_LIMIT`] の間に渡らなければ、待たずに聞く (いつまでも `process()` を頼み続ける plugin がある)。
const EDITS_LIMIT: Duration = Duration::from_secs(1);
/// 編集が渡ったかを見る間隔。
const EDITS_POLL: Duration = Duration::from_millis(5);
/// `process()` から抜けなかった plugin を見る間隔。
const STUCK_POLL: Duration = Duration::from_secs(1);

/// 遅れを聞き直す頼み。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ask {
    /// 聞くだけ。
    Only,
    /// 変わったと言うので、答えが前と同じなら [`Rebuild::ForLatency`]。
    Changed,
}

/// 止めて動かし直す頼み。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rebuild {
    /// 遅れが変わったと言うのに、答えが前と同じ: 動かし直してから聞く。新しい遅れは `setActive(true)` の後に返せばよい
    /// (`ivsteditcontroller.h` の `kLatencyChanged`)。
    ForLatency,
    /// plugin が作り直しを頼んだ。
    Asked,
    /// サイドチェインをつなぎ替えた。頼んだのは plugin ではないので、回数を数えない。
    Rewired,
}

/// 聞く・作り直す前に待つもの。`blocks` = 最後に見たときの `AudioHalf::blocks`。
#[derive(Debug, Clone, Copy)]
enum Wait {
    /// 窓での編集が、まだ発音側へ渡っていない (いま聞くと、編集の前の答えが返る)。`taking` = 編集を受け取った block が、
    /// まだ処理の途中だったときの `AudioHalf::blocks`。
    Edits { taking: Option<u64>, since: Instant },
    /// `process()` から抜けない。
    Stuck { blocks: u64 },
}

/// 1 つの plugin が頼んだ作り直しの帳簿。
pub(crate) struct Restarts {
    ask: Option<Ask>,
    rebuild: Option<Rebuild>,
    wait: Option<Wait>,
    /// 頼まれて作り直した時刻 (新しい方から [`MAX_IN_WINDOW`] 個)。
    done: VecDeque<Instant>,
    /// 最後に activate した間 (読み込み・作り直し・初期化・ARA の document の編集)。
    activated: (Instant, Instant),
    /// 遅れのために作り直しても、答えが変わらなかった時刻。
    futile: Option<Instant>,
}

impl Restarts {
    /// `started` に読み込みを始めて、いま載せた plugin。
    pub(crate) fn loaded_since(started: Instant) -> Self {
        let activated = (started, Instant::now());
        Self { ask: None, rebuild: None, wait: None, done: VecDeque::new(), activated, futile: None }
    }

    /// `started` から activate し直した。それまでの作り直しの頼みは、これで済んだ (遅れは、まだ聞いていなければ聞く)。
    pub(crate) fn activated_since(&mut self, started: Instant) {
        self.ask = self.ask.map(|_| Ask::Only);
        self.rebuild = None;
        self.wait = None;
        self.activated = (started, Instant::now());
    }

    /// 遅れを、いま聞いた。
    pub(crate) fn latency_asked(&mut self) {
        self.ask = None;
    }

    /// 窓での編集を、plugin-main が発音側へ渡した。
    pub(crate) fn edits_delivered(&mut self) {
        self.wait.take_if(|w| matches!(w, Wait::Edits { .. }));
    }

    fn is_wanted(&self) -> bool {
        self.ask.is_some() || self.rebuild.is_some()
    }

    /// 次に作り直してよい時刻 (`None` = いつでも)。
    fn free_at(&self) -> Option<Instant> {
        (self.done.len() == MAX_IN_WINDOW).then(|| self.done[0] + WINDOW)
    }

    fn is_free(&self, now: Instant) -> bool {
        self.free_at().is_none_or(|at| now >= at)
    }

    /// `at` に作り直しを頼まれた。最後の activate より前の頼みは、それで済んでいる。activate の間の頼みは、枠が空いて
    /// いなければ捨てる — 待たせると、activate のたびに頼む plugin を作り直し続ける。
    fn note_rebuild(&mut self, at: Instant, now: Instant) {
        let (from, to) = self.activated;
        if at < from {
            return;
        }
        if at <= to && !self.is_free(now) {
            tracing::warn!("plugin asks for a restart on every activation; ignored");
            return;
        }
        self.rebuild = self.rebuild.max(Some(Rebuild::Asked));
    }

    /// `at` に、遅れが変わったと知らされた。最後の activate が終わるまでの物と、作り直しても変わらなかったばかりの物なら、
    /// 聞き直すだけにする (Melda の製品は、動かし直すたびに知らせてくる)。
    fn note_latency(&mut self, at: Instant, now: Instant) {
        let futile = self.futile.is_some_and(|t| now < t + WINDOW);
        let ask = if at <= self.activated.1 || futile { Ask::Only } else { Ask::Changed };
        self.ask = self.ask.max(Some(ask));
    }

    /// まだ聞けない・作り直せないか。`pending` = 発音側へ渡っていない編集がある。
    fn must_wait(&mut self, pending: bool, blocks: u64, now: Instant) -> bool {
        if let Some(Wait::Stuck { blocks: seen }) = self.wait {
            if seen == blocks {
                return true;
            }
            self.wait = None;
        }
        let (since, taking) = match self.wait {
            Some(Wait::Edits { taking, since }) => (since, taking),
            _ => (now, None),
        };
        let taking = block_taking_edits(pending, blocks, taking);
        if !(pending || taking.is_some()) || now >= since + EDITS_LIMIT {
            self.wait = None;
            return false;
        }
        self.wait = Some(Wait::Edits { taking, since });
        true
    }
}

impl InstanceRecord {
    /// `started` から activate し直した。口は activate で数え直されるので、registry に戻す前 (worker が居ない間) に聞く。
    pub(crate) fn activated_since(&mut self, started: Instant) {
        self.restarts.activated_since(started);
        let ports = self.plugin.ports();
        self.ports_changed |= std::mem::replace(&mut self.ports, ports) != ports;
    }
}

impl PluginHost {
    pub(crate) fn note_restart(&mut self, device: DeviceAddr, kind: RestartKind, at: Instant, now: Instant) {
        use vst3::Steinberg::Vst::RestartFlags_ as Flags;
        if let RestartKind::Vst3(flags) = kind {
            if flags & Flags::kParamTitlesChanged != 0 {
                self.note_rescan(device, Rescan::List);
            } else if flags & Flags::kParamValuesChanged != 0 {
                self.note_rescan(device, Rescan::Values);
            }
        }
        let Some(rec) = self.instances.get_mut(&device) else { return };
        match kind {
            RestartKind::Full => rec.restarts.note_rebuild(at, now),
            RestartKind::Vst3(flags) if flags & (Flags::kReloadComponent | Flags::kIoChanged) != 0 => rec.restarts.note_rebuild(at, now),
            RestartKind::Vst3(flags) if flags & Flags::kLatencyChanged != 0 => rec.restarts.note_latency(at, now),
            RestartKind::Vst3(_) => {}
        }
    }

    /// つながっているサイドチェインの口が変わった ([`crate::plugin_instance::LoadedPlugin::set_wired_inputs`])。
    pub(crate) fn set_wired_inputs(&mut self, device: DeviceAddr, wired: u8) {
        let Some(rec) = self.instances.get_mut(&device) else { return };
        if rec.plugin.set_wired_inputs(wired) {
            rec.restarts.rebuild = Some(Rebuild::Rewired);
        } else {
            // 動かし直す前に、元のつなぎ方へ戻った。
            rec.restarts.rebuild.take_if(|r| *r == Rebuild::Rewired);
        }
    }

    fn wanted_restarts(&self) -> Vec<DeviceAddr> {
        self.instances.iter().filter(|(_, r)| r.restarts.is_wanted()).map(|(d, _)| *d).collect()
    }

    /// 頼まれた作り直しのうち、いま行ってよい物を行う。描いている間は行わない (途中で外すと、その音が抜ける)。
    pub(crate) fn run_due_restarts(&mut self, now: Instant) {
        if self.rendering {
            return;
        }
        for device in self.wanted_restarts() {
            let _call = crate::main_watch::calling(Some(device));
            let attached = self.is_attached(device);
            let Some(rec) = self.instances.get_mut(&device) else { continue };
            if !attached {
                // 初期化に失敗して外したまま。起こすのは再読込だけ。
                (rec.restarts.ask, rec.restarts.rebuild) = (None, None);
                continue;
            }
            let pending = rec.plugin.unprocessed_edits().is_some();
            if rec.restarts.must_wait(pending, rec.plugin.audio_half().blocks(), now) || self.rebuild_if_free(device, now) {
                continue;
            }
            // 作り直しは待っていても、plugin は active なので聞ける。
            let Some(rec) = self.instances.get_mut(&device) else { continue };
            let Some(ask) = rec.restarts.ask else { continue };
            let blocks = rec.plugin.audio_half().blocks();
            if !rec.plugin.audio_half().watch().settle() {
                rec.restarts.wait = Some(Wait::Stuck { blocks });
                continue;
            }
            let changed = self.requery_latency_and_emit(device);
            let Some(rec) = self.instances.get_mut(&device) else { continue };
            let rebuild = &mut rec.restarts.rebuild;
            if changed {
                rebuild.take_if(|r| *r == Rebuild::ForLatency);
            } else if ask == Ask::Changed {
                *rebuild = (*rebuild).max(Some(Rebuild::ForLatency));
                self.rebuild_if_free(device, now);
            }
        }
    }

    /// activate し直して registry に戻した plugin に、そのたびに聞き直すもの。
    pub(crate) fn ask_after_activation(&mut self, device: DeviceAddr) {
        if let Some(rec) = self.instances.get_mut(&device)
            && std::mem::take(&mut rec.ports_changed)
        {
            let ports = rec.ports;
            self.emit(PluginEvent::PluginPortsChanged { device, ports });
        }
        self.requery_latency_and_emit(device);
        self.refresh_param_values(device);
    }

    /// 頼まれた作り直しを、いま行えれば行う。戻り値 = 行ったか。
    fn rebuild_if_free(&mut self, device: DeviceAddr, now: Instant) -> bool {
        let Some(rec) = self.instances.get(&device) else { return false };
        let Some(why) = rec.restarts.rebuild else { return false };
        // activate すると、掴んでいる印が消える。遅れのためだけなら、離すまで待つ。
        if (why != Rebuild::Rewired && !rec.restarts.is_free(now)) || (why == Rebuild::ForLatency && rec.plugin.holds_param()) {
            return false;
        }
        let (before, blocks) = (rec.latency, rec.plugin.audio_half().blocks());
        let done = self.reactivate_attached(device);
        let Some(rec) = self.instances.get_mut(&device) else { return false };
        let Ok(alive) = done else {
            // 頼みは残し、処理が進んでからやり直す。
            rec.restarts.wait = Some(Wait::Stuck { blocks });
            return false;
        };
        if why != Rebuild::Rewired {
            if rec.restarts.done.len() == MAX_IN_WINDOW {
                rec.restarts.done.pop_front();
            }
            rec.restarts.done.push_back(now);
        }
        if alive {
            tracing::info!(?device, "plugin restart: reinitialised");
            rec.restarts.futile = (why == Rebuild::ForLatency && rec.latency == before).then_some(now);
        }
        true
    }

    /// 待たせている頼みを、次に見る時刻。
    pub(crate) fn next_restart(&self) -> Option<Instant> {
        if self.rendering {
            return None;
        }
        let next = |rec: &InstanceRecord| match rec.restarts.wait {
            Some(Wait::Edits { .. }) => Some(Instant::now() + EDITS_POLL),
            Some(Wait::Stuck { .. }) => Some(Instant::now() + STUCK_POLL),
            // 離した知らせで起きる。
            None if rec.restarts.rebuild == Some(Rebuild::Rewired) => Some(Instant::now()),
            None if rec.restarts.rebuild == Some(Rebuild::ForLatency) && rec.plugin.holds_param() => None,
            None => rec.restarts.free_at(),
        };
        self.instances.values().filter(|r| r.restarts.is_wanted()).filter_map(next).min()
    }

    /// 載っている plugin を worker から外して activate し直す。戻り値 = 載っているか (初期化し直しに失敗すると外れる。前から
    /// 外れているなら何もしない)。`Err` = `process()` から抜けないので、触っていない。
    pub(crate) fn reactivate_attached(&mut self, device: DeviceAddr) -> Result<bool, ()> {
        let Some(entry) = self.detach_and_quiesce(device)? else { return Ok(false) };
        let Some(rec) = self.instances.get_mut(&device) else { return Ok(false) };
        let started = Instant::now();
        if let Err(e) = clean_state::reactivate(&mut *rec.plugin, f64::from(self.session.sample_rate), self.session.max_frames) {
            // 失敗した plugin は republish しない (ゾンビ防止)。
            self.emit_lost(device, &e);
            return Ok(false);
        }
        rec.activated_since(started);
        self.republish(device, entry);
        self.ask_after_activation(device);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use common::protocol::ProjectKey;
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
