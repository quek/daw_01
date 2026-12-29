//! plugin-main thread の周回: 命令 → plugin 発の要求 → エディタ窓の poll → OS の待ち、を 1 本の loop で回す。

use std::sync::mpsc;

use common::protocol::{AudioSession, PluginCommand, PluginEvent};
use tokio::sync::mpsc as tmpsc;

use crate::host_notify::{HostNotify, NotifySender};
use crate::os_loop::{self, wait_and_dispatch};
use crate::plugin_thread::MainLoopExit;
use crate::shell_link::{CatchUp, ShellLink};
use crate::{HostMsg, PluginHost, editor_keys, editor_window, loop_wake, main_watch, run_loop, wsl_quirks};

pub(crate) fn plugin_main_loop(
    session: AudioSession,
    cmd_rx: mpsc::Receiver<HostMsg>,
    evt_tx: tmpsc::UnboundedSender<PluginEvent>,
    inbox: loop_wake::Inbox,
    wake: loop_wake::Wake,
    mut shell: Option<ShellLink>,
    report: &mut dyn FnMut(MainLoopExit),
) -> MainLoopExit {
    // `--editor-shell nested`: :N の XWM が動くまで :N に触らない (GUI の open も LoadSong の読み込みも、この後の
    // 命令の処理で起きる。handshake は待たない)。
    if let Some(s) = &mut shell
        && let Err(reason) = s.wait_ready(Some(wake.clone()))
    {
        tracing::error!(%reason, "editor shell failed to become ready");
        return MainLoopExit::EditorShellLost;
    }
    // plugin 発の非同期 host 要求 (resize / close / restart / ...) を
    // callback → channel → この loop で直列化する。tokio unbounded sender
    // は `Send + Sync` (HostCallbacks の閉包要件)。
    let (notify_tx, mut notify_rx) = tmpsc::unbounded_channel::<HostNotify>();
    let notify_tx = NotifySender::new(notify_tx, wake);
    // r.md #36: エディタ窓で横取りしたキーの送り先。
    editor_keys::with_router(|r| r.set_event_sink(evt_tx.clone()));
    // プラグインの fd / タイマーの登録を受け付ける (`host` を畳んだ後に外れる — drop 順)。
    let run_loop = run_loop::enter();
    // プラグインの GL の GUI を閉じた後、終わるスレッドで落ちないように (`wsl_quirks` の module doc)。GUI を開く
    // 経路 (ここと `--editor-selftest`) だけ — 使い捨ての probe / scan は GUI を開かない。
    wsl_quirks::pin_wsl_d3d12();
    let _watching = main_watch::start(evt_tx.clone());
    let mut host = PluginHost::new(session, evt_tx, notify_tx);

    tracing::info!("plugin-main thread running");

    // plugin-main 自身の周期 timer (ARA の notify / 鍵盤の名前 / プラグインの idle)。要るときだけ回す。
    let mut timers = os_loop::HostTimers::new();

    // (r.md #61) 抜け方は 5 通り (cmd channel 切断 / `HostMsg::Shutdown` / worker の wedge /
    // editor shell の喪失 / session の compositor の喪失) あるが、**後始末は loop の直後 1 箇所**に集約する。
    let exit_reason = 'main: loop {
        // 命令より前に届いていた知らせ (焼き込みの最後の block で頼まれた作り直しなど) を、先に受け取っておく。
        host.take_notifies(&mut notify_rx);
        loop {
            let msg = match cmd_rx.try_recv() {
                Ok(m) => m,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'main "cmd channel disconnected",
            };
            match msg {
                HostMsg::Shutdown => break 'main "Shutdown",
                HostMsg::Cmd(cmd) => {
                    let _call = main_watch::calling(main_watch::device_of(&cmd));
                    host.handle_command(cmd);
                }
            }
            if host.bake_released.is_some() {
                host.take_all_notifies(&mut notify_rx);
                host.finish_bake_release();
            }
            if !host.wedged.is_empty() {
                break 'main WEDGED_REASON;
            }
        }

        // plugin 発の非同期要求 (resize / close / show / restart /
        // main-thread callback / latency / rescan) を drain。
        host.take_notifies(&mut notify_rx);
        host.run_due_restarts(std::time::Instant::now());
        host.run_due_rescans(std::time::Instant::now());

        if let Some(s) = &mut shell
            && let Some(lost) = s.poll()
        {
            tracing::error!(reason = %lost.reason, session = lost.session, "editor shell lost");
            break 'main if lost.session { SESSION_LOST_REASON } else { EDITOR_SHELL_LOST_REASON };
        }
        if let Some(s) = &mut shell
            && let Some(pressed) = s.take_pointer_change()
        {
            crate::user_edit::note_pressed_window(pressed);
            host.emit(PluginEvent::EditorPointer { down: pressed.is_some() });
        }
        if let Some(s) = &mut shell
            && let Some(turn) = s.take_catch_up()
        {
            if matches!(turn, CatchUp::Draw(_)) {
                // 値を渡してから、描かせる。値の知らせ → 再描画の予約 → 描画と、自分宛ての event で段を踏む分だけ回す。
                host.idle_plugins();
                for _ in 0..3 {
                    os_loop::pump_pending_messages();
                }
            }
            turn.done();
        }

        // editor 窓の ✕ (close flag) を poll。
        host.poll_editor_close_requests();

        // r.md #65: 窓の位置 / サイズが確定した分を daw_gui へ (次回 open で復元)。
        host.poll_editor_geometry();

        // r.md #49: エディタ窓の activation 変化を daw_gui へ報告する。close の
        // poll より後に置く — 最後のエディタを閉じた周回で `close_slot_gui` が
        // 非アクティブを強制するので、同じ周回でそれを送り出せる。
        if let Some(active) = editor_window::take_activation_change() {
            host.emit(PluginEvent::HostWindowsActive(active));
        }

        timers.sync(&host);

        wait_and_dispatch(&mut host, &inbox, &mut timers);
    };

    timers.stop_all();
    if exit_reason == SESSION_LOST_REASON {
        report(MainLoopExit::SessionLost);
        answer_state_requests(&mut host, &cmd_rx);
    }
    if matches!(exit_reason, WEDGED_REASON | EDITOR_SHELL_LOST_REASON | SESSION_LOST_REASON) {
        // ほかの plugin を畳まずに抜ける: 固まったスレッドが握っているロックを teardown が待つと (同じ DSO の
        // 別 instance など)、ここから戻れず、プロセスが終わらない。すぐ `terminate_wedged` に渡す。
        tracing::error!(reason = exit_reason, "plugin-main thread exiting without teardown");
        std::mem::forget(host);
        // 登録簿に残った VST3 の handler も `release` しない (プラグインのコードへ入らない — 同じ理由)。
        run_loop.leak();
        return match exit_reason {
            WEDGED_REASON => MainLoopExit::Wedged,
            SESSION_LOST_REASON => MainLoopExit::SessionLost,
            _ => MainLoopExit::EditorShellLost,
        };
    }
    let wedged = host.shutdown();
    if wedged {
        // 上の固まりと同じ理由。
        run_loop.leak();
    }
    // エディタ (X の窓) を全部畳んだ後で、私設の Xwayland ごと止める。
    if let Some(s) = shell {
        s.shutdown();
    }
    tracing::info!(reason = exit_reason, wedged, "plugin-main thread exiting");
    if wedged { MainLoopExit::Wedged } else { MainLoopExit::Normal }
}

