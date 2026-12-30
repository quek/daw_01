//! wl-shell のスレッド: 1 本の calloop で、入れ子の Display (server)・接続 B (client)・XWM・plugin-main からの
//! 指示を回す。互いを同期で待たない (§3.2)。

use std::cell::RefCell;
use std::os::fd::{AsFd as _, AsRawFd as _};
use std::panic::AssertUnwindSafe;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::ping::PingSource;
use calloop::{EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction};
use smithay::input::{Seat, SeatState};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle};
use smithay::wayland::compositor::CompositorState;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use smithay::xwayland::{X11Wm, XWaylandEvent};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use tracing::{error, info, warn};

use crate::nested;
use crate::parent::Parent;
use crate::popup::Win;
use crate::startup::Prepared;
use crate::{ShellCmd, ShellEvent};

/// map 前・role の無い surface の frame callback を合成する間隔 (§6.2)。親の output の refresh に寄せる。
const SYNTH_FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// wl-shell → plugin-main の通知口。積んでから起こす。
pub(crate) struct Link {
    pub tx: mpsc::Sender<ShellEvent>,
    pub wake: std::sync::Arc<dyn Fn() + Send + Sync>,
}

impl Link {
    pub fn send(&self, e: ShellEvent) {
        if self.tx.send(e).is_ok() {
            (self.wake)();
        }
    }
}

/// wl-shell の状態。server 側 (入れ子) と client 側 (親) の両方の handler をこの 1 つの型に実装する。
pub(crate) struct Shell {
    pub dh: DisplayHandle,
    display: Rc<RefCell<Display<Shell>>>,
    pub compositor: CompositorState,
    pub xwl_shell: XWaylandShellState,
    pub seat_state: SeatState<Shell>,
    pub seat: Seat<Shell>,
    pub output: Output,
    pub xwm: Option<X11Wm>,
    pub xwayland_client: Client,
    pub p: Parent,
    /// :N の X 窓のうち、親側に出している / 出そうとしているもの (toplevel と popup)。
    pub wins: Vec<Win>,
    /// map 済みとして XWM から通知された X 窓 (toplevel は map_window_notify、override-redirect は mapped)。
    pub mapped: Vec<u32>,
    /// 直近に hover / focus した toplevel (popup の親の既定。§6.4)。
    pub last_toplevel: Option<u32>,
    /// X の重なりで一番上にまとめてあるエディタの toplevel (`Shell::bring_to_front`)。
    pub front: Option<u32>,
    /// clipboard の橋渡しの状態 (`selection.rs`)。
    pub sel: crate::selection::Selection,
    /// 本体窓の import (`ShellCmd::SetOwner`)。あれば新しい toplevel の親にする (`foreign.rs`)。
    pub owner: Option<smithay_client_toolkit::reexports::protocols::xdg::foreign::zv2::client::zxdg_imported_v2::ZxdgImportedV2>,
    /// 親へ流さない (流せない) surface の frame callback。SYNTH_FRAME_INTERVAL ごとに done を合成する。
    pub synth_frames: Vec<WlCallback>,
    synth_armed: bool,
    /// 親が map されるまで保留している override-redirect 窓 (popup の木の規則 4)。
    pub pending_popups: Vec<smithay::xwayland::X11Surface>,
    /// pointer が乗っている X 窓。
    pub pointer_target: Option<smithay::xwayland::X11Surface>,
    /// `pointer_target` / keyboard focus の入力元。
    pub pointer_source: crate::input::InputSource,
    pub key_source: crate::input::InputSource,
    /// 親の compositor のロックの mask と配列の番号。
    pub key_locks: Option<(u32, u32)>,
    /// 押されている pointer の button (evdev の code)。親の drag の結末で release を合成するのに要る。
    pub held_button: Option<u32>,
    pub(crate) last_press: Option<crate::ime::Press>,
    /// 親へ受け渡した X の drag (§8.1、`dnd.rs`)。
    pub handoff: Option<crate::dnd::Handoff>,
    /// 親の drag が入れ子の X 窓の上にある間の状態 (§8.1、`dnd.rs`)。
    pub incoming: Option<crate::dnd::IncomingDrag>,
    /// 親の wl_pointer.frame まで溜める axis。
    pub axis: Option<smithay::input::pointer::AxisFrame>,
    /// override-redirect 窓を動かすための :N への接続 (XWM の接続は外に出ないので別に持つ)。
    pub x_conn: Option<x11rb::rust_connection::RustConnection>,
    /// `x_conn` で intern した窓の型の atom (`popup.rs`)。
    pub menu_atoms: Option<crate::popup::MenuAtoms>,
    pub handle: LoopHandle<'static, Shell>,
    signal: LoopSignal,
    cmds: mpsc::Receiver<ShellCmd>,
    pub link: Link,
    /// 本体の中に出すエディタの口 (`mirror.rs`)。
    pub gui: crate::mirror::GuiLink,
    /// エディタの X 窓の出し先。
    pub routes: std::collections::HashMap<u32, crate::mirror::Route>,
    exit_reason: Option<String>,
}

