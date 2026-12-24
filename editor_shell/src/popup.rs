//! 親側に出している X 窓の表 (toplevel と popup) と、popup の木の規則 (§6.4)。
//!
//! 破ると接続 B の致命的なエラー (= 全エディタが閉じる) になるので、親側の surface を作る / 壊すのはここだけ。
//! 1. X の unmap / destroy は、まずその子孫の popup を上から順に壊してから自分を壊す。まだ map されている子孫は
//!    作り直す。
//! 2. compositor が popup を動かしたら、X 窓もそこへ動かし直す。
//! 3. anchor rect は親の window geometry の中へ寄せ、残りの差分は offset で出す。
//! 4. 親がまだ map されていない override-redirect 窓は、親の map まで保留する。

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as NestedSurface;
use smithay::utils::{Logical, Rectangle};
use smithay::xwayland::X11Surface;
use smithay_client_toolkit::reexports::client::protocol::wl_surface;
use smithay_client_toolkit::reexports::protocols::xdg::shell::client::xdg_positioner;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgPositioner;
use smithay_client_toolkit::shell::xdg::XdgSurface as _;
use smithay_client_toolkit::shell::xdg::popup::Popup;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowDecorations};
use tracing::warn;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{AtomEnum, ConfigureWindowAux, ConnectionExt as _};

use crate::EDITOR_APP_ID;
use crate::shell::Shell;
use crate::wire_str::{TITLE_MAX, wire_str};

x11rb::atom_manager! {
    /// 窓の型の判定 ([`Shell::positions_itself`]) に使う atom。
    pub(crate) MenuAtoms: MenuAtomsCookie {
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_MENU,
        _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
        _NET_WM_WINDOW_TYPE_COMBO,
        _NET_WM_WINDOW_TYPE_TOOLTIP,
    }
}

pub(crate) enum Role {
    Toplevel(Window),
    Popup {
        popup: Popup,
        /// 親の X 窓。
        parent: u32,
        /// 親の左上からの位置 (最後に X へ反映したもの)。
        rel: (i32, i32),
    },
}

/// 親側に出している X 窓 1 枚。
pub(crate) struct Win {
    pub xid: u32,
    pub x11: X11Surface,
    pub nested: NestedSurface,
    pub role: Role,
    /// 親側の最初の configure を受けた (中身を流してよい)。
    pub configured: bool,
    /// 親側へ buffer を 1 度でも流した (= 親側で map されている。popup の親になれる)。
    pub has_content: bool,
    /// compositor が最後に指定した toplevel の大きさ。同じ大きさの configure の再送 (niri は focus が変わるたびに送る)
    /// を「ユーザーのリサイズ」と読まないために覚える。
    pub last_configured_size: Option<(i32, i32)>,
}

impl Win {
    pub fn parent_surface(&self) -> &wl_surface::WlSurface {
        match &self.role {
            Role::Toplevel(w) => w.wl_surface(),
            Role::Popup { popup, .. } => popup.wl_surface(),
        }
    }

    fn xdg_surface(
        &self,
    ) -> &smithay_client_toolkit::reexports::protocols::xdg::shell::client::xdg_surface::XdgSurface
    {
        match &self.role {
            Role::Toplevel(w) => w.xdg_surface(),
            Role::Popup { popup, .. } => popup.xdg_surface(),
        }
    }

    pub fn is_window(&self, window: &Window) -> bool {
        matches!(&self.role, Role::Toplevel(w) if w == window)
    }

    pub fn is_popup(&self, p: &Popup) -> bool {
        matches!(&self.role, Role::Popup { popup, .. } if popup.wl_surface() == p.wl_surface())
    }

    fn popup_parent(&self) -> Option<u32> {
        match &self.role {
            Role::Popup { parent, .. } => Some(*parent),
            Role::Toplevel(_) => None,
        }
    }
}

impl Shell {
    /// map 済みで wl_surface が分かった X 窓を、親側に出す (まだ出していなければ)。
    pub(crate) fn try_show(&mut self, x11: &X11Surface) {
        let xid = x11.window_id();
        if self.wins.iter().any(|w| w.xid == xid) || !self.mapped.contains(&xid) {
            return;
        }
        let Some(nested) = x11.wl_surface() else {
            return;
        };
        if self.positions_itself(x11) {
            self.show_popup(x11, nested);
        } else {
            self.show_toplevel(x11, nested);
        }
    }

