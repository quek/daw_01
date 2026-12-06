//! plugin-main スレッドの OS の待ちと、OS のメッセージ / イベントの配り方。
//!
//! - Windows: スレッドの message queue (`GetMessageW`) で待ち、窓のメッセージを配る。キャプション / サイズ枠の
//!   ドラッグ中は `DefWindowProc` の modal ループに入るので、その間も周期処理を回す口 ([`pump_host_during_modal_loop`])。
//! - Linux: 命令の起こし (eventfd)・エディタ窓の X11 の接続・プラグインが登録した fd (`crate::run_loop`) を
//!   `poll(2)` で待ち、タイマーの期限でも起きる ([`pump_os_linux`])。
//!
//! 命令の queue は呼び側 (`crate::plugin_main_loop`) が loop の頭で見る。

#[cfg(target_os = "linux")]
use std::time::Instant;

#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

#[cfg(windows)]
use crate::WM_COMMAND_WAKE;
use crate::{PluginHost, loop_wake, thread_timer};
#[cfg(target_os = "linux")]
use crate::{editor_window, run_loop};

// --- modal move/size ループ中の pump (Windows) -----------------------------
//
// キャプション / サイズ枠をドラッグしている間、plugin-main は `DefWindowProc` の
// 内側の modal ループにいて、外側の `GetMessageW` ループは回らない
// (MSDN WM_ENTERSIZEMOVE: *"The operation is complete when DefWindowProc returns."*)。
// エディタ窓の WNDPROC が `WM_TIMER` から [`pump_host_during_modal_loop`] を呼び、
// **再入して安全な周期処理だけ** ([`PluginHost::pump_modal`]) を回す。

#[cfg(windows)]
thread_local! {
    /// `DispatchMessageW` を呼ぶ **直前にだけ**立てる `PluginHost` への借用口。
    /// その瞬間、呼び出し側フレームには `host` への Rust 参照が 1 つも生きていない
    /// ので、WNDPROC から `&mut` を作っても aliasing しない。
    ///
    /// `pump_pending_messages()` (= `open_gui` が `&mut self` を握ったまま呼ぶ) の
    /// 側では **立てない**ので、そちらから WM_TIMER が来ても null で弾かれる。
    static MODAL_PUMP_HOST: std::cell::Cell<*mut PluginHost> =
        const { std::cell::Cell::new(std::ptr::null_mut()) };
    /// 入れ子の pump を禁止するガード (`pump_modal` の中で更に dispatch が起きても
    /// `&mut` は 1 本しか作らない)。
    static IN_MODAL_PUMP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`IN_MODAL_PUMP`] を **Drop で必ず**降ろすためのガード。
///
/// 素の `set(true) ... set(false)` だと、`pump_modal` が呼ぶ ARA プラグインの
/// コードが unwind した瞬間にフラグが true に貼り付き、以後 modal ドラッグ中の
/// 周期処理が二度と回らなくなる (Melodyne の解析が窓ドラッグ後に永久停止する等)。
#[cfg(windows)]
struct ModalPumpGuard;

#[cfg(windows)]
impl Drop for ModalPumpGuard {
    fn drop(&mut self) {
        IN_MODAL_PUMP.set(false);
    }
}

/// エディタ窓の WNDPROC (modal move/size ループ中の `WM_TIMER`) から呼ぶ。
/// 借用口が立っていない / 既に pump 中なら何もしない。
#[cfg(windows)]
pub fn pump_host_during_modal_loop() {
    if IN_MODAL_PUMP.get() {
        return;
    }
    let ptr = MODAL_PUMP_HOST.get();
    if ptr.is_null() {
        return;
    }
    IN_MODAL_PUMP.set(true);
    let _guard = ModalPumpGuard;
    // SAFETY: `ptr` は `plugin_main_loop` が `DispatchMessageW` の直前に自分の
    // `host` から作り、直後に null へ戻す。その区間で `host` への参照は 1 つも
    // 生きておらず、`IN_MODAL_PUMP` が再入も塞ぐので `&mut` は一意。
    unsafe { (*ptr).pump_modal() };
}

/// `DispatchMessageW` の呼び出しを [`MODAL_PUMP_HOST`] の設定で挟む。
/// 借用口は **この関数の中だけ**で有効。
#[cfg(windows)]
fn dispatch_with_modal_pump(host: &mut PluginHost, msg: &MSG) {
    MODAL_PUMP_HOST.set(std::ptr::from_mut(host));
    unsafe {
        let _ = TranslateMessage(msg);
        DispatchMessageW(msg);
    }
    MODAL_PUMP_HOST.set(std::ptr::null_mut());
}