/// panic を拾って `Exited` に変える (wl-shell の panic で plugin_host ごと落とさない)。
pub(crate) fn run_guarded(
    prepared: Prepared,
    cmds: mpsc::Receiver<ShellCmd>,
    ping: PingSource,
    link: Link,
) {
    let (tx, wake) = (link.tx.clone(), link.wake.clone());
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| run(prepared, cmds, ping, link)));
    let (reason, parent_lost) = match result {
        Ok(Ok(ended)) => ended,
        Ok(Err(e)) => (Some(e), false),
        Err(p) => (Some(format!("wl-shell が panic した: {}", panic_message(&p))), false),
    };
    if let Some(r) = &reason {
        error!(reason = %r, parent_lost, "wl-shell exited");
    }
    Link { tx, wake }.send(ShellEvent::Exited { reason, parent_lost });
}

fn panic_message(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(不明)".into())
}

/// loop を回し切る。戻り値は [`ShellEvent::Exited`] の `reason` と `parent_lost`。
fn run(
    prepared: Prepared,
    cmds: mpsc::Receiver<ShellCmd>,
    ping: PingSource,
    link: Link,
) -> Result<(Option<String>, bool), String> {
    let Prepared {
        conn,
        globals,
        mut queue,
        display,
        xwayland,
        xwayland_client,
        ..
    } = prepared;
    let mut event_loop: EventLoop<'static, Shell> =
        EventLoop::try_new().map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    let dh = display.handle();
    let qh = queue.handle();
    let p = Parent::bind(conn.clone(), &globals, qh).map_err(|e| e.to_string())?;
    let (compositor, xwl_shell, seat_state, seat, output) = nested::create_globals(&dh);
    let mut shell = Shell {
        dh: dh.clone(),
        display: Rc::new(RefCell::new(display)),
        compositor,
        xwl_shell,
        seat_state,
        seat,
        output,
        xwm: None,
        xwayland_client,
        p,
        wins: Vec::new(),
        mapped: Vec::new(),
        last_toplevel: None,
        front: None,
        owner: None,
        sel: Default::default(),
        synth_frames: Vec::new(),
        synth_armed: false,
        pending_popups: Vec::new(),
        pointer_target: None,
        pointer_source: Default::default(),
        key_source: Default::default(),
        key_locks: None,
        held_button: None,
        last_press: None,
        handoff: None,
        incoming: None,
        axis: None,
        x_conn: None,
        menu_atoms: None,
        handle: handle.clone(),
        signal: event_loop.get_signal(),
        cmds,
        link,
        gui: Default::default(),
        routes: Default::default(),
        exit_reason: None,
    };
    // 親の output の大きさを入れ子の output に写してから Xwayland を走らせる。
    queue.roundtrip(&mut shell).map_err(|e| e.to_string())?;
    shell.sync_output_from_parent();
    match shell.p.dmabuf.as_ref() {
        Some(d) if d.ready() => {
            crate::dmabuf::create_global(&dh, d);
            tracing::info!("dmabuf を親へ素通しする (GL のエディタは GPU で描く)");
        }
        Some(_) => tracing::info!("親の dmabuf の feedback が揃わない: ソフト描画のまま"),
        None => tracing::info!("親に dmabuf (v4) が無い: ソフト描画のまま"),
    }
    WaylandSource::new(conn, queue)
        .insert(handle.clone())
        .map_err(|e| e.to_string())?;
    insert_display(&handle, &shell.display)?;
    insert_xwayland(&handle, &dh, xwayland)?;
    insert_commands(&handle, ping)?;
    crate::mirror::connect(&mut shell);
    let ran = event_loop
        .run(None, &mut shell, |s| {
            if let Err(e) = s.dh.flush_clients() {
                warn!(%e, "flush to Xwayland failed");
            }
            if let Err(e) = s.p.conn.flush() {
                s.fail(format!("接続 B への送信に失敗: {e}"));
            }
        })
        .map_err(|e| e.to_string());
    let reason = shell.exit_reason.take().or(ran.err());
    // protocol error で切られたのなら、compositor は生きている。
    let parent_lost = reason.is_some() && shell.p.conn.protocol_error().is_none() && hung_up(&shell.p.conn);
    if parent_lost {
        // 入れ子の Display と Xwayland への接続を開いたままにする (閉じると Xwayland が終わる。`Exited` の doc)。
        std::mem::forget((event_loop, shell));
    }
    Ok((reason, parent_lost))
}

