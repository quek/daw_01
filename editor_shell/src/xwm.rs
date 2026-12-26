//! :N の XWM (smithay X11Wm) の handler。X の toplevel は :N の screen の中央に置く (JUCE がメニューを monitor の
//! 矩形で切り詰めるときの余裕が最大になる。§6.5)。

use std::os::fd::OwnedFd;

use smithay::utils::{Logical, Rectangle};
use smithay::wayland::selection::SelectionTarget;
use smithay::xwayland::xwm::{Reorder, ResizeEdge, WmWindowProperty, XwmId};
use smithay::xwayland::{X11Surface, X11Wm, XwmHandler};
use smithay_client_toolkit::reexports::protocols::xdg::shell::client::xdg_toplevel;
use tracing::warn;

use crate::popup::Role;
use crate::shell::Shell;

/// X の client が要求できる窓の一辺の上限 (X の座標は 16 bit)。
const MAX_X_SIZE: i32 = 32767;

impl XwmHandler for Shell {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm
            .as_mut()
            .expect("XWM は Ready の後にしか呼ばれない")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Err(e) = window.set_mapped(true) {
            warn!(%e, "X 窓を map できない");
            return;
        }
        let mut geo = window.last_configure();
        // メニュー類は client が置いた位置のまま (親側では popup として、その位置の差で出す)。
        if !self.positions_itself(&window) {
            let (sw, sh) = self.screen_size();
            geo.loc = (
                ((sw - geo.size.w) / 2).max(0),
                ((sh - geo.size.h) / 2).max(0),
            )
                .into();
        }
        if let Err(e) = window.configure(geo) {
            warn!(%e, "X 窓を置けない");
        }
    }

    fn map_window_notify(&mut self, _xwm: XwmId, window: X11Surface) {
        self.note_mapped(&window);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.note_mapped(&window);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let xid = window.window_id();
        self.mapped.retain(|&m| m != xid);
        self.hide(xid);
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let xid = window.window_id();
        self.mapped.retain(|&m| m != xid);
        self.hide(xid);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        // 大きさは認め、位置は動かさない (rootless の X の位置は WM が決める)。メニュー類だけは位置も認める。
        let mut geo = window.last_configure();
        if self.positions_itself(&window) {
            geo.loc.x = x.unwrap_or(geo.loc.x);
            geo.loc.y = y.unwrap_or(geo.loc.y);
        }
        if let Some(w) = w {
            geo.size.w = i32::try_from(w).unwrap_or(i32::MAX).min(MAX_X_SIZE);
        }
        if let Some(h) = h {
            geo.size.h = i32::try_from(h).unwrap_or(i32::MAX).min(MAX_X_SIZE);
        }
        let _ = window.configure(geo);
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        self.x_popup_moved(window.window_id(), geometry);
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        match property {
            WmWindowProperty::Title => self.update_title(window.window_id()),
            WmWindowProperty::NormalHints => self.update_size_hints(window.window_id()),
            _ => {}
        }
    }

    fn resize_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32, edge: ResizeEdge) {
        let (Some(seat), Some(serial)) = (self.p.wl_seat.clone(), self.p.button_serial) else {
            return;
        };
        if let Some(Role::Toplevel(w)) = self.wins.iter().find(|w| w.x11 == window).map(|w| &w.role)
        {
            w.resize(&seat, serial, map_edge(edge));
        }
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        let (Some(seat), Some(serial)) = (self.p.wl_seat.clone(), self.p.button_serial) else {
            return;
        };
        if let Some(Role::Toplevel(w)) = self.wins.iter().find(|w| w.x11 == window).map(|w| &w.role)
        {
            w.move_(&seat, serial);
        }
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, selection: SelectionTarget) -> bool {
        selection == SelectionTarget::Clipboard
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if selection == SelectionTarget::Clipboard {
            self.x_reads_parent_selection(mime_type, fd);
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if selection == SelectionTarget::Clipboard {
            self.x_clipboard_changed(Some(mime_types));
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        if selection == SelectionTarget::Clipboard {
            self.x_clipboard_changed(None);
        }
    }
}

impl Shell {
    fn note_mapped(&mut self, window: &X11Surface) {
        let xid = window.window_id();
        if !self.mapped.contains(&xid) {
            self.mapped.push(xid);
        }
        self.try_show(window);
    }
}

fn map_edge(edge: ResizeEdge) -> xdg_toplevel::ResizeEdge {
    use xdg_toplevel::ResizeEdge as E;
    match edge {
        ResizeEdge::Top => E::Top,
        ResizeEdge::Bottom => E::Bottom,
        ResizeEdge::Left => E::Left,
        ResizeEdge::Right => E::Right,
        ResizeEdge::TopLeft => E::TopLeft,
        ResizeEdge::TopRight => E::TopRight,
        ResizeEdge::BottomLeft => E::BottomLeft,
        ResizeEdge::BottomRight => E::BottomRight,
    }
}