/// [`wait_and_dispatch`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Waited {
    /// 何かが来た (命令の起こし / timer / 窓のメッセージ)。loop の頭で見直す。
    Woke,
    /// Windows: `WM_QUIT` (か `GetMessageW` のエラー)。
    #[cfg_attr(not(windows), allow(dead_code))]
    Quit,
}

/// plugin-main の 1 回の待ち: 何かが来るまで寝て、来た OS のメッセージ (timer / 窓) を配る。
/// 命令の queue は呼び側が loop の頭で見る。
#[cfg(windows)]
pub(crate) fn wait_and_dispatch(
    host: &mut PluginHost,
    _inbox: &loop_wake::Inbox,
    ara_timer: &mut thread_timer::ThreadTimer,
    key_names_timer: &mut thread_timer::ThreadTimer,
) -> Waited {
    unsafe {
        let mut msg = MSG::default();
        let ret = GetMessageW(&mut msg, Some(HWND(std::ptr::null_mut())), 0, 0);
        if ret.0 <= 0 {
            return Waited::Quit;
        }
        // r.md #36: エディタ窓のキー横取りはここではなく `editor_keys` の
        // `WH_GETMESSAGE` フック (= この `GetMessageW` の内側でも、 プラグインが自前で
        // 回す `PeekMessageW` の内側でも同じ判定)。 飲み込まれたものは `WM_NULL` に
        // なって降りてくるので、 ここで特別扱いする分岐は無い。
        if ara_timer.fired(&msg) {
            // (r.md #5 ARA2) Pump every ARA document's deferred analysis.
            host.notify_ara_model_updates();
        } else if key_names_timer.fired(&msg) {
            host.poll_key_names();
        } else if msg.message != WM_COMMAND_WAKE {
            // r.md #65: この dispatch の中でキャプション / サイズ枠のドラッグが
            // 始まると `DefWindowProc` の modal ループへ入って戻ってこない。
            // 借用口を立てて、WNDPROC の `WM_TIMER` から周期処理を回せるようにする。
            dispatch_with_modal_pump(host, &msg);
        }
    }
    Waited::Woke
}

/// plugin-main の 1 回の待ち (Linux): 何かが来るまで寝て、来たものを配る ([`pump_os_linux`])。期限の来た
/// plugin-main 自身の timer もここで回す。
#[cfg(target_os = "linux")]
pub(crate) fn wait_and_dispatch(
    host: &mut PluginHost,
    inbox: &loop_wake::Inbox,
    ara_timer: &mut thread_timer::ThreadTimer,
    key_names_timer: &mut thread_timer::ThreadTimer,
) -> Waited {
    let deadline = [ara_timer.deadline(), key_names_timer.deadline()].into_iter().flatten().min();
    pump_os_linux(Some(inbox), deadline);
    let now = Instant::now();
    if ara_timer.take_due(now) {
        // (r.md #5 ARA2) Pump every ARA document's deferred analysis.
        host.notify_ara_model_updates();
    }
    if key_names_timer.take_due(now) {
        host.poll_key_names();
    }
    Waited::Woke
}

/// Non-blocking drain of pending Win32 messages on the current thread. Used
/// between CLAP GUI calls that rely on a host message pump being present.
#[cfg(windows)]
pub(crate) fn pump_pending_messages() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_COMMAND_WAKE {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Linux: 待たずに 1 回、届いているものを配る (エディタ窓の X11 の event と、プラグインが登録した fd /
/// 期限の来たタイマー)。Windows の「message queue を空にする」に当たる。
#[cfg(target_os = "linux")]
pub(crate) fn pump_pending_messages() {
    pump_os_linux(None, Some(Instant::now()));
}

/// Linux の plugin-main の run loop の 1 周: 命令の起こし (`inbox` の eventfd)・エディタ窓の X11 の接続・
/// プラグインが登録した fd (`run_loop`) を `poll(2)` で待ち (最長 `deadline` まで。プラグインのタイマーと
/// エディタ窓の位置の確定の期限でも起きる)、来たものを配る。
#[cfg(target_os = "linux")]
fn pump_os_linux(inbox: Option<&loop_wake::Inbox>, deadline: Option<Instant>) {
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
    unsafe { libc::poll(fds.as_mut_ptr(), n, timeout_ms) };
    if let Some(inbox) = inbox
        && fds[0].revents & libc::POLLIN != 0
    {
        inbox.drain();
    }
    editor_window::dispatch_events();
    run_loop::dispatch(&fds[plugin_fds_from..], Instant::now());
}
