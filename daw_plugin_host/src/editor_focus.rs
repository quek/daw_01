//! エディタの容れ物 (`crate::editor_window`) と、プラグインの子窓の間の、キーボードの focus の受け渡し。
//!
//! WM が focus を渡す先は容れ物なので、ほかの窓へ移って戻ると、プラグインの入力欄は focus を失ったままになる。ここで、離れる前に
//! focus を持っていた子孫の窓へ戻す。**1 度も focus を取っていないプラグインへは渡さない**
//! (容れ物が focus を持つ間は、X の規則どおり、ポインタが子窓の上にあるときだけ子窓へ届く)。
//!
//! あわせて、XEmbed の規格 (`_XEMBED_INFO` を持つ子窓へ `_XEMBED` の ClientMessage を送る。CLAP `gui.h` と VST3
//! `kPlatformTypeX11EmbedWindowID` が前提にする) のうち、埋め込んだこと・窓の activation・focus の出入りを知らせる。

use std::cell::{Cell, RefCell};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask, InputFocus, MapState, NotifyDetail,
    NotifyMode, Window,
};
use x11rb::rust_connection::RustConnection;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _XEMBED,
        _XEMBED_INFO,
    }
}

/// XEmbed のメッセージの番号。
const EMBEDDED_NOTIFY: u32 = 0;
const WINDOW_ACTIVATE: u32 = 1;
const WINDOW_DEACTIVATE: u32 = 2;
const FOCUS_IN: u32 = 4;
const FOCUS_OUT: u32 = 5;

/// 子孫の窓をたどる深さの上限。
const MAX_DEPTH: usize = 32;

/// 容れ物 1 つの focus の状態。
#[derive(Default)]
pub struct EditorFocus {
    /// 最後に focus を持っていた子孫の窓。
    holder: Cell<Option<Window>>,
    /// `EMBEDDED_NOTIFY` を送った子窓。
    embedded: RefCell<Vec<Window>>,
}

/// 容れ物か、[`EditorFocus`] が見ている窓に届いた `FocusIn` / `FocusOut`。
pub struct FocusEvent {
    pub window: Window,
    pub gained: bool,
    pub detail: NotifyDetail,
    pub mode: NotifyMode,
}

impl EditorFocus {
    /// `window` の `FocusIn` / `FocusOut` を受けるか (`container` = 自分の容れ物)。
    pub fn watches(&self, container: Window, window: Window) -> bool {
        window == container || self.holder.get() == Some(window)
    }

    /// `_XEMBED_INFO` を持つ子窓に、埋め込んだことを (1 回だけ) 知らせる。戻り値 = その子窓の全部。
    pub fn announce(&self, conn: &RustConnection, atoms: Atoms, container: Window) -> Vec<Window> {
        let tree = conn.query_tree(container).ok().and_then(|c| c.reply().ok());
        let mut children = tree.map(|t| t.children).unwrap_or_default();
        children.retain(|&w| speaks_xembed(conn, atoms, w));
        let mut embedded = self.embedded.borrow_mut();
        for &w in children.iter().filter(|w| !embedded.contains(w)) {
            send(conn, atoms, w, EMBEDDED_NOTIFY, container);
        }
        embedded.clone_from(&children);
        children
    }

    pub fn handle(&self, conn: &RustConnection, atoms: Atoms, container: Window, e: &FocusEvent) {
        // キーの grab に伴う出入りは、窓を移ったのではない。
        if matches!(e.mode, NotifyMode::GRAB | NotifyMode::UNGRAB) {
            return;
        }
        match (e.gained, e.detail) {
            // 見ている窓から focus が出た: 中の別の窓へ移ったなら、そちらを見る。
            _ if e.window != container => self.follow(conn, container),
            // 子孫が focus を手放した (`RevertToParent` を含む)。
            (true, NotifyDetail::INFERIOR) => self.watch(conn, None),
            // 子孫が focus を取った。
            (false, NotifyDetail::INFERIOR) => self.follow(conn, container),
            // 外から来た。
            (true, detail) => {
                let children = self.announce(conn, atoms, container);
                if detail == NotifyDetail::NONLINEAR_VIRTUAL {
                    self.follow(conn, container);
                } else {
                    self.restore(conn, container);
                }
                for w in children {
                    send(conn, atoms, w, WINDOW_ACTIVATE, 0);
                    if self.holder.get().is_some_and(|h| is_inside(conn, h, w)) {
                        send(conn, atoms, w, FOCUS_IN, 0);
                    }
                }
            }
            // 外へ出た。
            (false, _) => {
                for &w in &*self.embedded.borrow() {
                    send(conn, atoms, w, FOCUS_OUT, 0);
                    send(conn, atoms, w, WINDOW_DEACTIVATE, 0);
                }
            }
        }
        let _ = conn.flush();
    }