impl PluginHost {
    /// いま積まれている要求を処理する。処理の中で plugin がまた頼んだ分は次の周に回す (積むと待ちが起きる —
    /// [`NotifySender::send`])。空になるまで回すと、頼み続ける plugin 1 つで周回が止まる。
    fn take_notifies(&mut self, rx: &mut tmpsc::UnboundedReceiver<HostNotify>) {
        for _ in 0..rx.len() {
            let Ok(n) = rx.try_recv() else { break };
            self.handle_notify(n);
        }
        self.run_owed(std::time::Instant::now(), true);
    }

    /// 頼まれた `on_main_thread()` の中でまた頼んだ分まで処理する。頼み続ける plugin があるので、[`Self::MAX_CHAIN`] 段まで。
    pub(crate) fn take_all_notifies(&mut self, rx: &mut tmpsc::UnboundedReceiver<HostNotify>) {
        for _ in 0..Self::MAX_CHAIN {
            self.take_notifies(rx);
            self.run_owed(std::time::Instant::now(), false);
            if rx.is_empty() {
                break;
            }
        }
    }

    const MAX_CHAIN: usize = 16;
}

/// [`plugin_main_loop`] が「worker が plugin の `process()` から戻らない」で抜けるときの理由。
const WEDGED_REASON: &str = "worker wedged in plugin process()";

/// [`plugin_main_loop`] が「入れ子の compositor が終わった」で抜けるときの理由 (wedge と同じく畳まずに抜ける:
/// プラグインの X の接続は既に切れている)。
const EDITOR_SHELL_LOST_REASON: &str = "editor shell lost";

/// [`plugin_main_loop`] が「session の compositor が終わった」で抜けるときの理由 (同じく畳まない)。
const SESSION_LOST_REASON: &str = "session compositor lost";

/// session の compositor を失った後: daw_gui が未保存の曲の控えに入れる plugin の state だけを返す。プロセスは
/// `startup::run` が、daw_gui が終わる (pipe が切れる) か上限が来たときに終える (ここへ戻らなくてよい)。
///
/// ほかの命令は捨て、窓の event もプラグインの fd / タイマーも回さない — 画面はもう無く、触らせても固まる機会が増えるだけ。
fn answer_state_requests(host: &mut PluginHost, cmd_rx: &mpsc::Receiver<HostMsg>) {
    loop {
        let waiting = main_watch::asleep();
        let Ok(HostMsg::Cmd(cmd)) = cmd_rx.recv() else { return };
        drop(waiting);
        if matches!(cmd, PluginCommand::RequestAllStates { .. }) {
            host.handle_command(cmd);
        }
    }
}

