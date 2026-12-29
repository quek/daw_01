//! エディタの容れ物 (`crate::editor_window`) と、プラグインの子窓の間の、キーボードの focus の受け渡し。
//!
//! WM が focus を渡す先は容れ物なので、ほかの窓へ移って戻ると、プラグインの入力欄は focus を失ったままになる。ここで、離れる前に
//! focus を持っていた子孫の窓へ戻す。**1 度も focus を取っていないプラグインへは渡さない**
//! (容れ物が focus を持つ間は、X の規則どおり、ポインタが子窓の上にあるときだけ子窓へ届く)。
//!
//! 戻すのは、**今も容れ物が focus を持っているときだけ**。plugin-main が忙しかった間に届いた古い event で、先に focus を取った
//! メニューや別のエディタから取り返さない。
//!
//! あわせて、XEmbed の規格 (`_XEMBED_INFO` を持つ子窓へ `_XEMBED` の ClientMessage を送る。CLAP `gui.h` と VST3
//! `kPlatformTypeX11EmbedWindowID` が前提にする) のうち、埋め込んだこと・窓の activation・focus の出入りを知らせる。

use std::cell::{Cell, RefCell};

use x11rb::connection::Connection;
use x11rb::cookie::VoidCookie;
use x11rb::errors::ConnectionError;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, FocusInEvent, InputFocus, MapState, NotifyDetail, NotifyMode,
    Window,
};
use x11rb::rust_connection::RustConnection;

use crate::editor_dnd::{MAX_DEPTH, property, send};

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

/// 容れ物 1 つの focus の状態。
pub struct EditorFocus {
    container: Window,
    atoms: Atoms,
    /// 最後に focus を持っていた子孫の窓。
    holder: Cell<Option<Window>>,
    /// 子孫が手放した focus を 1 回返した。もう 1 度手放したら、プラグインの意思とみなす (押し付け合いを続けない)。
    reclaimed: Cell<bool>,
    /// XEmbed を話す子窓 (`EMBEDDED_NOTIFY` を送った物)。
    embedded: RefCell<Vec<Window>>,
    /// そのうち、`FOCUS_IN` を送ったままの物。
    told_focus: Cell<Option<Window>>,
}

impl EditorFocus {
    pub fn new(container: Window, atoms: Atoms) -> Self {
        Self {
            container,
            atoms,
            holder: Cell::default(),
            reclaimed: Cell::default(),
            embedded: RefCell::default(),
            told_focus: Cell::default(),
        }
    }

    /// `window` の `FocusIn` / `FocusOut` を受けるか。
    pub fn watches(&self, window: Window) -> bool {
        window == self.container || self.holder.get() == Some(window)
    }

    /// 新しい子窓のうち XEmbed を話す物に、埋め込んだことを知らせる。
    pub fn announce(&self, conn: &RustConnection) {
        let tree = conn.query_tree(self.container).ok().and_then(|c| c.reply().ok());
        let mut children = tree.map(|t| t.children).unwrap_or_default();
        children.retain(|&w| matches!(property(conn, w, self.atoms._XEMBED_INFO, AtomEnum::ANY), Ok(Some(_))));
        let known = self.embedded.replace(children.clone());
        for &w in children.iter().filter(|w| !known.contains(w)) {
            self.tell(conn, w, EMBEDDED_NOTIFY, self.container);
        }
    }

    /// [`Self::watches`] の窓に届いた `FocusIn` (`gained`) / `FocusOut`。
    pub fn handle(&self, conn: &RustConnection, e: &FocusInEvent, gained: bool) {
        // キーの grab に伴う出入りと、ポインタの位置に伴う出入りは、窓を移ったのではない。
        let by_pointer = matches!(e.detail, NotifyDetail::POINTER | NotifyDetail::POINTER_ROOT | NotifyDetail::NONE);
        if by_pointer || matches!(e.mode, NotifyMode::GRAB | NotifyMode::UNGRAB) {
            return;
        }
        match (gained, e.detail) {
            // 見ている窓から focus が出た: 中の別の窓へ移ったなら、そちらを見る。
            _ if e.event != self.container => self.follow(conn),
            // 子孫が focus を取った。
            (false, NotifyDetail::INFERIOR) => self.follow(conn),
            // focus が子孫から容れ物へ移った: 見えなくなった窓が手放した (`RevertToParent`)、プラグインが自分で返した、または、
            // WM が focus を渡し直した。
            (true, NotifyDetail::INFERIOR) => {
                if self.reclaimed.replace(true) || !self.restore(conn) {
                    self.watch(conn, None);
                }
            }
            // 外から来た。
            (true, _) => {
                self.announce(conn);
                self.tell_all(conn, WINDOW_ACTIVATE);
                self.restore(conn);
            }
            // 外へ出た。
            (false, _) => {
                self.reclaimed.set(false);
                self.tell_focus(conn, None);
                self.tell_all(conn, WINDOW_DEACTIVATE);
            }
        }
        let _ = conn.flush();
    }

