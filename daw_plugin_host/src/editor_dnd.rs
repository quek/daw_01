//! エディタの容れ物の窓に来た XDND を、プラグインの子窓へ中継する。
//!
//! 入れ子の compositor (smithay の XWM) はドラッグを top-level にだけ届ける。プラグインの画面は容れ物
//! (`editor_window` の top-level) の**子窓**で、`XdndAware` を名乗るのもその子窓 (JUCE / Redux など) なので、
//! 容れ物が受け手として名乗り、カーソルの下の子窓へ渡す。子窓から見たドラッグ元は容れ物になる: 子窓の返事
//! (`XdndStatus` / `XdndFinished`) は容れ物に届き、それを本当のドラッグ元へ返す。中身の受け渡しは中継しない
//! (子窓が `XdndSelection` の持ち主から直に受け取る)。

use std::cell::RefCell;

use x11rb::NONE;
use x11rb::connection::Connection;
use x11rb::cookie::VoidCookie;
use x11rb::errors::{ConnectionError, ReplyOrIdError};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageData, ClientMessageEvent, ConnectionExt as _, EventMask, PropMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// 名乗る / 話す XDND の版。
const XDND_VERSION: u32 = 5;
/// これより古い受け手は形式が違う。
const XDND_MIN_VERSION: u32 = 3;
/// 子窓を辿る深さの上限 (辿る間に木が変わっても終わるように)。
pub(crate) const MAX_DEPTH: usize = 32;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        XdndAware,
        XdndProxy,
        XdndTypeList,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
    }
}

/// 受け手の子窓。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    /// `XdndAware` の窓 (メッセージの `window` 欄)。
    window: Window,
    /// メッセージの送り先 (`XdndProxy` があれば proxy)。
    dest: Window,
    version: u32,
}

/// 容れ物 1 つの上を通っているドラッグ (同時に 1 つ)。
struct Drag {
    container: Window,
    source: Window,
    /// 受けた `XdndEnter` の data (子窓へ入るたびに、ドラッグ元と版を書き換えて送る)。
    enter: [u32; 5],
    target: Option<Target>,
    /// 子窓の最後の `XdndStatus` が受けると言ったか。
    accepted: bool,
    /// 子窓の最後の `XdndStatus` の action。
    action: Atom,
}

pub(crate) struct DndRelay {
    atoms: Atoms,
    drag: RefCell<Option<Drag>>,
}

impl DndRelay {
    pub(crate) fn new(conn: &RustConnection) -> Result<Self, ReplyOrIdError> {
        Ok(Self { atoms: Atoms::new(conn)?.reply()?, drag: RefCell::new(None) })
    }

    /// 容れ物を XDND の受け手として名乗らせる。
    pub(crate) fn announce(&self, conn: &RustConnection, container: Window) -> Result<(), ConnectionError> {
        conn.change_property32(PropMode::REPLACE, container, self.atoms.XdndAware, AtomEnum::ATOM, &[XDND_VERSION])?;
        Ok(())
    }

    /// 容れ物に来た ClientMessage が XDND のものなら中継する。
    pub(crate) fn handle(&self, conn: &RustConnection, root: Window, e: &ClientMessageEvent) {
        if e.format != 32 {
            return;
        }
        if let Err(err) = self.relay(conn, root, e) {
            tracing::warn!(error = %err, "relaying a drag to the plugin's window failed");
        }
        let _ = conn.flush();
    }

