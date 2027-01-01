//! 本体 (daw_gui) の中に出すエディタ: 専用の口 ([`editor_wire`]) で、絵と popup の配置を送る
//! (docs/plan_daw_screen_mv.md §5.5)。
//!
//! 絵を daw_gui へ貸すのは窓ごとに 1 枚まで。返る前に来た絵は最新の 1 枚だけを残し、返ったときに送る (daw_gui が
//! 止まっても、Xwayland が buffer を作り続けない)。

use std::collections::HashSet;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use editor_wire::{Ask, BufferKind, CLIPBOARD_MAX, CURSOR_MAX_SIDE, Cursor, EditorId, Link, SOCKET_ENV, ToGui, ToShell};
use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState};
use smithay::input::pointer::{AxisFrame, CursorImageStatus};
use smithay::reexports::wayland_server::Resource as _;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::BufferAssignment;
use smithay::wayland::selection::SelectionTarget;
use tracing::{info, warn};

use crate::input::InputSource;
use crate::shell::{Shell, now_ms};
use crate::shm::{BufRes, hold, unhold};

/// daw_gui が絵を出したと言ってこないとき、代わりに frame callback を返すまでの時間 (本体の窓が隠れている / 止まっている)。
const DRAWN_TIMEOUT: Duration = Duration::from_millis(50);
/// 口が切れたとき、繋ぎ直すまでの間。
const RECONNECT: Duration = Duration::from_secs(1);

/// コピーした X の client が、文字列を渡し終えるまで待つ時間。
const COPY_TIMEOUT: Duration = Duration::from_secs(5);

/// ホイール 1 目盛りの `wl_pointer.axis` の量 (wlroots / mutter と同じ)。
const WHEEL_NOTCH: f64 = 15.0;
/// 文字列として受け渡す型 (良い順)。
const TEXT_MIMES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

