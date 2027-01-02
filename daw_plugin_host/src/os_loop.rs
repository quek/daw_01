//! plugin-main スレッドの OS の待ちと、届いた event の配り方。
//!
//! 命令の起こし (eventfd)・エディタ窓の X11 の接続・プラグインが登録した fd (`crate::run_loop`) を `poll(2)` で待ち、
//! タイマーの期限でも起きる ([`pump_os`])。命令の queue は呼び側 (`crate::plugin_main_loop`) が loop の頭で見る。

use std::time::Instant;

use crate::{PluginHost, editor_window, loop_wake, main_watch, run_loop, thread_timer};

/// plugin-main 自身の周期 timer の一揃い。どれも要るときだけ回す ([`Self::sync`] — 止まっている timer は
/// plugin-main を起こさない)。
pub(crate) struct HostTimers {
    /// (r.md #5 ARA2) ARA の document の `notifyModelUpdates`。ARA の session が居る間。
    ara: thread_timer::ThreadTimer,
    /// r.md #138: 鍵盤の名前の取り直し。エディタ窓が開いている間。
    key_names: thread_timer::ThreadTimer,
    /// プラグインの周期の仕事 (`LoadedPlugin::idle`)。全 instance の最も速い要求 (`idle_rate`) の timer だけ回す。
    idle_fast: thread_timer::ThreadTimer,
    idle_slow: thread_timer::ThreadTimer,
}

impl HostTimers {
    /// [`crate::plugin_instance::IdleRate::Fast`] の周期。LV2 の UI の `idle()` (再描画と入力の処理) が描画に追従する間隔
    /// (jalv も画面の更新に合わせて回す)。
    pub(crate) const IDLE_FAST_MS: u32 = 16;
    /// [`crate::plugin_instance::IdleRate::Slow`] の周期。通知の無い値 (LV2 の latency ポート) の変化に気付くまでの遅れ。
    const IDLE_SLOW_MS: u32 = 250;

    pub(crate) fn new() -> Self {
        Self {
            ara: thread_timer::ThreadTimer::new(crate::ARA_NOTIFY_TIMER_MS),
            key_names: thread_timer::ThreadTimer::new(crate::key_names::POLL_MS),
            idle_fast: thread_timer::ThreadTimer::new(Self::IDLE_FAST_MS),
            idle_slow: thread_timer::ThreadTimer::new(Self::IDLE_SLOW_MS),
        }
    }

    /// host の今の状態に合わせて回す / 止める (loop の毎周回)。
    pub(crate) fn sync(&mut self, host: &PluginHost) {
        use crate::plugin_instance::IdleRate;
        self.ara.sync(host.has_any_ara_session());
        self.key_names.sync(host.has_open_editor());
        let rate = host.idle_rate();
        self.idle_fast.sync(rate == IdleRate::Fast);
        self.idle_slow.sync(rate == IdleRate::Slow);
    }

    pub(crate) fn stop_all(&mut self) {
        for t in [&mut self.ara, &mut self.key_names, &mut self.idle_fast, &mut self.idle_slow] {
            t.sync(false);
        }
    }
}

/// plugin-main の 1 回の待ち: 何かが来るまで寝て、来たものを配る ([`pump_os`])。期限の来た
/// plugin-main 自身の timer もここで回す。命令の queue は呼び側が loop の頭で見る。
pub(crate) fn wait_and_dispatch(host: &mut PluginHost, inbox: &loop_wake::Inbox, timers: &mut HostTimers) {
    let deadline = [&timers.ara, &timers.key_names, &timers.idle_fast, &timers.idle_slow]
        .into_iter()
        .filter_map(thread_timer::ThreadTimer::deadline)
        .chain(host.next_restart())
        .chain(host.next_owed())
        .chain(host.next_rescan())
        .min();
    pump_os(Some(inbox), deadline);
    let now = Instant::now();
    if timers.ara.take_due(now) {
        // (r.md #5 ARA2) Pump every ARA document's deferred analysis.
        host.owe_ara_updates();
    }
    if timers.key_names.take_due(now) {
        host.owe_key_names_of_open_editors();
    }
    // 両方が同じ周回に来ても 1 回 (どちらも「周期の仕事を 1 回」)。
    if timers.idle_fast.take_due(now) | timers.idle_slow.take_due(now) {
        host.owe_idle();
    }
    host.run_owed(now, true);
}

/// 待たずに 1 回、届いているものを配る (エディタ窓の X11 の event と、プラグインが登録した fd /
/// 期限の来たタイマー)。ホストの event loop が回っていることを当てにする GUI の呼び出しの
/// 合間に使う。
pub(crate) fn pump_pending_messages() {
    pump_os(None, Some(Instant::now()));
}

/// plugin-main の run loop の 1 周: 命令の起こし (`inbox` の eventfd)・エディタ窓の X11 の接続・
/// プラグインが登録した fd (`run_loop`) を `poll(2)` で待ち (最長 `deadline` まで。プラグインのタイマーと
/// エディタ窓の位置の確定の期限でも起きる)、来たものを配る。
pub(crate) fn pump_os(inbox: Option<&loop_wake::Inbox>, deadline: Option<Instant>) {
    // 接続に読み込み済みの event が残っていると fd は読めにならないので、寝る前に配る (残っていたら寝ない)。
    let had_pending = editor_window::dispatch_events();
    let mut fds = Vec::new();
    if let Some(inbox) = inbox {
        fds.push(libc::pollfd { fd: inbox.fd(), events: libc::POLLIN, revents: 0 });
    }
    if let Some(fd) = editor_window::poll_fd() {
        fds.push(libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
    }
    let plugin_fds_from = fds.len();
    run_loop::append_pollfds(&mut fds);
    let deadline = [deadline, run_loop::next_deadline(), editor_window::next_deadline()].into_iter().flatten().min();
    let timeout_ms = if had_pending {
        0
    } else {
        deadline.map_or(-1, |d| {
            let left = d.saturating_duration_since(Instant::now());
            // 端数を切り上げる (切り捨てると期限の手前で起きて空回りする)。
            i32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
        })
    };
    let n = libc::nfds_t::try_from(fds.len()).unwrap_or(0);
    // SAFETY: 長さ `n` の有効な pollfd 配列。EINTR は「何か来た」と同じく呼び側の loop の頭で見直す。
    unsafe {
        let _asleep = main_watch::asleep();
        libc::poll(fds.as_mut_ptr(), n, timeout_ms)
    };
    if let Some(inbox) = inbox
        && fds[0].revents & libc::POLLIN != 0
    {
        inbox.drain();
    }
    editor_window::dispatch_events();
    run_loop::dispatch(&fds[plugin_fds_from..], Instant::now());
}
