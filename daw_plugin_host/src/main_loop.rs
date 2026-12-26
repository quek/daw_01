//! plugin-main thread の周回: 命令 → plugin 発の要求 → エディタ窓の poll → OS の待ち、を 1 本の loop で回す。

use std::sync::mpsc;

use common::protocol::{AudioSession, PluginEvent};
use tokio::sync::mpsc as tmpsc;

use crate::host_notify::{HostNotify, NotifySender};
use crate::os_loop::{self, Waited, wait_and_dispatch};
use crate::plugin_thread::MainLoopExit;
use crate::shell_link::{CatchUp, ShellLink};
use crate::{HostMsg, PluginHost, editor_keys, editor_window, loop_wake};
#[cfg(target_os = "linux")]
use crate::{run_loop, wsl_quirks};

pub(crate) fn plugin_main_loop(
    session: AudioSession,
    cmd_rx: mpsc::Receiver<HostMsg>,
    evt_tx: tmpsc::UnboundedSender<PluginEvent>,
    inbox: loop_wake::Inbox,
    wake: loop_wake::Wake,
    mut shell: Option<ShellLink>,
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
    // r.md #36: エディタ窓のキー横取り (`WH_GETMESSAGE` フック)。 このスレッドの
    // メッセージ取り出し全部 (下の `GetMessageW` もプラグイン自前の `PeekMessageW` も) に
    // 効く。 `host` より前に束縛して、 `host.shutdown()` の後に外れる (drop 順)。
    let _key_hook = editor_keys::install_hook(evt_tx.clone());
    // Linux: プラグインの fd / タイマーの登録を受け付ける (`host` を畳んだ後に外れる — drop 順)。
    #[cfg(target_os = "linux")]
    let run_loop = run_loop::enter();
    // プラグインの GL の GUI を閉じた後、終わるスレッドで落ちないように (`wsl_quirks` の module doc)。GUI を開く
    // 経路 (ここと `--editor-selftest`) だけ — 使い捨ての probe / scan は GUI を開かない。
    #[cfg(target_os = "linux")]
    wsl_quirks::pin_wsl_d3d12();
    let mut host = PluginHost::new(session, evt_tx, notify_tx);

    tracing::info!("plugin-main thread running");

    // plugin-main 自身の周期 timer (ARA の notify / 鍵盤の名前 / プラグインの idle)。要るときだけ回す。
    let mut timers = os_loop::HostTimers::new();

    // (r.md #61) 抜け方は 4 通り (cmd channel 切断 / `HostMsg::Shutdown` /
    // `GetMessageW` の WM_QUIT・エラー / worker の wedge) あるが、**後始末は loop の直後 1 箇所**に
    // 集約する。旧実装は 3 箇所に散っていて、Disconnected 経路だけ `KillTimer` を
    // 呼ばない非対称があった。
    let exit_reason = 'main: loop {
        loop {
            let msg = match cmd_rx.try_recv() {
                Ok(m) => m,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'main "cmd channel disconnected",
            };
            match msg {
                HostMsg::Shutdown => break 'main "Shutdown",
                HostMsg::Cmd(cmd) => host.handle_command(cmd),
            }
            if !host.wedged.is_empty() {
                break 'main WEDGED_REASON;
            }
        }

        // plugin 発の非同期要求 (resize / close / show / restart /
        // main-thread callback / latency / rescan) を drain。
        while let Ok(n) = notify_rx.try_recv() {
            host.handle_notify(n);
        }

        if let Some(s) = &mut shell
            && let Some(reason) = s.poll()
        {
            tracing::error!(%reason, "editor shell lost");
            break 'main EDITOR_SHELL_LOST_REASON;
        }
        if let Some(s) = &mut shell
            && let Some(down) = s.take_pointer_change()
        {
            host.emit(PluginEvent::EditorPointer { down });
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

        if wait_and_dispatch(&mut host, &inbox, &mut timers) == Waited::Quit {
            break 'main "WM_QUIT";
        }
    };

    timers.stop_all();
    if exit_reason == WEDGED_REASON || exit_reason == EDITOR_SHELL_LOST_REASON {
        // ほかの plugin を畳まずに抜ける: 固まったスレッドが握っているロックを teardown が待つと (同じ DLL の
        // 別 instance など)、ここから戻れず、プロセスが終わらない。すぐ `terminate_wedged` に渡す。
        tracing::error!(reason = exit_reason, "plugin-main thread exiting without teardown");
        std::mem::forget(host);
        // 登録簿に残った VST3 の handler も `release` しない (プラグインのコードへ入らない — 同じ理由)。
        #[cfg(target_os = "linux")]
        run_loop.leak();
        return if exit_reason == WEDGED_REASON { MainLoopExit::Wedged } else { MainLoopExit::EditorShellLost };
    }
    let wedged = host.shutdown();
    // エディタ (X の窓) を全部畳んだ後で、私設の Xwayland ごと止める。
    if let Some(s) = shell {
        s.shutdown();
    }
    tracing::info!(reason = exit_reason, wedged, "plugin-main thread exiting");
    if wedged { MainLoopExit::Wedged } else { MainLoopExit::Normal }
}

/// [`plugin_main_loop`] が「worker が plugin の `process()` から戻らない」で抜けるときの理由。
const WEDGED_REASON: &str = "worker wedged in plugin process()";

/// [`plugin_main_loop`] が「入れ子の compositor が終わった」で抜けるときの理由 (wedge と同じく畳まずに抜ける:
/// プラグインの X の接続は既に切れている)。
const EDITOR_SHELL_LOST_REASON: &str = "editor shell lost";