    /// 位置を自分で決める窓 (= 親側では popup にする): override-redirect か、_NET_WM_WINDOW_TYPE にメニュー類を含む
    /// managed 窓。LSP Plugins のメニューは managed で、型を `NORMAL, MENU, POPUP_MENU` の順に並べる。smithay の
    /// `X11Surface::window_type` は最初に分かった型 (NORMAL) しか返さないので、リスト全体を自分で読む。
    pub(crate) fn positions_itself(&self, x11: &X11Surface) -> bool {
        x11.is_override_redirect() || self.is_menu_like(x11.window_id())
    }

    fn is_menu_like(&self, xid: u32) -> bool {
        let (Some(conn), Some(a)) = (&self.x_conn, &self.menu_atoms) else {
            return false;
        };
        let reply =
            match conn.get_property(false, xid, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, 0, 32) {
                Ok(cookie) => cookie.reply(),
                Err(e) => Err(e.into()),
            };
        let reply = match reply {
            Ok(r) => r,
            Err(e) => {
                warn!(%e, xid, "_NET_WM_WINDOW_TYPE を読めない");
                return false;
            }
        };
        let menu = [
            a._NET_WM_WINDOW_TYPE_MENU,
            a._NET_WM_WINDOW_TYPE_POPUP_MENU,
            a._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
            a._NET_WM_WINDOW_TYPE_COMBO,
            a._NET_WM_WINDOW_TYPE_TOOLTIP,
        ];
        reply
            .value32()
            .is_some_and(|mut types| types.any(|t| menu.contains(&t)))
    }

    /// 親側で toplevel として出している X 窓か (popup ではない)。
    pub(crate) fn is_toplevel(&self, xid: u32) -> bool {
        self.wins
            .iter()
            .any(|w| w.xid == xid && w.popup_parent().is_none())
    }

    fn show_toplevel(&mut self, x11: &X11Surface, nested: NestedSurface) {
        let qh = self.p.qh.clone();
        let surface = self.p.compositor.create_surface(&qh);
        let window = self
            .p
            .xdg
            .create_window(surface, WindowDecorations::RequestServer, &qh);
        // 親付けは最初の commit の前 (mutter の `is_valid_child`。§7.1 の R05 / R06)。
        if let Some(owner) = &self.owner {
            owner.set_parent_of(window.wl_surface());
        }
        window.set_title(wire_str(x11.title(), TITLE_MAX));
        window.set_app_id(EDITOR_APP_ID);
        apply_size_hints(&window, x11);
        window.commit();
        self.wins.push(Win {
            xid: x11.window_id(),
            x11: x11.clone(),
            nested,
            role: Role::Toplevel(window),
            configured: false,
            has_content: false,
            last_configured_size: None,
        });
    }

    fn show_popup(&mut self, x11: &X11Surface, nested: NestedSurface) {
        let geo = x11.last_configure();
        let Some(parent_idx) = self.popup_parent_of(x11, &geo) else {
            // 規則 4: 親が map されるまで保留する。
            if !self.pending_popups.iter().any(|p| p == x11) {
                self.pending_popups.push(x11.clone());
            }
            return;
        };
        let parent = &self.wins[parent_idx];
        let pgeo = parent.x11.last_configure();
        let rel = (geo.loc.x - pgeo.loc.x, geo.loc.y - pgeo.loc.y);
        tracing::debug!(
            xid = x11.window_id(),
            ?geo,
            parent = parent.xid,
            ?pgeo,
            ?rel,
            "show popup"
        );
        let Ok(positioner) = XdgPositioner::new(&self.p.xdg) else {
            warn!("xdg_positioner を作れない");
            return;
        };
        set_positioner(
            &positioner,
            rel,
            (geo.size.w, geo.size.h),
            (pgeo.size.w, pgeo.size.h),
        );
        let qh = self.p.qh.clone();
        let surface = self.p.compositor.create_surface(&qh);
        let popup = match Popup::from_surface(
            Some(parent.xdg_surface()),
            &positioner,
            &qh,
            surface,
            &self.p.xdg,
        ) {
            Ok(p) => p,
            Err(e) => {
                warn!(%e, "xdg_popup を作れない");
                return;
            }
        };
        popup.wl_surface().commit();
        let parent_xid = parent.xid;
        self.wins.push(Win {
            xid: x11.window_id(),
            x11: x11.clone(),
            nested,
            role: Role::Popup {
                popup,
                parent: parent_xid,
                rel,
            },
            configured: false,
            has_content: false,
            last_configured_size: None,
        });
    }