fn set_nonblocking(r: &std::io::PipeReader) -> std::io::Result<()> {
    // SAFETY: 生きている fd の状態を変えるだけ。
    if unsafe { libc::fcntl(r.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// カーソルの絵を読む (Xwayland のカーソルはいつも shm)。
fn read_cursor(p: &Pixels, hotspot: (i32, i32)) -> Option<Cursor> {
    use std::os::unix::fs::FileExt as _;
    let BufferKind::Shm { offset, stride, .. } = p.kind else { return None };
    let row = p.width.checked_mul(4)?;
    if p.width > CURSOR_MAX_SIDE || p.height > CURSOR_MAX_SIDE || stride < row {
        return None;
    }
    let file = std::fs::File::from(p.fds.first()?.try_clone().ok()?);
    let mut bgra = vec![0; stride as usize * (p.height.checked_sub(1)? as usize) + row as usize];
    file.read_exact_at(&mut bgra, u64::from(offset)).ok()?;
    if stride != row {
        bgra = bgra.chunks(stride as usize).flat_map(|line| &line[..row as usize]).copied().collect();
    }
    Some(Cursor::Image { width: p.width, height: p.height, hotspot, bgra })
}

/// エディタの X 窓の出し先。両方 `false` なら、GUI を生かしたまま隠す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub editor: EditorId,
    /// 自分の窓 (session の toplevel) として出す。
    pub window: bool,
    /// 本体の中へ絵を送る。
    pub panel: bool,
}

/// daw_gui へ送れる形の buffer の中身。
#[derive(Debug)]
pub(crate) struct Pixels {
    pub width: u32,
    pub height: u32,
    pub kind: BufferKind,
    pub fds: Vec<Arc<OwnedFd>>,
}

/// 本体へ出している窓 1 枚の、絵の貸し出しと描画待ち。
#[derive(Default)]
pub(crate) struct Mirror {
    /// daw_gui が写している途中の buffer。
    lent: Option<WlBuffer>,
    /// 貸している間に、もっと新しい絵が来た。
    behind: bool,
    /// 本体が出すのを待ち始めた時刻 (待っている callback は [`crate::popup::Win::frames`])。
    waiting_since: Option<Instant>,
}

/// daw_gui への口。
#[derive(Default)]
pub(crate) struct GuiLink {
    link: Option<(Link, RegistrationToken)>,
    path: Option<PathBuf>,
    /// 中身 (fd) を送り済みの buffer。
    sent: HashSet<u64>,
    timer_armed: bool,
    /// 続けて繋げなかった (記録は 1 回だけにする)。
    unreachable: bool,
    /// 本体の中のエディタの上のカーソル。
    cursor: Option<PanelCursor>,
    lock: Option<PanelLock>,
    /// 本体の中のエディタで押しているボタン。
    pressed: Vec<u32>,
    /// daw_gui が最後に言ってきた、キーを受けるエディタ。
    key_focus: Option<u32>,
    /// 返していない [`ToGui::CaughtUp`]。
    catch_up: Option<u64>,
}

/// プラグインがカーソルを固定している間。
struct PanelLock {
    surface: WlSurface,
    xid: u32,
    /// プラグインが最後にカーソルを戻した位置 (放すときに、そこへ置く)。
    hint: Option<(f64, f64)>,
    /// 手元のカーソルの位置 (固定の間は動かない)。プラグインが戻さなかったら、X のカーソルをここへ合わせる。
    real: (f64, f64),
}

/// Xwayland がカーソルに使っている surface と、最後の絵。
struct PanelCursor {
    surface: WlSurface,
    image: Option<Cursor>,
}

impl GuiLink {
    fn send(&self, msg: &ToGui, fds: &[Arc<OwnedFd>]) -> bool {
        let Some((link, _)) = &self.link else { return false };
        let raw: Vec<_> = fds.iter().map(|f| f.as_raw_fd()).collect();
        match link.send_or_cut(msg, &raw) {
            Ok(()) => true,
            Err(e) => {
                // 切れたことは、読む側 (HUP) が片付ける。
                warn!(%e, "daw_gui へ送れない");
                false
            }
        }
    }

    /// buffer が消えた。
    pub(crate) fn buffer_gone(&mut self, id: u64) {
        if self.sent.remove(&id) {
            self.send(&ToGui::BufferGone { id }, &[]);
        }
    }
}

/// 起動時に daw_gui の受け口へ繋ぐ (受け口が無ければ、本体の中には出せないだけ)。
pub(crate) fn connect(shell: &mut Shell) {
    shell.gui.path = std::env::var_os(SOCKET_ENV).map(PathBuf::from);
    shell.connect_gui();
}

impl Shell {
    fn connect_gui(&mut self) {
        let Some(path) = self.gui.path.clone() else { return };
        let opened = Link::connect(&path).and_then(|l| Ok((l.try_clone()?, l)));
        let (writer, reader) = match opened {
            Ok(l) => l,
            Err(e) => {
                if !std::mem::replace(&mut self.gui.unreachable, true) {
                    warn!(%e, path = %path.display(), "本体の中のエディタの口に繋げない");
                }
                self.reconnect_later();
                return;
            }
        };
        let source = match reader.as_fd().try_clone() {
            Ok(fd) => Generic::new(fd, Interest::READ, Mode::Level),
            Err(e) => {
                warn!(%e, "本体の中のエディタの口を複製できない");
                return;
            }
        };
        let mut buf = Vec::new();
        let inserted = self.handle.insert_source(source, move |_, _, shell| {
            loop {
                match reader.recv::<ToShell>(&mut buf, false) {
                    Ok((msg, _)) => shell.on_gui_message(msg),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                    Err(e) => {
                        info!(%e, "本体の中のエディタの口が閉じた");
                        shell.gui_link_lost();
                        return Ok(PostAction::Remove);
                    }
                }
            }
        });
        match inserted {
            Ok(token) => {
                info!("本体の中のエディタの口に繋いだ");
                self.gui.link = Some((writer, token));
                self.gui.unreachable = false;
                self.resend_all();
            }
            Err(e) => warn!(%e, "本体の中のエディタの口を loop に載せられない"),
        }
    }

    /// 口が切れた: 貸していた絵を取り戻し、待たせている描画を進め、少し待って繋ぎ直す。
    fn gui_link_lost(&mut self) {
        self.gui.link = None;
        self.gui.sent.clear();
        self.gui.lock = None;
        self.gui.key_focus = None;
        self.gui.catch_up = None;
        self.release_panel_buttons();
        self.panel_files_left();
        self.pointer_leave(InputSource::Panel);
        self.key_leave(InputSource::Panel);
        let mut cbs = Vec::new();
        for i in 0..self.wins.len() {
            self.take_back(i);
            let w = &mut self.wins[i];
            w.mirror.waiting_since = None;
            cbs.append(&mut w.frames);
        }
        self.defer_frames(cbs);
        self.reconnect_later();
    }

    fn reconnect_later(&self) {
        let _ = self.handle.insert_source(Timer::from_duration(RECONNECT), |_, _, shell| {
            shell.connect_gui();
            TimeoutAction::Drop
        });
    }

    fn on_gui_message(&mut self, msg: ToShell) {
        tracing::trace!(?msg, "from daw_gui");
        match msg {
            ToShell::Modifiers(m) => {
                if let Some(d) = &self.p.dmabuf {
                    d.restrict_modifiers(m);
                }
            }
            ToShell::Return { buffer } => self.buffer_returned(buffer),
            ToShell::Drawn { xid } => self.window_drawn(xid),
            ToShell::CatchUp { seq } => {
                // GL のエディタは、前の絵が出るまで次を描く所で止まる。plugin-main を待たせないよう、先に進める。
                self.release_panel_frames();
                self.link.send(crate::ShellEvent::CatchUp { seq });
            }
            ToShell::Resend => {
                self.gui.send(&ToGui::Resending, &[]);
                self.resend_all();
            }
            ToShell::Pointer(at) => self.panel_pointer(at),
            ToShell::Button { code, down: true } if self.pointer_source == InputSource::Panel => {
                self.gui.pressed.push(code);
                self.pointer_button(code, ButtonState::Pressed, now_ms());
                self.pointer_frame();
            }
            // 離したことは、入力元が自分の窓へ移った後でも通す。移るときに離し済みなら、もう要らない。
            ToShell::Button { code, down: false } => {
                if let Some(i) = self.gui.pressed.iter().position(|c| *c == code) {
                    self.gui.pressed.remove(i);
                    self.pointer_button(code, ButtonState::Released, now_ms());
                    self.pointer_frame();
                }
            }
            ToShell::Scroll { x, y } if self.pointer_source == InputSource::Panel => {
                self.panel_axis(AxisSource::Continuous, [(Axis::Horizontal, x, None), (Axis::Vertical, y, None)]);
            }
            ToShell::Wheel { x120, y120 } if self.pointer_source == InputSource::Panel => {
                let notch = |v: i32| (f64::from(v) / 120.0 * WHEEL_NOTCH, Some(v));
                let ((x, nx), (y, ny)) = (notch(x120), notch(y120));
                self.panel_axis(AxisSource::Wheel, [(Axis::Horizontal, x, nx), (Axis::Vertical, y, ny)]);
            }
            ToShell::Relative { delta, unaccel } if self.pointer_source == InputSource::Panel => {
                self.pointer_relative(delta, unaccel, u64::from(now_ms()) * 1000);
            }
            ToShell::KeyFocus { xid: Some(xid), held } => {
                self.gui.key_focus = Some(xid);
                self.close_panel_menus(Some(xid));
                let target = self.panel_window(xid);
                self.key_enter(InputSource::Panel, target, &held);
            }
            ToShell::KeyFocus { xid: None, .. } => {
                self.gui.key_focus = None;
                self.close_panel_menus(None);
                self.key_leave(InputSource::Panel);
            }
            ToShell::Key { code, down } if self.key_source == InputSource::Panel => {
                self.key(code, if down { KeyState::Pressed } else { KeyState::Released }, now_ms());
            }
            ToShell::KeyLocks { locked, group } => self.key_locks(locked, group),
            ToShell::PlacePopup { xid, at } => self.popup_configured(xid, at),
            ToShell::Clipboard(text) => self.panel_clipboard(text),
            ToShell::FilesEntered { xid, at, uris } => match self.panel_window(xid) {
                Some(x11) => self.panel_files_entered(x11, at, &uris),
                None => self.panel_files_left(),
            },
            ToShell::FilesMoved { at } => self.panel_files_moved(at),
            ToShell::FilesLeft => self.panel_files_left(),
            ToShell::FilesDropped => self.panel_files_dropped(),
            // 入力元が自分の窓へ移った後に届いた分。
            ToShell::Button { .. } | ToShell::Wheel { .. } | ToShell::Scroll { .. } | ToShell::Relative { .. } | ToShell::Key { .. } => {}
        }
    }

    fn panel_axis(&mut self, source: AxisSource, axes: [(Axis, f64, Option<i32>); 2]) {
        let mut frame = AxisFrame::new(InputTime::from_millis(now_ms())).source(source);
        for (axis, v, v120) in axes.into_iter().filter(|(_, v, _)| *v != 0.0) {
            frame = frame.value(axis, v);
            if let Some(n) = v120 {
                frame = frame.v120(axis, n);
            }
        }
        self.axis = Some(frame);
        self.pointer_frame();
    }

    /// 本体の中のエディタで押しているボタンを全部離す (離したことが、もう届かない / 遅れて届く)。
    pub(crate) fn release_panel_buttons(&mut self) {
        for code in std::mem::take(&mut self.gui.pressed) {
            self.pointer_button(code, ButtonState::Released, now_ms());
            self.pointer_frame();
        }
    }

    /// `editor` 以外のエディタが本体の中に開いているメニューを閉じる。自分の窓のメニューを親の compositor が閉じる
    /// (`popup_done`) のと同じで、エディタの外が押されたか、本体の窓が前面でなくなったときに来る。子から先に下ろす
    /// (親を先に下ろすと、まだ X で map されている子が出し直される)。
    fn close_panel_menus(&mut self, editor: Option<u32>) {
        let menus: Vec<u32> = self
            .wins
            .iter()
            .rev()
            .filter(|w| matches!(w.role, crate::popup::Role::InnerPopup { .. }) && Some(self.root_of(w.xid)) != editor)
            .map(|w| w.xid)
            .collect();
        for xid in menus {
            self.hide(xid);
        }
    }

    /// 自分の窓からキーが離れた。本体の中のエディタがもう受けているはずなら、そちらへ戻す (その知らせより後に、窓へ
    /// 届いていたキーをさばいていた)。
    pub(crate) fn return_keys_to_panel(&mut self) {
        if let Some(x11) = self.gui.key_focus.and_then(|xid| self.panel_window(xid)) {
            self.key_enter(InputSource::Panel, Some(x11), &[]);
        }
    }

    /// 本体の中に出している X 窓。
    fn panel_window(&self, xid: u32) -> Option<smithay::xwayland::X11Surface> {
        self.wins.iter().find(|w| w.xid == xid && w.panel).map(|w| w.x11.clone())
    }

    fn panel_pointer(&mut self, at: Option<(u32, (f64, f64))>) {
        let target = at.and_then(|(xid, at)| Some((self.panel_window(xid)?, at)));
        let Some((x11, (x, y))) = target else {
            self.pointer_leave(InputSource::Panel);
            return;
        };
        if self.pointer_source != InputSource::Panel || self.pointer_target.as_ref() != Some(&x11) {
            self.pointer_enter(InputSource::Panel, Some(x11));
        } else if let Some(lock) = self.gui.lock.as_mut().filter(|l| l.xid == x11.window_id()) {
            // 固定している間、X のカーソルは動きの量だけで動く。固定が本体に効く前の位置を渡すと、そこへ飛んだことになる。
            lock.real = (x, y);
            return;
        }
        self.pointer_motion(x, y, now_ms());
        self.pointer_frame();
    }

    /// 入れ子の窓がカーソルの絵を決めた (pointer が本体の中のエディタの上にある間)。
    pub(crate) fn panel_cursor_image(&mut self, image: CursorImageStatus) {
        let cursor = match image {
            CursorImageStatus::Hidden => Cursor::Hidden,
            CursorImageStatus::Named(_) => Cursor::Default,
            CursorImageStatus::Surface(surface) => {
                // 絵は続く commit で来る。同じ surface を使い回して commit が来ないときは、前の絵を出す。
                match self.gui.cursor.as_ref().filter(|c| c.surface == surface) {
                    Some(PanelCursor { image: Some(image), .. }) => image.clone(),
                    Some(_) => return,
                    None => {
                        self.gui.cursor = Some(PanelCursor { surface, image: None });
                        return;
                    }
                }
            }
        };
        self.ask(Ask::Cursor(cursor));
    }

    /// 本体の中のエディタのカーソルの surface の commit なら、絵を送って true を返す。
    pub(crate) fn panel_cursor_commit(&mut self, surface: &WlSurface, buffer: &Option<BufferAssignment>) -> bool {
        if self.pointer_source != InputSource::Panel || !self.gui.cursor.as_ref().is_some_and(|c| &c.surface == surface) {
            return false;
        }
        if let Some(BufferAssignment::NewBuffer(b)) = buffer {
            hold(b);
            let image = b.data::<BufRes>().and_then(|r| read_cursor(&r.pixels, crate::parent::cursor_hotspot(surface)));
            unhold(b);
            if let Some(image) = image {
                self.ask(Ask::Cursor(image.clone()));
                self.gui.cursor = Some(PanelCursor { surface: surface.clone(), image: Some(image) });
            }
        }
        true
    }

    fn ask(&self, ask: Ask) {
        self.gui.send(&ToGui::Ask(ask), &[]);
    }

    /// 本体の中のエディタがカーソルを固定した。
    pub(crate) fn panel_lock(&mut self, surface: &WlSurface) {
        let (Some(xid), Some(ptr)) = (self.win_of_nested(surface).map(|w| w.xid), self.seat.get_pointer()) else { return };
        let real = ptr.current_location();
        self.gui.lock = Some(PanelLock { surface: surface.clone(), xid, hint: None, real: (real.x, real.y) });
        self.ask(Ask::Lock);
    }

    pub(crate) fn panel_unlock(&mut self, surface: &WlSurface) {
        let Some(lock) = self.gui.lock.take_if(|l| &l.surface == surface) else { return };
        self.ask(Ask::Unlock { at: lock.hint.map(|at| (lock.xid, at)) });
        if lock.hint.is_some() {
            return;
        }
        // constraint を壊している途中なので、終わってから動かす。
        self.handle.insert_idle(move |shell| {
            let still_on = shell.pointer_target.as_ref().is_some_and(|t| t.window_id() == lock.xid);
            if shell.pointer_source == InputSource::Panel && still_on && shell.gui.lock.is_none() {
                shell.pointer_motion(lock.real.0, lock.real.1, now_ms());
                shell.pointer_frame();
            }
        });
    }

    pub(crate) fn panel_warp(&mut self, surface: &WlSurface, at: Point<f64, Logical>) {
        if let Some(lock) = self.gui.lock.as_mut().filter(|l| &l.surface == surface) {
            lock.hint = Some((at.x, at.y));
        }
    }

    /// 本体の中に出している popup が動いた (位置を送り直す)。
    pub(crate) fn announce_moved(&self, xid: u32) {
        if let Some(i) = self.wins.iter().position(|w| w.xid == xid && w.panel) {
            self.announce_panel(i);
        }
    }

    /// popup の X 窓が動いた。自分の窓を持たない popup は、その位置へ出し直す (session の xdg_popup は後から動かせない)。
    pub(crate) fn x_popup_moved(&mut self, xid: u32, geo: Rectangle<i32, Logical>) {
        let Some(i) = self.wins.iter().position(|w| w.xid == xid) else { return };
        let Some((parent, shown)) = self.wins[i].popup_place() else { return };
        let Some(pgeo) = self.wins.iter().find(|w| w.xid == parent).map(|w| w.x11.last_configure()) else { return };
        if (geo.loc.x - pgeo.loc.x, geo.loc.y - pgeo.loc.y) == shown {
            // こちらが動かした結果。置き場所を決め直すと、本体の側が画面の内へ寄せたのを打ち消し合い続ける。
            return;
        }
        let place = match self.wins[i].role {
            crate::popup::Role::InnerPopup { .. } => self.popup_place_for(&self.wins[i].x11, geo, parent, pgeo),
            _ => shown,
        };
        if let crate::popup::Role::InnerPopup { rel, .. } = &mut self.wins[i].role
            && std::mem::replace(rel, place) != place
        {
            self.announce_moved(xid);
        }
        // fcitx5 は打つたびに自分の決めた位置へ戻る。候補を押せるよう、X 窓は出している所に置き続ける。
        if crate::ime::is_ime(&self.wins[i].x11) {
            self.move_x_popup(xid, geo, pgeo, place);
        }
    }

    /// daw_gui のクリップボードの文字列を、X の CLIPBOARD として出す。
    fn panel_clipboard(&mut self, text: String) {
        self.sel.set_from_gui(text);
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(e) = xwm.new_selection(SelectionTarget::Clipboard, Some(TEXT_MIMES.map(String::from).to_vec()))
        {
            warn!(%e, "本体の clipboard を X へ知らせられない");
        }
    }

    /// 本体の中のエディタでコピーされた。文字列を読んで daw_gui へ送る (文字列以外は渡さない)。
    pub(crate) fn send_copy_to_gui(&mut self, mimes: &[String]) {
        let Some(mime) = TEXT_MIMES.iter().find(|m| mimes.iter().any(|x| x == *m)) else { return };
        let read = std::io::pipe().and_then(|(r, w)| {
            set_nonblocking(&r)?;
            if let Some(xwm) = self.xwm.as_mut() {
                xwm.send_selection(SelectionTarget::Clipboard, (*mime).into(), w.into()).map_err(std::io::Error::other)?;
            }
            Ok(r)
        });
        let reader = match read {
            Ok(r) => r,
            Err(e) => {
                warn!(%e, "X の clipboard を読めない");
                return;
            }
        };
        let mut bytes = Vec::new();
        let inserted = self.handle.insert_source(Generic::new(reader, Interest::READ, Mode::Level), move |_, r, shell| {
            use std::io::Read as _;
            let mut chunk = [0; 4096];
            match (&**r).read(&mut chunk) {
                // 持ち主が渡さなかった (空の文字列で、今のクリップボードを消さない)。
                Ok(0) if bytes.is_empty() => Ok(PostAction::Remove),
                Ok(0) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    shell.gui.send(&ToGui::Ask(Ask::Clipboard(text)), &[]);
                    Ok(PostAction::Remove)
                }
                Ok(n) if bytes.len() + n <= CLIPBOARD_MAX => {
                    bytes.extend_from_slice(&chunk[..n]);
                    Ok(PostAction::Continue)
                }
                Ok(_) => {
                    warn!(max = CLIPBOARD_MAX, "コピーした文字列が長すぎるので、本体へ渡さない");
                    Ok(PostAction::Remove)
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {
                    Ok(PostAction::Continue)
                }
                Err(e) => {
                    warn!(%e, "X の clipboard を読めない");
                    Ok(PostAction::Remove)
                }
            }
        });
        let token = match inserted {
            Ok(t) => t,
            Err(e) => {
                warn!(%e, "X の clipboard を読む source を足せない");
                return;
            }
        };
        // 応答しない持ち主を待ち続けない (読み終えていれば、もう無い source を外すだけ)。
        let _ = self.handle.insert_source(Timer::from_duration(COPY_TIMEOUT), move |_, _, shell| {
            shell.handle.remove(token);
            TimeoutAction::Drop
        });
    }

    /// 本体へ出している窓を全部、今の中身ごと送り直す。
    fn resend_all(&mut self) {
        for id in std::mem::take(&mut self.gui.sent) {
            self.gui.send(&ToGui::BufferGone { id }, &[]);
        }
        for i in 0..self.wins.len() {
            if self.wins[i].panel {
                self.take_back(i);
                self.announce_panel(i);
                self.lend_latest(i);
            }
        }
        self.reply_caught_up();
    }

    /// daw_gui へ「窓が出た」を送る。
    pub(crate) fn announce_panel(&self, i: usize) {
        let w = &self.wins[i];
        let (parent, at) = w.popup_place().map_or((None, (0, 0)), |(p, at)| (Some(p), at));
        let Some(editor) = self.route_of(w.xid).map(|r| r.editor) else { return };
        self.gui.send(&ToGui::Map { xid: w.xid, editor, parent, at }, &[]);
    }

    /// 本体へ出すのをやめる。
    pub(crate) fn retract_panel(&mut self, i: usize) {
        self.take_back(i);
        let w = &mut self.wins[i];
        w.mirror = Mirror::default();
        // 自分の窓にも出しているなら、そちらが返す。
        let cbs = if w.parent_surface().is_none() { std::mem::take(&mut w.frames) } else { Vec::new() };
        let xid = w.xid;
        // 固定したまま消えると、放す合図がもう来ない。
        if let Some(surface) = self.gui.lock.as_ref().filter(|l| l.xid == xid).map(|l| l.surface.clone()) {
            self.panel_unlock(&surface);
        }
        self.gui.send(&ToGui::Unmap { xid }, &[]);
        self.defer_frames(cbs);
        self.reply_caught_up();
    }

    /// 貸していた絵を取り戻す。
    fn take_back(&mut self, i: usize) {
        let Some(b) = self.wins[i].mirror.lent.take() else { return };
        unhold(&b);
        // もう壊れた buffer を最後の絵として貸していた。`destroyed` はもう来ない。
        if !b.is_alive()
            && let Some(data) = b.data::<BufRes>()
        {
            self.gui.buffer_gone(data.id);
        }
    }

    /// `xid` (popup なら一番上の親) の出し先。
    pub(crate) fn route_of(&self, xid: u32) -> Option<Route> {
        self.routes.get(&self.root_of(xid)).copied()
    }

    /// 出し先を決める / 変える。
    pub(crate) fn set_route(&mut self, xid: u32, route: Route) {
        let old = self.routes.insert(xid, route);
        let Some(i) = self.wins.iter().position(|w| w.xid == xid) else { return };
        if old.is_none_or(|o| o.window != route.window) {
            // 親側の surface の役割は変えられないので、下ろして出し直す (子の popup も一緒に)。
            let x11 = self.wins[i].x11.clone();
            self.hide(xid);
            self.try_show(&x11);
        } else if old.is_none_or(|o| o.panel != route.panel) {
            for i in 0..self.wins.len() {
                if self.wins[i].panel != route.panel && self.root_of(self.wins[i].xid) == xid {
                    self.wins[i].panel = route.panel;
                    if route.panel {
                        self.announce_panel(i);
                        self.lend_latest(i);
                    } else {
                        self.retract_panel(i);
                    }
                }
            }
        }
    }

    /// popup なら、一番上の親 (エディタの本体)。
    pub(crate) fn root_of(&self, mut xid: u32) -> u32 {
        while let Some((parent, _)) = self.wins.iter().find(|w| w.xid == xid).and_then(|w| w.popup_place()) {
            xid = parent;
        }
        xid
    }

    /// 最新の絵を貸す。まだ前の絵が返っていなければ、返ったときに送る。
    pub(crate) fn lend_latest(&mut self, i: usize) {
        let w = &mut self.wins[i];
        let Some(buf) = crate::nested::latest_buffer(&w.nested) else { return };
        if w.mirror.lent.is_some() {
            w.mirror.behind = true;
            return;
        }
        w.mirror.behind = false;
        let Some(data) = buf.data::<BufRes>() else { return };
        if !self.gui.sent.contains(&data.id) {
            let p = &data.pixels;
            let msg = ToGui::Buffer { id: data.id, width: p.width, height: p.height, kind: p.kind.clone() };
            if !self.gui.send(&msg, &p.fds) {
                return;
            }
            self.gui.sent.insert(data.id);
        }
        if self.gui.send(&ToGui::Commit { xid: w.xid, buffer: data.id }, &[]) {
            hold(&buf);
            w.mirror.lent = Some(buf);
        }
    }

    fn buffer_returned(&mut self, id: u64) {
        let lent = |w: &crate::popup::Win| {
            w.mirror.lent.as_ref().and_then(|b| b.data::<BufRes>()).is_some_and(|d| d.id == id)
        };
        let Some(i) = self.wins.iter().position(lent) else { return };
        self.take_back(i);
        if self.wins[i].mirror.behind {
            self.lend_latest(i);
        }
        self.reply_caught_up();
    }

    /// 本体が出すまで frame callback を待たせる。
    pub(crate) fn wait_drawn(&mut self, i: usize, cbs: Vec<WlCallback>) {
        if cbs.is_empty() {
            return;
        }
        if self.gui.link.is_none() {
            self.defer_frames(cbs);
            return;
        }
        let w = &mut self.wins[i];
        w.frames.extend(cbs);
        w.mirror.waiting_since.get_or_insert_with(Instant::now);
        self.arm_drawn_timeout();
    }

    fn arm_drawn_timeout(&mut self) {
        if std::mem::replace(&mut self.gui.timer_armed, true) {
            return;
        }
        let inserted = self.handle.insert_source(Timer::from_duration(DRAWN_TIMEOUT), |_, _, shell| {
            let mut late = Vec::new();
            let mut waiting = false;
            for w in &mut shell.wins {
                if let Some(t) = w.mirror.waiting_since {
                    if t.elapsed() >= DRAWN_TIMEOUT {
                        late.push(w.xid);
                    } else {
                        waiting = true;
                    }
                }
            }
            for xid in late {
                shell.window_drawn(xid);
            }
            if waiting {
                return TimeoutAction::ToDuration(DRAWN_TIMEOUT);
            }
            shell.gui.timer_armed = false;
            TimeoutAction::Drop
        });
        if let Err(e) = inserted {
            warn!(%e, "描画待ちの timer を仕掛けられない");
            self.gui.timer_armed = false;
        }
    }

    /// 本体の中のエディタの、待たせている描画を全部進める。
    fn release_panel_frames(&mut self) {
        let xids: Vec<u32> = self.wins.iter().filter(|w| w.panel).map(|w| w.xid).collect();
        for xid in xids {
            self.window_drawn(xid);
        }
        if let Err(e) = self.dh.flush_clients() {
            warn!(%e, "flush to Xwayland failed");
        }
    }

    /// 追いつかせる頼みのうち、プラグインの描画が済んだ。Xwayland は前の絵の frame callback が返るまで次の絵を出さないので、
    /// ここで返して、溜まっている分を出させる。(指示は入れ子の要求をさばく途中でも読むので、終わってから行う。)
    pub(crate) fn plugin_drew(&mut self, seq: u64) {
        self.handle.insert_idle(move |shell| {
            shell.dispatch_nested();
            shell.release_panel_frames();
            shell.link.send(crate::ShellEvent::Settle { seq });
            shell.run_again();
        });
    }

    /// Xwayland が絵を出し終えた。届いている分を本体へ送ってから、返事をする。
    pub(crate) fn caught_up(&mut self, seq: u64) {
        self.handle.insert_idle(move |shell| {
            shell.dispatch_nested();
            shell.gui.catch_up = Some(seq);
            shell.reply_caught_up();
            shell.run_again();
        });
    }

    /// 最新の絵を全部送ってあれば、[`ToGui::CaughtUp`] を返す (前の絵が貸し出し中なら、それが返って送った後)。
    fn reply_caught_up(&mut self) {
        if self.wins.iter().any(|w| w.panel && w.mirror.behind) {
            return;
        }
        if let Some(seq) = self.gui.catch_up.take() {
            self.gui.send(&ToGui::CaughtUp { seq }, &[]);
        }
    }

    /// `xid` の絵が画面に出た。待たせていた描画を進める。
    pub(crate) fn window_drawn(&mut self, xid: u32) {
        let Some(w) = self.wins.iter_mut().find(|w| w.xid == xid) else { return };
        w.mirror.waiting_since = None;
        let now = crate::shell::now_ms();
        for cb in w.frames.drain(..) {
            cb.done(now);
        }
    }
}
