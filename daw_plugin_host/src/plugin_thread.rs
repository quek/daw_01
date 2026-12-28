//! plugin-main スレッドの起動・命令の受け渡し・終了と、worker が固まったときのプロセスの終え方。
//!
//! plugin-main は `crate::plugin_main_loop` を回す 1 本のスレッド。`main` (tokio) は pipe で受けた命令を
//! [`PluginThreadSender`] で渡し、終了時に [`PluginThread::shutdown`] で畳む。
//!
//! **plugin-main が自分から終わったとき** (worker が plugin の `process()` から戻らない =
//! `PluginHost::wedged` / panic): 抜け方 ([`MainLoopExit`]) を
//! [`PluginThread::spawn`] に渡した口で `main` に知らせ、`main` は **プロセスごと** 終わる (wedge は
//! [`terminate_wedged`])。pipe は daw_gui が開いたままなので、プロセスが残ると daw_gui は切断に気付かず
//! respawn しない (全 plugin が「読み込み中」のまま残る。r.md #156 の実機確認で、Melodyne が固まった後に
//! デバイスを切り替えて発覚)。[`MainLoopExit::SessionLost`] だけは、plugin-main が回っているうちに知らせる。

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
    /// 終了要求 / pipe の切断。全 plugin を畳み終えている。
    Normal,
    /// worker が plugin の `process()` から戻らない (`PluginHost::wedged`)。プロセスを終えて respawn に任せる。
    Wedged,
    /// 入れ子の compositor (wl-shell / 私設の Xwayland) が使えなくなった (`shell_link`、§11)。プロセスを終えて respawn に任せる。
    EditorShellLost,
    /// session の compositor ごと失った ([`crate::shell_link::Lost::session`])。**plugin-main はまだ回っていて**、daw_gui の
    /// state の要求に答える (`main_loop::answer_state_requests`)。プロセスは [`SESSION_LOST_LIMIT`] までに終える。
    SessionLost,
}

/// session の compositor を失ってから、daw_gui が終わる (pipe が切れる) のを待つ上限。daw_gui が state の応答を待つ上限
/// (`daw_gui::handler::rescue` の 2 秒) に、daw_gui が喪失に気付くまでの遅れを足したより長く取る。
pub(crate) const SESSION_LOST_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) struct PluginThread {
    join: Option<JoinHandle<()>>,
    cmd_tx: mpsc::Sender<HostMsg>,
    wake: Wake,
}

impl PluginThread {
    /// `exit_tx`: plugin-main が終わったときの抜け方を送る (panic なら送らずに落ちる。[`MainLoopExit::SessionLost`] だけは
    /// 終わる前に送る)。
    pub(crate) fn spawn(
        session: AudioSession,
        evt_tx: tmpsc::UnboundedSender<PluginEvent>,
        exit_tx: tokio::sync::oneshot::Sender<MainLoopExit>,
        shell: Option<ShellLink>,
    ) -> Result<Self> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<HostMsg>();
        // plugin-main 自身も同じ口を持つ (プラグインが別スレッドから積む `HostNotify` の後に起こす)。
        let (wake, inbox) = crate::loop_wake::pair()?;
        let loop_wake = wake.clone();

        let join = std::thread::Builder::new()
            .name("plugin-main".into())
            .spawn(move || {
                let mut exit_tx = Some(exit_tx);
                let mut report = |exit| {
                    if let Some(tx) = exit_tx.take() {
                        let _ = tx.send(exit);
                    }
                };
                let exit = plugin_main_loop(session, cmd_rx, evt_tx, inbox, loop_wake, shell, &mut report);
                report(exit);
            })
            .context("failed to spawn plugin-main thread")?;

        Ok(Self { join: Some(join), cmd_tx, wake })
    }

    pub(crate) fn sender(&self) -> PluginThreadSender {
        PluginThreadSender { cmd_tx: self.cmd_tx.clone(), wake: self.wake.clone() }
    }

    pub(crate) fn shutdown(mut self) {
        // 送れなかった = plugin-main はもう終わっているので、起こす相手がいない。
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
/// 普通の終了 (`exit(3)`) は使わない: `atexit` と共有ライブラリの static destructor を呼ぶので、固まったスレッドが
/// 握っているロックを後始末が待って、終われないことがある。`_exit(2)` は後始末を通さない。
/// 同じ理由で、再生中に wedge を見つけた plugin-main はほかの plugin を畳まずに抜けてくる
/// (`plugin_main_loop` の末尾)。
pub(crate) fn terminate_wedged(log_guard: impl Sized) -> ! {
    tracing::error!("a plugin worker is wedged in process(); terminating daw_plugin_host so daw_gui respawns it");
    terminate_now(log_guard, 1)
}

/// 入れ子の compositor を失った後、プロセスを終える (§11: set_var の後の失敗は session の env へ戻せないので、
/// 同じプロセスでは続けない)。exit code は wedge と分ける。戻らない。
pub(crate) fn terminate_editor_shell_lost(log_guard: impl Sized) -> ! {
    tracing::error!("editor shell lost; terminating daw_plugin_host (daw_gui respawns it unless it is ending too)");
    terminate_now(log_guard, EXIT_EDITOR_SHELL_LOST)
}

/// [`terminate_editor_shell_lost`] の exit code。
pub(crate) const EXIT_EDITOR_SHELL_LOST: i32 = 3;

fn terminate_now(log_guard: impl Sized, code: i32) -> ! {
    // ログを書き切ってから終える (guard の drop が flush する)。
    drop(log_guard);
    // SAFETY: 後始末を通さずにプロセスを終える (戻らない)。
    unsafe { libc::_exit(code) }
}
