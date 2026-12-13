//! plugin-main スレッドの起動・命令の受け渡し・終了と、worker が固まったときのプロセスの終え方。
//!
//! plugin-main は `crate::plugin_main_loop` を回す 1 本のスレッド。`main` (tokio) は pipe で受けた命令を
//! [`PluginThreadSender`] で渡し、終了時に [`PluginThread::shutdown`] で畳む。
//!
//! **plugin-main が自分から終わったとき** (worker が plugin の `process()` から戻らない =
//! `PluginHost::wedged` / plugin が投げた WM_QUIT / panic): 抜け方 ([`MainLoopExit`]) を
//! [`PluginThread::spawn`] に渡した口で `main` に知らせ、`main` は **プロセスごと** 終わる (wedge は
//! [`terminate_wedged`])。pipe は daw_gui が開いたままなので、プロセスが残ると daw_gui は切断に気付かず
//! respawn しない (全 plugin が「読み込み中」のまま残る。r.md #156 の実機確認で、Melodyne が固まった後に
//! デバイスを切り替えて発覚)。

use std::sync::mpsc;
use std::thread::JoinHandle;

use anyhow::{Context, Result};
use common::protocol::{AudioSession, PluginEvent};
use tokio::sync::mpsc as tmpsc;

use crate::loop_wake::Wake;
use crate::HostMsg;
use crate::main_loop::plugin_main_loop;
use crate::shell_link::ShellLink;

/// plugin-main の loop の抜け方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MainLoopExit {
    /// 終了要求 / pipe の切断 / WM_QUIT。全 plugin を畳み終えている。
    Normal,
    /// worker が plugin の `process()` から戻らない (`PluginHost::wedged`)。プロセスを終えて respawn に任せる。
    Wedged,
    /// 入れ子の compositor (wl-shell / 私設の Xwayland) が使えなくなった (`shell_link`、§11)。プロセスを終えて respawn に任せる。
    EditorShellLost,
}

pub(crate) struct PluginThread {
    join: Option<JoinHandle<()>>,
    cmd_tx: mpsc::Sender<HostMsg>,
    wake: Wake,
}

impl PluginThread {
    /// `exit_tx`: plugin-main が終わったときの抜け方を送る (panic なら送らずに落ちる)。
    pub(crate) fn spawn(
        session: AudioSession,
        evt_tx: tmpsc::UnboundedSender<PluginEvent>,
        exit_tx: tokio::sync::oneshot::Sender<MainLoopExit>,
        shell: Option<ShellLink>,
    ) -> Result<Self> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<HostMsg>();
        let (wake_tx, wake_rx) = mpsc::channel::<Result<Wake>>();

        let join = std::thread::Builder::new()
            .name("plugin-main".into())
            .spawn(move || {
                // 起こす口は plugin-main の上で作る (Windows はこのスレッドの message queue が宛先)。
                // plugin-main 自身も同じ口を持つ (プラグインが別スレッドから積む `HostNotify` の後に起こす)。
                let (wake, inbox) = match crate::loop_wake::pair() {
                    Ok((wake, inbox)) => {
                        let _ = wake_tx.send(Ok(wake.clone()));
                        (wake, inbox)
                    }
                    Err(e) => {
                        let _ = wake_tx.send(Err(e));
                        return;
                    }
                };
                let _ = exit_tx.send(plugin_main_loop(session, cmd_rx, evt_tx, inbox, wake, shell));
            })
            .context("failed to spawn plugin-main thread")?;

        let wake = wake_rx.recv().context("plugin-main thread failed to report its wake")??;

        Ok(Self { join: Some(join), cmd_tx, wake })
    }

    pub(crate) fn sender(&self) -> PluginThreadSender {
        PluginThreadSender { cmd_tx: self.cmd_tx.clone(), wake: self.wake.clone() }
    }

    pub(crate) fn shutdown(mut self) {
        // 送れなかった = plugin-main はもう終わっている。終わったスレッドの id は別のスレッドに再利用されうる
        // (Windows) ので、その場合は起こしに行かない。
        if self.cmd_tx.send(HostMsg::Shutdown).is_ok() {
            self.wake.wake();
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone)]
pub(crate) struct PluginThreadSender {
    cmd_tx: mpsc::Sender<HostMsg>,
    wake: Wake,
}

impl PluginThreadSender {
    pub(crate) fn send(&self, msg: HostMsg) {
        if self.cmd_tx.send(msg).is_err() {
            tracing::warn!("plugin-main thread channel closed; command dropped");
            return;
        }
        self.wake.wake();
    }
}

/// worker が固まったまま plugin-main が終わった後、プロセスを終える (module doc)。戻らない。
///
/// 普通の終了 (`ExitProcess` / `exit(3)`) は使わない: 固まったスレッドを止めてから DLL の後始末 (Linux は
/// `atexit` と共有ライブラリの static destructor) を呼ぶので、そのスレッドが握っていたロックを後始末が待って、
/// 終われないことがある。`TerminateProcess` / `_exit(2)` は後始末を通さない。
/// 同じ理由で、再生中に wedge を見つけた plugin-main はほかの plugin を畳まずに抜けてくる
/// (`plugin_main_loop` の末尾)。
pub(crate) fn terminate_wedged(log_guard: impl Sized) -> ! {
    tracing::error!("a plugin worker is wedged in process(); terminating daw_plugin_host so daw_gui respawns it");
    terminate_now(log_guard, 1)
}

/// 入れ子の compositor を失った後、プロセスを終える (§11: set_var の後の失敗は session の env へ戻せないので、
/// 同じプロセスでは続けない)。exit code は wedge と分ける。戻らない。
pub(crate) fn terminate_editor_shell_lost(log_guard: impl Sized) -> ! {
    tracing::error!("editor shell lost; terminating daw_plugin_host so daw_gui respawns it");
    terminate_now(log_guard, EXIT_EDITOR_SHELL_LOST)
}

/// [`terminate_editor_shell_lost`] の exit code。
pub(crate) const EXIT_EDITOR_SHELL_LOST: i32 = 3;

fn terminate_now(log_guard: impl Sized, code: i32) -> ! {
    // ログを書き切ってから終える (guard の drop が flush する)。
    drop(log_guard);
    #[cfg(windows)]
    // SAFETY: 自プロセスの擬似 handle を渡すだけ。
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        let _ = TerminateProcess(GetCurrentProcess(), code as u32);
    }
    #[cfg(unix)]
    // SAFETY: 後始末を通さずにプロセスを終える (戻らない)。
    unsafe {
        libc::_exit(code);
    }
    // `TerminateProcess` が失敗したときだけここへ来る。
    #[allow(unreachable_code)]
    std::process::abort()
}