    fn relay(&self, conn: &RustConnection, root: Window, e: &ClientMessageEvent) -> Result<(), ReplyOrIdError> {
        let a = &self.atoms;
        let data = e.data.as_data32();
        let mut slot = self.drag.borrow_mut();
        if e.type_ == a.XdndEnter {
            // ドラッグ元が Leave を送らずに消えていれば、前の子窓は中にいると思ったまま。
            if let Some(mut old) = slot.take() {
                self.leave(conn, &mut old)?;
            }
            if data[1] & 1 != 0
                && let Err(err) = self.copy_type_list(conn, data[0], e.window)
            {
                tracing::warn!(error = %err, "reading the types of a drag failed");
            }
            *slot = Some(Drag { container: e.window, source: data[0], enter: data, target: None, accepted: false, action: NONE });
            return Ok(());
        }
        let Some(drag) = slot.as_mut().filter(|d| d.container == e.window) else { return Ok(()) };
        // 子窓からの返事。
        if e.type_ == a.XdndStatus || e.type_ == a.XdndFinished {
            let Some(target) = drag.target.filter(|t| t.window == data[0] || t.dest == data[0]) else {
                return Ok(()); // 出たあとの子窓の遅れた返事。
            };
            let mut reply = [drag.container, data[1], data[2], data[3], data[4]];
            if e.type_ == a.XdndStatus {
                drag.accepted = data[1] & 1 != 0;
                drag.action = data[4];
            } else if target.version < 5 {
                // `XdndFinished` の「受けた」と action は版 5 から。容れ物は 5 を名乗るので補う (drop は受けると言った子窓にしか渡さない)。
                (reply[1], reply[2]) = (1, drag.action);
            }
            send(conn, drag.source, drag.source, e.type_, reply)?;
            if e.type_ == a.XdndFinished {
                *slot = None;
            }
            return Ok(());
        }
        if data[0] != drag.source {
            return Ok(());
        }
        if e.type_ == a.XdndPosition {
            let at = ((data[2] >> 16) as u16 as i16, data[2] as u16 as i16);
            // 辿る間に子窓が消えても、ドラッグ元には必ず返事をする (返事が無いと次の位置も drop も来ない)。
            let under = self.target_at(conn, root, drag.container, at).unwrap_or_else(|err| {
                tracing::debug!(error = %err, "looking up the plugin's window under a drag failed");
                None
            });
            if under != drag.target {
                self.leave(conn, drag)?;
                drag.target = under;
                if let Some(t) = under {
                    tracing::info!(window = format!("{:#x}", t.window), "drag entered the plugin's window");
                    let version = (drag.enter[1] >> 24).min(t.version);
                    let flags = (version << 24) | (drag.enter[1] & 1);
                    let enter = [drag.container, flags, drag.enter[2], drag.enter[3], drag.enter[4]];
                    send(conn, t.dest, t.window, a.XdndEnter, enter)?;
                }
            }
            match drag.target {
                Some(t) => send(conn, t.dest, t.window, e.type_, [drag.container, data[1], data[2], data[3], data[4]])?,
                // 受ける窓が無い所。ドラッグ元は返事を待っている。
                None => send(conn, drag.source, drag.source, a.XdndStatus, [drag.container, 0, 0, 0, NONE])?,
            };
        } else if e.type_ == a.XdndLeave {
            self.leave(conn, drag)?;
            *slot = None;
        } else if e.type_ == a.XdndDrop {
            tracing::info!(accepted = drag.accepted, has_target = drag.target.is_some(), "drag dropped on the plugin editor");
            if let Some(t) = drag.target.filter(|_| drag.accepted) {
                send(conn, t.dest, t.window, e.type_, [drag.container, data[1], data[2], data[3], data[4]])?;
            } else {
                self.leave(conn, drag)?;
                send(conn, drag.source, drag.source, a.XdndFinished, [drag.container, 0, NONE, 0, 0])?;
                *slot = None;
            }
        }
        Ok(())
    }

    fn leave(&self, conn: &RustConnection, drag: &mut Drag) -> Result<(), ConnectionError> {
        drag.accepted = false;
        match drag.target.take() {
            Some(t) => send(conn, t.dest, t.window, self.atoms.XdndLeave, [drag.container, 0, 0, 0, 0]).map(drop),
            None => Ok(()),
        }
    }

    /// 4 つ以上の型は、ドラッグ元の窓の `XdndTypeList` にある。子窓はドラッグ元 = 容れ物から読む。
    fn copy_type_list(&self, conn: &RustConnection, from: Window, to: Window) -> Result<(), ReplyOrIdError> {
        let list = conn.get_property(false, from, self.atoms.XdndTypeList, AtomEnum::ATOM, 0, 1024)?.reply()?;
        let types: Vec<u32> = list.value32().map(Iterator::collect).unwrap_or_default();
        conn.change_property32(PropMode::REPLACE, to, self.atoms.XdndTypeList, AtomEnum::ATOM, &types)?;
        Ok(())
    }

    /// root 座標 `at` の下の、`XdndAware` を持つ一番深い子孫。
    fn target_at(
        &self,
        conn: &RustConnection,
        root: Window,
        container: Window,
        at: (i16, i16),
    ) -> Result<Option<Target>, ReplyOrIdError> {
        let mut found = None;
        let mut window = container;
        for _ in 0..MAX_DEPTH {
            let child = conn.translate_coordinates(root, window, at.0, at.1)?.reply()?.child;
            if child == NONE {
                break;
            }
            // proxy は、proxy 自身も自分を指す `XdndProxy` を持つときだけ有効 (規約。無ければ古い残骸)。
            let proxy = property(conn, child, self.atoms.XdndProxy, AtomEnum::WINDOW)?;
            let dest = match proxy {
                Some(p) if property(conn, p, self.atoms.XdndProxy, AtomEnum::WINDOW).ok().flatten() == Some(p) => p,
                _ => child,
            };
            if let Some(version) = property(conn, dest, self.atoms.XdndAware, AtomEnum::ATOM)?
                && version >= XDND_MIN_VERSION
            {
                found = Some(Target { window: child, dest, version });
            }
            window = child;
        }
        Ok(found)
    }
}

pub(crate) fn property(conn: &RustConnection, window: Window, name: Atom, kind: AtomEnum) -> Result<Option<u32>, ReplyOrIdError> {
    let reply = conn.get_property(false, window, name, kind, 0, 1)?.reply()?;
    Ok(reply.value32().and_then(|mut v| v.next()))
}

pub(crate) fn send(
    conn: &RustConnection,
    dest: Window,
    window: Window,
    type_: Atom,
    data: [u32; 5],
) -> Result<VoidCookie<'_, RustConnection>, ConnectionError> {
    let event = ClientMessageEvent::new(32, window, type_, ClientMessageData::from(data));
    conn.send_event(false, dest, EventMask::NO_EVENT, event)
}