    /// popup の親: WM_TRANSIENT_FOR が入れ子で map されている窓を指していればそれ (サブメニュー → 親メニュー)。
    /// まだ親側に出ていなければ None (保留)。指していなければ [`Self::popup_parent_for`]。
    fn popup_parent_of(&self, x11: &X11Surface, geo: &Rectangle<i32, Logical>) -> Option<usize> {
        match x11.is_transient_for() {
            Some(t) if self.mapped.contains(&t) => {
                self.wins.iter().position(|w| w.xid == t && w.has_content)
            }
            _ => self.popup_parent_for(geo),
        }
    }

    /// popup の親: 重なっている一番上の popup、無ければ直近に hover / focus した toplevel、それも無ければ最後の
    /// toplevel。どれも親側で map 済み (has_content) のものに限る。
    fn popup_parent_for(&self, geo: &Rectangle<i32, Logical>) -> Option<usize> {
        let mapped = |w: &&Win| w.has_content;
        let overlapping = self
            .wins
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, w)| mapped(w))
            .find(|(_, w)| w.popup_parent().is_some() && w.x11.last_configure().overlaps(*geo))
            .map(|(i, _)| i);
        overlapping
            .or_else(|| {
                let last = self.last_toplevel?;
                self.wins
                    .iter()
                    .position(|w| w.xid == last && w.popup_parent().is_none() && w.has_content)
            })
            .or_else(|| {
                self.wins
                    .iter()
                    .rposition(|w| w.popup_parent().is_none() && w.has_content)
            })
    }

    /// 規則 1: X 窓を親側から下ろす。子孫の popup を上 (後から作ったもの) から順に壊してから自分を壊し、
    /// まだ X で map されている子孫は作り直す。
    pub(crate) fn hide(&mut self, xid: u32) {
        // 押したまま下ろされる窓の release は届かない (押下の状態が固着しないよう、daw_gui へ離したと知らせる)。
        if self.held_button.is_some()
            && self
                .pointer_target
                .as_ref()
                .is_some_and(|t| t.window_id() == xid)
        {
            self.link
                .send(crate::ShellEvent::EditorPointer { down: false });
        }
        let mut doomed = vec![xid];
        // wins は作った順。子は親より後ろにいるので、前から 1 回なめれば推移的に集まる。
        for w in &self.wins {
            if let Some(p) = w.popup_parent()
                && doomed.contains(&p)
                && !doomed.contains(&w.xid)
            {
                doomed.push(w.xid);
            }
        }
        // 窓と一緒に surface も壊すので、その surface への leave は届かないことがある (押していたキーが固着する)。
        if self.key_focus_in(&doomed) {
            self.drop_key_focus();
        }
        let mut survivors = Vec::new();
        for i in (0..self.wins.len()).rev() {
            if doomed.contains(&self.wins[i].xid) {
                let w = self.wins.remove(i);
                if w.xid != xid {
                    survivors.push(w.x11.clone());
                }
                drop(w);
            }
        }
        self.pending_popups.retain(|p| p.window_id() != xid);
        if self.last_toplevel == Some(xid) {
            self.last_toplevel = None;
        }
        for x11 in survivors.into_iter().rev() {
            self.try_show(&x11);
        }
    }

    /// 親が map されたので、保留していた popup を出し直す。
    pub(crate) fn retry_pending_popups(&mut self) {
        for x11 in std::mem::take(&mut self.pending_popups) {
            self.try_show(&x11);
        }
    }

    /// 規則 2: compositor が popup を (画面の端で) ずらしたら、X 窓もそこへ動かす (hover の位置がずれないように)。
    pub(crate) fn popup_configured(&mut self, xid: u32, pos: (i32, i32)) {
        let Some(w) = self.wins.iter_mut().find(|w| w.xid == xid) else {
            return;
        };
        let Role::Popup { parent, rel, .. } = &mut w.role else {
            return;
        };
        tracing::debug!(xid, ?pos, ?rel, "popup configured");
        if *rel == pos {
            return;
        }
        tracing::debug!(xid, ?pos, ?rel, "popup moved by compositor");
        *rel = pos;
        let parent = *parent;
        let Some(pgeo) = self
            .wins
            .iter()
            .find(|w| w.xid == parent)
            .map(|w| w.x11.last_configure())
        else {
            return;
        };
        let aux = ConfigureWindowAux::new()
            .x(pgeo.loc.x + pos.0)
            .y(pgeo.loc.y + pos.1);
        if let Some(conn) = &self.x_conn
            && let Err(e) = conn.configure_window(xid, &aux).map(|_| conn.flush())
        {
            warn!(%e, "popup の X 窓を動かせない");
        }
    }

    /// 親の toplevel が compositor から大きさを指定された (tile など)。大きさを変えられる X 窓だけ従わせる。
    pub(crate) fn resize_toplevel(&mut self, xid: u32, w: i32, h: i32) {
        let Some(win) = self.wins.iter_mut().find(|win| win.xid == xid) else {
            return;
        };
        // 同じ大きさの再送は何も変えない。プラグインが自分で変えた大きさ (Zoom など) を押し戻してしまう。
        if win.last_configured_size.replace((w, h)) == Some((w, h)) {
            return;
        }
        let x11 = win.x11.clone();
        let fixed = matches!((x11.min_size(), x11.max_size()), (Some(a), Some(b)) if a == b);
        let mut geo = x11.last_configure();
        if fixed || (geo.size.w, geo.size.h) == (w, h) {
            return;
        }
        geo.size = (w, h).into();
        // :N の screen の中央に置き直す (JUCE がメニューを monitor の矩形で切り詰めるときの余裕を保つ。§6.5)。
        let (sw, sh) = self.screen_size();
        geo.loc = (((sw - w) / 2).max(0), ((sh - h) / 2).max(0)).into();
        tracing::debug!(xid, ?geo, "resize toplevel");
        if let Err(e) = x11.configure(geo) {
            warn!(%e, "X 窓の大きさを変えられない");
        }
    }

    /// title の変更を親へ写す。
    pub(crate) fn update_title(&mut self, xid: u32) {
        if let Some(Win {
            role: Role::Toplevel(w),
            x11,
            ..
        }) = self.wins.iter().find(|w| w.xid == xid)
        {
            w.set_title(wire_str(x11.title(), TITLE_MAX));
        }
    }

    /// WM_NORMAL_HINTS の変更を親へ写す。
    pub(crate) fn update_size_hints(&mut self, xid: u32) {
        if let Some(Win {
            role: Role::Toplevel(w),
            x11,
            ..
        }) = self.wins.iter().find(|w| w.xid == xid)
        {
            apply_size_hints(w, x11);
        }
    }
}