    /// 今 focus を持つ窓が容れ物の子孫なら覚える (外の窓なら、前に覚えた窓のまま)。
    fn follow(&self, conn: &RustConnection, container: Window) {
        let focus = conn.get_input_focus().ok().and_then(|c| c.reply().ok()).map(|r| r.focus);
        if let Some(w) = focus.filter(|&w| w != container && is_inside(conn, w, container)) {
            self.watch(conn, Some(w));
        }
    }

    /// 覚えた窓へ focus を戻す。もう無い・見えない窓なら忘れる。
    fn restore(&self, conn: &RustConnection, container: Window) {
        let Some(w) = self.holder.get() else { return };
        let viewable = conn.get_window_attributes(w).ok().and_then(|c| c.reply().ok()).is_some_and(|a| a.map_state == MapState::VIEWABLE);
        if viewable && is_inside(conn, w, container) {
            ignore(conn.set_input_focus(InputFocus::PARENT, w, x11rb::CURRENT_TIME));
        } else {
            self.watch(conn, None);
        }
    }

    /// 覚える窓を替える。中で focus が別の窓へ移ったことは容れ物には届かないので、その窓の `FocusOut` を受ける。
    fn watch(&self, conn: &RustConnection, holder: Option<Window>) {
        let old = self.holder.replace(holder);
        if old == holder {
            return;
        }
        for (w, mask) in [(old, EventMask::NO_EVENT), (holder, EventMask::FOCUS_CHANGE)] {
            if let Some(w) = w {
                ignore(conn.change_window_attributes(w, &ChangeWindowAttributesAux::new().event_mask(mask)));
            }
        }
    }
}

/// `w` が `ancestor` かその子孫か。
fn is_inside(conn: &RustConnection, mut w: Window, ancestor: Window) -> bool {
    for _ in 0..MAX_DEPTH {
        if w == ancestor {
            return true;
        }
        let Some(tree) = conn.query_tree(w).ok().and_then(|c| c.reply().ok()) else { return false };
        if tree.parent == x11rb::NONE {
            return false;
        }
        w = tree.parent;
    }
    false
}

fn speaks_xembed(conn: &RustConnection, atoms: Atoms, w: Window) -> bool {
    let info = conn.get_property(false, w, atoms._XEMBED_INFO, AtomEnum::ANY, 0, 2).ok().and_then(|c| c.reply().ok());
    info.is_some_and(|p| p.value_len > 0)
}

/// `_XEMBED` のメッセージ (`[時刻, 番号, detail, data1, data2]`。detail / data2 (= 版) は 0 で足りるものだけ送る)。
fn send(conn: &RustConnection, atoms: Atoms, w: Window, message: u32, data1: u32) {
    let event = ClientMessageEvent::new(32, w, atoms._XEMBED, [x11rb::CURRENT_TIME, message, 0, data1, 0]);
    ignore(conn.send_event(false, w, EventMask::NO_EVENT, event));
}

/// 相手はプラグインの窓なので、いつ消えてもおかしくない。失敗は見ない。
fn ignore(sent: Result<x11rb::cookie::VoidCookie<'_, RustConnection>, x11rb::errors::ConnectionError>) {
    if let Ok(cookie) = sent {
        cookie.ignore_error();
    }
}
