//! プラグインエディタの入れ子 compositor (設計正本は docs/plan_wayland_native.md)。
//!
//! daw_plugin_host の中で、私設の rootless Xwayland (:N) と smithay の X11Wm を抱え、:N 上の X の toplevel を
//! session の compositor (接続 B) の xdg_toplevel / xdg_popup として出す。プラグインは `DISPLAY=:N` に
//! 今までどおり X11 で描くだけで、Wayland を知らない。
//!
//! 出し先は [`Route`] で決まる。上の自分の窓のほかに、絵を daw_gui へ送って本体の窓の中に出せる (`mirror`、
//! docs/plan_daw_screen_mv.md §5.5)。
//!
//! 使い方 (§13.4 の起動手順):
//! 1. スレッドが main 1 本しか無いうちに [`prepare`] (接続 B → 入れ子の Display → Xwayland の spawn)。
//! 2. 呼び出し側が `DISPLAY=:N` を設定する ([`Prepared::display_number`])。
//! 3. [`Prepared::spawn`] で wl-shell のスレッドを起こす。[`ShellEvent::Ready`] が来るまで :N に触らない。

mod constraints;
mod dmabuf;
mod dnd;
mod focus;
mod foreign;
mod ime;
mod input;
mod mirror;
mod nested;
mod parent;
mod popup;
mod selection;
mod shell;
mod shm;
mod startup;
pub mod wire_str;
mod xwm;

use std::sync::mpsc;
use std::thread::JoinHandle;

pub use editor_wire::EditorId;
pub use mirror::Route;
pub use startup::{Prepared, Unavailable, prepare};

/// エディタの toplevel に付ける app_id (§16 の決定 11)。
pub const EDITOR_APP_ID: &str = "io.github.quek.daw_01.PluginEditor";

/// plugin-main → wl-shell の指示。
#[derive(Debug)]
pub enum ShellCmd {
    /// wl-shell を止める (Xwayland も道連れに終わる)。
    Shutdown,
    /// エディタの親にする本体窓の xdg-foreign v2 の handle (`None` = 親なし)。以後に作る toplevel に効く。
    SetOwner(Option<String>),
    /// エディタの X 窓の出し先。窓を map する前に送ること (送らない X 窓は自分の窓として出す)。
    SetRoute { xid: u32, route: Route },
    /// X 窓を壊した。
    ForgetRoute { xid: u32 },
    /// [`ShellEvent::CatchUp`] が済んだ。
    PluginDrew { seq: u64 },
    /// [`ShellEvent::Settle`] が済んだ。
    CaughtUp { seq: u64 },
}

/// wl-shell → plugin-main の通知。
#[derive(Debug)]
pub enum ShellEvent {
    /// :N の XWM が動き出した。これより前に :N へ繋ぐと X の handshake で止まる (§13.4 の 7)。
    Ready,
    /// エディタの窓の上で主ボタンが押された / 離された (BTN_LEFT)。本体の「窓の外で押している」判定に使う。
    /// `window` = 押した X 窓。
    EditorPointer { down: bool, window: Option<u32> },
    /// プラグインの画面の仕事を 1 周させて、X server が受け終えたら [`ShellCmd::PluginDrew`] を返す。
    CatchUp { seq: u64 },
    /// 待たせていた描画を進めた。X server がその分の絵を出し終えたら [`ShellCmd::CaughtUp`] を返す。
    Settle { seq: u64 },
    /// wl-shell が終わった (Shutdown 以外の理由なら `reason` に入る)。エディタはもう出せない。
    ///
    /// `parent_lost` = session の compositor が居なくなった (本体の窓も失われている)。`false` なら私設の Xwayland だけが
    /// 終わったなど、こちら側の失敗。`true` のときは、私設の Xwayland をプロセスが終わるまで残す — X の接続を失った Xlib は
    /// `exit(1)` を呼ぶので、止めると、この後にプラグインが X を触っただけでプロセスが終わる。
    Exited { reason: Option<String>, parent_lost: bool },
}

/// plugin-main 側が持つ wl-shell の口。drop しても止まらない (止めるのは [`ShellHandle::shutdown`])。
pub struct ShellHandle {
    cmd_tx: mpsc::Sender<ShellCmd>,
    ping: calloop::ping::Ping,
    events: mpsc::Receiver<ShellEvent>,
    thread: Option<JoinHandle<()>>,
}

/// 指示だけを送れる複製可能な口 (plugin-main の command handler など、`ShellHandle` を持たない所から使う)。
#[derive(Clone)]
pub struct ShellCommander {
    cmd_tx: mpsc::Sender<ShellCmd>,
    ping: calloop::ping::Ping,
}

impl ShellCommander {
    /// [`ShellHandle::send`] と同じ。
    pub fn send(&self, cmd: ShellCmd) {
        if self.cmd_tx.send(cmd).is_ok() {
            self.ping.ping();
        }
    }
}

impl ShellHandle {
    #[must_use]
    pub fn commander(&self) -> ShellCommander {
        ShellCommander {
            cmd_tx: self.cmd_tx.clone(),
            ping: self.ping.clone(),
        }
    }

    /// 指示を積んで wl-shell を起こす。wl-shell が既に終わっていれば黙って捨てる (終わったことは
    /// [`ShellEvent::Exited`] で別に届く)。
    pub fn send(&self, cmd: ShellCmd) {
        if self.cmd_tx.send(cmd).is_ok() {
            self.ping.ping();
        }
    }

    /// 溜まっている通知を待たずに取り出す。
    pub fn try_recv(&self) -> Option<ShellEvent> {
        self.events.try_recv().ok()
    }

    /// 通知を最大 `timeout` 待つ。
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<ShellEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    /// 止めて、スレッドの終わりを待つ。
    pub fn shutdown(mut self) {
        self.send(ShellCmd::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
