//! plugin 発の非同期 host 要求 ([`HostNotify`]) と、それを plugin-main へ積む口 ([`NotifySender`])。
//!
//! 要求はプラグインのどのスレッドからでも来る (CLAP の `request_callback` は thread-safe と定められ、audio thread
//! からも呼ばれる)。plugin-main は OS の待ち (`os_loop`) で眠っているので、積んだだけでは次に何かが起こすまで
//! 処理されない。積むたびに [`crate::loop_wake`] で起こす。

use std::time::Instant;

use common::protocol::DeviceAddr;
use tokio::sync::mpsc as tmpsc;

use crate::loop_wake::Wake;

/// plugin 発の非同期 host 要求 (callback → channel → plugin-main loop)。
/// v29: 全て load 時に capture した安定 device を運ぶ (旧 (track,index)
/// 値 capture は削除 / 並べ替え後に stale になり「別デバイスの GUI を
/// destroy / 別 plugin を reinit」する実バグだった)。
#[derive(Debug, Clone, Copy)]
pub(crate) enum HostNotify {
    Resize(DeviceAddr, u32, u32),
    Closed(DeviceAddr),
    Show(DeviceAddr, bool),
    /// plugin 発 restart。`Vst3(flags)` は RestartFlags、`Full` は CLAP
    /// `request_restart` (= 全 reinit)。時刻は頼まれた時。
    Restart(DeviceAddr, RestartKind, Instant),
    /// CLAP `request_callback` → `on_main_thread()` を 1 回呼ぶ。
    MainThreadCallback(DeviceAddr),
    /// CLAP `clap_host_latency.changed`。
    LatencyChanged(DeviceAddr),
    /// param の値か一覧が変わった (CLAP `clap_host_params.rescan`)。VST3 は `Restart` の flags で来る。
    ParamsRescan(DeviceAddr, Rescan),
    /// `process()` の出した param の値を、daw_gui へ送り切れなかった。
    ParamValuesLost(DeviceAddr),
    /// r.md #138: CLAP `clap_host_note_name.changed` / VST3 `notifyProgramListChange`。
    KeyNamesChanged(DeviceAddr),
}

/// param の何を聞き直すか。後の値は、前の値の分も含む。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rescan {
    Values,
    /// 名前・範囲・段の数と、値。
    List,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum RestartKind {
    Full,
    Vst3(i32),
}

/// [`HostNotify`] を plugin-main へ積み、起こす口 (closure ごとに起こし忘れないよう、積むのはここだけ)。
#[derive(Clone)]
pub(crate) struct NotifySender {
    tx: tmpsc::UnboundedSender<HostNotify>,
    wake: Wake,
}

impl NotifySender {
    pub(crate) fn new(tx: tmpsc::UnboundedSender<HostNotify>, wake: Wake) -> Self {
        Self { tx, wake }
    }

    pub(crate) fn send(&self, n: HostNotify) {
        // 積めなかった = plugin-main はもう終わっているので、起こす相手がいない。
        if self.tx.send(n).is_ok() {
            self.wake.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use common::protocol::ProjectKey;

    use super::*;

    /// 別スレッドから積んだ要求で、眠っている plugin-main の待ち (`os_loop` が poll する eventfd) が起きる。
    /// 起こさないと、次に何かが起こすまで要求は処理されない (resize / restart / `on_main_thread` が遅れる)。
    #[test]
    fn host_notify_wakes_plugin_main() {
        let (wake, inbox) = crate::loop_wake::pair().expect("loop_wake");
        let (tx, mut rx) = tmpsc::unbounded_channel();
        let notify = NotifySender::new(tx, wake);
        let device = DeviceAddr::new(ProjectKey(1), 9);
        std::thread::spawn(move || notify.send(HostNotify::LatencyChanged(device))).join().expect("sender thread");

        let mut pfd = libc::pollfd { fd: inbox.fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: 長さ 1 の pollfd、待つのは 1 秒まで。
        let ready = unsafe { libc::poll(&raw mut pfd, 1, 1000) };
        assert_eq!(ready, 1, "the plugin-main wait must wake up");
        assert!(matches!(rx.try_recv(), Ok(HostNotify::LatencyChanged(d)) if d == device));
    }
}