fn set_positioner(p: &XdgPositioner, rel: (i32, i32), size: (i32, i32), parent: (i32, i32)) {
    use xdg_positioner::{Anchor, ConstraintAdjustment as C, Gravity};
    p.set_size(size.0.max(1), size.1.max(1));
    // 規則 3: anchor rect は親の window geometry の外に出せない。
    let ay = rel.1.clamp(0, (parent.1 - 1).max(0));
    // 親の右 (左) に丸ごと出る popup (サブメニュー) は、親の幅いっぱいの anchor rect の右端 (左端) に付ける。
    // 画面の端からはみ出したら FlipX で親の反対側へ折り返す (Slide だけだと親に重なる)。
    let (ax, aw, anchor, gravity) = if rel.0 >= parent.0 {
        (0, parent.0.max(1), Anchor::TopRight, Gravity::BottomRight)
    } else if rel.0 + size.0 <= 0 {
        (0, parent.0.max(1), Anchor::TopLeft, Gravity::BottomLeft)
    } else {
        (
            rel.0.clamp(0, (parent.0 - 1).max(0)),
            1,
            Anchor::TopLeft,
            Gravity::BottomRight,
        )
    };
    p.set_anchor_rect(ax, ay, aw, 1);
    p.set_anchor(anchor);
    p.set_gravity(gravity);
    let ox = match anchor {
        Anchor::TopRight => rel.0 - (ax + aw),
        _ if gravity == Gravity::BottomLeft => rel.0 + size.0 - ax,
        _ => rel.0 - ax,
    };
    p.set_offset(ox, rel.1 - ay);
    p.set_constraint_adjustment(C::FlipX | C::SlideX | C::SlideY);
}

fn apply_size_hints(window: &Window, x11: &X11Surface) {
    let to = |s: smithay::utils::Size<i32, Logical>| (s.w.max(0) as u32, s.h.max(0) as u32);
    tracing::debug!(min = ?x11.min_size(), max = ?x11.max_size(), "toplevel size hints");
    window.set_min_size(x11.min_size().map(to));
    window.set_max_size(x11.max_size().map(to));
}