    /// 今 focus を持つ窓が容れ物の子孫なら覚える (外の窓なら、前に覚えた窓のまま)。
    fn follow(&self, conn: &RustConnection) {
        if let Some(w) = focused(conn)
            && let Some(child) = self.child_with(conn, w)
        {
            self.watch(conn, Some(w));
            self.tell_focus(conn, Some(child));
        }
    }

    /// 容れ物が持つ focus を、覚えた窓へ戻す。`false` = 覚えた窓が無い・もう使えない。
    fn restore(&self, conn: &RustConnection) -> bool {
        let Some(w) = self.holder.get() else { return false };
        let attributes = conn.get_window_attributes(w).ok().and_then(|c| c.reply().ok());
        if attributes.is_none_or(|a| a.map_state != MapState::VIEWABLE) || self.child_with(conn, w).is_none() {
            self.watch(conn, None);
            return false;
        }
        if focused(conn) == Some(self.container) {
            ignore(conn.set_input_focus(InputFocus::PARENT, w, x11rb::CURRENT_TIME));
        } else {
            self.follow(conn);
        }
        true
    }

    /// 覚える窓を替える。中で focus が別の窓へ移ったことは容れ物には届かないので、その窓の `FocusOut` を受ける。
    fn watch(&self, conn: &RustConnection, holder: Option<Window>) {
        if holder.is_none() {
            self.tell_focus(conn, None);
        }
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

    /// `w` かその先祖のうち、容れ物のすぐ下の窓。`w` が容れ物の子孫でなければ `None`。
    fn child_with(&self, conn: &RustConnection, mut w: Window) -> Option<Window> {
        for _ in 0..MAX_DEPTH {
            let parent = conn.query_tree(w).ok()?.reply().ok()?.parent;
            if parent == self.container {
                return Some(w);
            }
            if parent == x11rb::NONE {
                return None;
            }
            w = parent;
        }
        None
    }

    /// focus のある子窓が替わったことを、XEmbed を話す物へ知らせる。
    fn tell_focus(&self, conn: &RustConnection, child: Option<Window>) {
        let child = child.filter(|w| self.embedded.borrow().contains(w));
        let old = self.told_focus.replace(child);
        if old == child {
            return;
        }
        for (w, message) in [(old, FOCUS_OUT), (child, FOCUS_IN)] {
            if let Some(w) = w {
                self.tell(conn, w, message, 0);
            }
        }
    }

    fn tell_all(&self, conn: &RustConnection, message: u32) {
        for &w in &*self.embedded.borrow() {
            self.tell(conn, w, message, 0);
        }
    }

    /// `_XEMBED` のメッセージ (`[時刻, 番号, detail, data1, data2]`。detail / data2 (= 版) は 0 で足りるものだけ送る)。
    fn tell(&self, conn: &RustConnection, w: Window, message: u32, data1: u32) {
        ignore(send(conn, w, w, self.atoms._XEMBED, [x11rb::CURRENT_TIME, message, 0, data1, 0]));
    }
}

fn focused(conn: &RustConnection) -> Option<Window> {
    conn.get_input_focus().ok()?.reply().ok().map(|r| r.focus)
}

/// 相手はプラグインの窓なので、いつ消えてもおかしくない。失敗は見ない。
fn ignore(sent: Result<VoidCookie<'_, RustConnection>, ConnectionError>) {
    if let Ok(cookie) = sent {
        cookie.ignore_error();
    }
}