/// 接続の相手が閉じたか。
fn hung_up(conn: &smithay_client_toolkit::reexports::client::Connection) -> bool {
    let backend = conn.backend();
    let mut fd = libc::pollfd { fd: backend.poll_fd().as_raw_fd(), events: 0, revents: 0 };
    // SAFETY: `fd` は有効な pollfd 1 つ。中の fd は `backend` が開いている。
    unsafe { libc::poll(&mut fd, 1, 0) };
    fd.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

fn insert_display(
    handle: &LoopHandle<'static, Shell>,
    display: &Rc<RefCell<Display<Shell>>>,
) -> Result<(), String> {
    let fd = display.borrow().as_fd().try_clone_to_owned().map_err(|e| e.to_string())?;
    let source = Generic::new(fd, Interest::READ, Mode::Level);
    handle
        .insert_source(source, |_, _, shell| {
            shell.dispatch_nested();
            Ok(PostAction::Continue)
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn insert_xwayland(
    handle: &LoopHandle<'static, Shell>,
    dh: &DisplayHandle,
    xwayland: smithay::xwayland::XWayland,
) -> Result<(), String> {
    let dh = dh.clone();
    let wm_handle = handle.clone();
    handle
        .insert_source(xwayland, move |event, _, shell| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => {
                let client = shell.xwayland_client.clone();
                match X11Wm::start_wm(wm_handle.clone(), &dh, x11_socket, client) {
                    Ok(wm) => shell.on_xwm_started(wm, display_number),
                    Err(e) => shell.fail(format!("XWM を始められない: {e}")),
                }
            }
            XWaylandEvent::Error => shell.fail("Xwayland が起動中に終わった".into()),
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn insert_commands(
    handle: &LoopHandle<'static, Shell>,
    ping: PingSource,
) -> Result<(), String> {
    handle
        .insert_source(ping, |_, _, shell| shell.drain_commands())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

impl Shell {
    /// 入れ子の Display に届いている要求を全部さばく。要求をさばく途中 (`commit` など) からは呼ばないこと。
    pub(crate) fn dispatch_nested(&mut self) {
        let display = self.display.clone();
        let done = display.borrow_mut().dispatch_clients(self);
        if let Err(e) = done {
            self.fail(format!("入れ子の Display の dispatch に失敗: {e}"));
        }
    }

    /// loop を寝かせず、もう 1 周させる (`insert_idle` の中から足した idle は、次の周まで走らない)。
    pub(crate) fn run_again(&self) {
        self.signal.wakeup();
    }

    /// plugin-main の指示を溜まっている分だけ行う。X の map は別の接続で届くので、窓を出す前にも呼ぶ (map より先に
    /// 積まれた出し先の指示を、確実に先に見る。素の mpsc なのでどこからでも読める)。
    pub(crate) fn drain_commands(&mut self) {
        while let Ok(cmd) = self.cmds.try_recv() {
            match cmd {
                ShellCmd::Shutdown => self.signal.stop(),
                ShellCmd::SetOwner(handle) => self.set_owner(handle),
                ShellCmd::SetRoute { xid, route } => self.set_route(xid, route),
                ShellCmd::ForgetRoute { xid } => {
                    self.routes.remove(&xid);
                }
                ShellCmd::PluginDrew { seq } => self.plugin_drew(seq),
                ShellCmd::CaughtUp { seq } => self.caught_up(seq),
            }
        }
    }

    /// XWM が動き出した: popup を動かす X の接続 (`x_conn`) を張って、plugin-main へ Ready を送る。
    fn on_xwm_started(&mut self, wm: X11Wm, display_number: u32) {
        info!(display_number, "XWM started");
        self.xwm = Some(wm);
        match x11rb::rust_connection::RustConnection::connect(Some(&format!(":{display_number}"))) {
            Ok((conn, _)) => {
                match crate::popup::MenuAtoms::new(&conn)
                    .map_err(x11rb::errors::ReplyError::from)
                    .and_then(|c| c.reply())
                {
                    Ok(a) => self.menu_atoms = Some(a),
                    Err(e) => {
                        warn!(%e, "窓の型の atom を intern できない (managed のメニューが toplevel になる)")
                    }
                }
                self.x_conn = Some(conn);
            }
            Err(e) => warn!(%e, "popup を動かす X の接続を作れない"),
        }
        bridge_ime(display_number);
        self.link.send(ShellEvent::Ready);
    }

    /// 続けられない失敗。理由を残して loop を止める (Exited で plugin-main へ届く)。
    pub fn fail(&mut self, reason: String) {
        if self.exit_reason.is_none() {
            self.exit_reason = Some(reason);
        }
        self.signal.stop();
    }

    /// 親へ流せない frame callback を預かり、合成の timer を必要なら仕掛ける。
    pub fn defer_frames(&mut self, cbs: Vec<WlCallback>) {
        if cbs.is_empty() {
            return;
        }
        self.synth_frames.extend(cbs);
        if self.synth_armed {
            return;
        }
        self.synth_armed = true;
        let timer = calloop::timer::Timer::from_duration(SYNTH_FRAME_INTERVAL);
        let inserted = self.handle.insert_source(timer, |_, _, shell| {
            shell.synth_armed = false;
            let now = now_ms();
            for cb in shell.synth_frames.drain(..) {
                cb.done(now);
            }
            calloop::timer::TimeoutAction::Drop
        });
        if let Err(e) = inserted {
            warn!(%e, "frame の合成 timer を仕掛けられない");
            self.synth_armed = false;
        }
    }
}

/// wl_callback.done に渡す ms (単調増加なら何でもよい)。
pub(crate) fn now_ms() -> u32 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts は有効な書き込み先。
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
}

/// 私設の :N には session の fcitx5 の XIM が付かないので、fcitx5 に :N へ繋ぐよう頼む
/// (`org.fcitx.Fcitx.Controller1.OpenX11Connection`、§7.2)。効くのは XIM を使う X client (Xlib / Motif 等) だけ。
///
/// fcitx5 はこの method の中で `xcb_connect(":N")` を同期に呼ぶので、wl-shell の thread では呼ばない (Ready の前に同期に呼ぶと
/// wl-shell → fcitx5 → Xwayland → wl-shell の循環で止まる)。短命の thread で `busctl` を呼び、2 秒で切る。
/// fcitx5 が居ない / 失敗は log だけ (日本語入力が無いだけでエディタは使える)。
fn bridge_ime(display_number: u32) {
    let spawned = std::thread::Builder::new().name("ime-bridge".into()).spawn(move || {
        let x_display = format!(":{display_number}");
        let out = std::process::Command::new("busctl")
            .args(["--user", "--timeout=2", "call", "org.fcitx.Fcitx5", "/controller", "org.fcitx.Fcitx.Controller1", "OpenX11Connection", "s"])
            .arg(&x_display)
            .output();
        match out {
            Ok(o) if o.status.success() => info!(display = %x_display, "fcitx5 を私設 X へ橋渡しした"),
            Ok(o) => info!(display = %x_display, reason = %String::from_utf8_lossy(&o.stderr).trim(), "fcitx5 への橋渡しは無し (fcitx5 が居ない / 失敗)"),
            Err(e) => info!(display = %x_display, %e, "busctl を起こせない。日本語入力の橋渡しは無し"),
        }
    });
    if let Err(e) = spawned {
        warn!(%e, "IME の橋渡しの thread を作れない");
    }
}
