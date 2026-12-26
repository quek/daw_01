//! 接続 B (session の compositor) 側。X の toplevel 1 枚ごとに xdg_toplevel、override-redirect 1 枚ごとに
//! xdg_popup を持ち、configure / close / frame / cursor を入れ子へ写す。

use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as NestedSurface;
use smithay::wayland::compositor::with_states;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::globals::{BindError, GlobalList};
use smithay_client_toolkit::reexports::client::protocol::{
    wl_callback, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    self, WpCursorShapeDeviceV1,
};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::cursor_shape::CursorShapeManager;
use smithay_client_toolkit::data_device_manager::DataDeviceManagerState;
use smithay_client_toolkit::data_device_manager::data_device::DataDevice;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::popup::{Popup, PopupConfigure, PopupHandler};
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use tracing::warn;

use crate::input::{KbData, PtrData};
use crate::shell::Shell;
use crate::shm::ParentShm;

smithay_client_toolkit::delegate_dispatch2!(Shell);
delegate_registry!(Shell);

/// 接続 B の状態。
pub(crate) struct Parent {
    pub conn: Connection,
    pub qh: QueueHandle<Shell>,
    registry: RegistryState,
    pub compositor: CompositorState,
    pub xdg: XdgShell,
    pub shm: wl_shm::WlShm,
    /// 親の pointer-constraints / relative-pointer (無い compositor では素通しをしない)。
    pub(crate) constraints: smithay_client_toolkit::seat::pointer_constraints::PointerConstraintsState,
    relative: smithay_client_toolkit::seat::relative_pointer::RelativePointerState,
    pub(crate) relative_ptr: Option<crate::constraints::RelativePtr>,
    pub(crate) lock: Option<crate::constraints::ParentLock>,
    /// 親の dmabuf (v4 以上と feedback があるときだけ。GL のエディタを GPU で描かせる)。
    pub(crate) dmabuf: Option<crate::dmabuf::ParentDmabuf>,
    seat: SeatState,
    outputs: OutputState,
    cursor_shape: Option<CursorShapeManager>,
    pub pointer: Option<wl_pointer::WlPointer>,
    shape_device: Option<WpCursorShapeDeviceV1>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub wl_seat: Option<wl_seat::WlSeat>,
    /// 親の wl_data_device_manager (無い compositor では D&D の橋渡しをしない)。
    pub(crate) data_devices: Option<DataDeviceManagerState>,
    /// 親の seat の data device (D&D の enter / drop を受ける。§8.1)。
    pub data_device: Option<DataDevice>,
    /// 直近の pointer の enter の serial (set_cursor に要る)。
    pub enter_serial: Option<u32>,
    /// 直近のボタン押下の serial (move / resize の request に要る)。
    pub button_serial: Option<u32>,
    /// 親の pointer が乗っている、自分の窓。
    pub pointer_on: Option<smithay::xwayland::X11Surface>,
    /// 親の keyboard の focus がある、自分の窓。
    pub keyboard_on: Option<smithay::xwayland::X11Surface>,
    cursor: Option<RelayedCursor>,
    /// 親の keyboard の直近の serial (clipboard の `set_selection` に要る。focus が無い間は古いまま)。
    pub kb_serial: Option<u32>,
    /// xdg-foreign v2 の importer (§7.1)。
    pub importer: Option<smithay_client_toolkit::reexports::protocols::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2>,
}

/// 入れ子の cursor surface と、それを写す親の surface。
struct RelayedCursor {
    nested: NestedSurface,
    surface: wl_surface::WlSurface,
    /// 親が出したら返す frame callback。
    frames: Vec<WlCallback>,
}

impl Parent {
    pub fn bind(
        conn: Connection,
        globals: &GlobalList,
        qh: QueueHandle<Shell>,
    ) -> Result<Self, BindError> {
        let compositor = CompositorState::bind(globals, &qh)?;
        let xdg = XdgShell::bind(globals, &qh)?;
        let shm = globals.bind(&qh, 1..=1, ParentShm)?;
        let importer = crate::foreign::bind_importer(globals, &qh);
        let dmabuf = crate::dmabuf::ParentDmabuf::bind(globals, &qh);
        let constraints =
            smithay_client_toolkit::seat::pointer_constraints::PointerConstraintsState::bind(
                globals, &qh,
            );
        let relative = smithay_client_toolkit::seat::relative_pointer::RelativePointerState::bind(
            globals, &qh,
        );
        Ok(Self {
            seat: SeatState::new(globals, &qh),
            outputs: OutputState::new(globals, &qh),
            registry: RegistryState::new(globals),
            cursor_shape: CursorShapeManager::bind(globals, &qh).ok(),
            data_devices: DataDeviceManagerState::bind(globals, &qh).ok(),
            data_device: None,
            conn,
            qh,
            compositor,
            xdg,
            shm,
            constraints,
            relative,
            relative_ptr: None,
            lock: None,
            dmabuf,
            pointer: None,
            shape_device: None,
            keyboard: None,
            wl_seat: None,
            enter_serial: None,
            button_serial: None,
            pointer_on: None,
            keyboard_on: None,
            cursor: None,
            importer,
            kb_serial: None,
        })
    }

    /// 最初の output の論理サイズと refresh (mHz)。
    pub fn first_output_mode(&self) -> Option<(i32, i32, i32)> {
        let out = self.outputs.outputs().next()?;
        let info = self.outputs.info(&out)?;
        let mode = info.modes.iter().find(|m| m.current)?;
        let (w, h) = info.logical_size.unwrap_or(mode.dimensions);
        Some((w, h, mode.refresh_rate))
    }

    /// 入れ子の cursor を親の pointer に写す。戻り値は、使わなくなった cursor が返せずにいた frame callback
    /// (呼び出し側が進める。失うと Xwayland が次のカーソルを出さなくなる)。
    #[must_use]
    pub fn set_cursor(&mut self, image: &CursorImageStatus) -> Vec<WlCallback> {
        let (Some(pointer), Some(serial)) = (self.pointer.clone(), self.enter_serial) else {
            return Vec::new();
        };
        let old = match (image, &self.cursor) {
            (CursorImageStatus::Surface(nested), Some(c)) if &c.nested == nested => None,
            _ => self.cursor.take(),
        };
        match image {
            CursorImageStatus::Hidden => pointer.set_cursor(serial, None, 0, 0),
            CursorImageStatus::Named(_) => {
                // Xwayland は名前付きの cursor を使わない (X の cursor は bitmap)。既定の形に戻すだけ。
                if let Some(dev) = &self.shape_device {
                    dev.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
                }
            }
            CursorImageStatus::Surface(nested) => {
                let cursor = self.cursor.get_or_insert_with(|| RelayedCursor {
                    nested: nested.clone(),
                    surface: self.compositor.create_surface(&self.qh),
                    frames: Vec::new(),
                });
                let (hx, hy) = cursor_hotspot(nested);
                pointer.set_cursor(serial, Some(&cursor.surface), hx, hy);
            }
        }
        old.map_or_else(Vec::new, |c| {
            c.surface.destroy();
            c.frames
        })
    }

    /// 入れ子の cursor surface の commit なら、親の cursor surface へ写して true を返す。
    pub fn relay_cursor_commit(
        &mut self,
        nested: &NestedSurface,
        buffer: Option<&smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer>,
        cbs: Vec<WlCallback>,
    ) -> Result<(), Vec<WlCallback>> {
        let Some(cursor) = self.cursor.as_mut().filter(|c| &c.nested == nested) else {
            return Err(cbs);
        };
        let p = &cursor.surface;
        if let Some(b) = buffer {
            crate::shm::attach_to_parent(b, p);
        }
        p.damage_buffer(0, 0, i32::MAX, i32::MAX);
        if !cbs.is_empty() {
            p.frame(&self.qh, FrameData::Cursor);
            cursor.frames.extend(cbs);
        }
        p.commit();
        if let (Some(pointer), Some(serial)) = (&self.pointer, self.enter_serial) {
            let (hx, hy) = cursor_hotspot(nested);
            pointer.set_cursor(serial, Some(p), hx, hy);
        }
        Ok(())
    }

    pub fn is_cursor_surface(&self, nested: &NestedSurface) -> bool {
        self.cursor.as_ref().is_some_and(|c| &c.nested == nested)
    }
}

pub(crate) fn cursor_hotspot(surface: &NestedSurface) -> (i32, i32) {
    with_states(surface, |s| {
        s.data_map
            .get::<CursorImageSurfaceData>()
            .map(|d| {
                let h = d.lock().unwrap().hotspot;
                (h.x, h.y)
            })
            .unwrap_or((0, 0))
    })
}

/// 親の frame callback。done を入れ子の callback 群へ写す。callback はカーソル ([`RelayedCursor`]) と窓
/// ([`crate::popup::Win`]) が持つ: 親の surface を先に壊すと done はもう来ないので、壊す側が進められるように。
pub(crate) enum FrameData {
    Cursor,
    Window(u32),
}

impl Dispatch2<wl_callback::WlCallback, Shell> for FrameData {
    fn event(
        &self,
        shell: &mut Shell,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            match self {
                Self::Cursor => {
                    let frames = shell.p.cursor.as_mut().map(|c| std::mem::take(&mut c.frames)).unwrap_or_default();
                    frames.iter().filter(|cb| cb.is_alive()).for_each(|cb| cb.done(callback_data));
                }
                Self::Window(xid) => shell.window_drawn(*xid),
            }
        }
    }
}

impl ProvidesRegistryState for Shell {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.p.registry
    }
    registry_handlers![OutputState, SeatState];
}

impl OutputHandler for Shell {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.p.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.sync_output_from_parent();
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.sync_output_from_parent();
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl SeatHandler for Shell {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.p.seat
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        self.p.wl_seat = Some(seat.clone());
        if self.p.data_device.is_none()
            && let Some(m) = &self.p.data_devices
        {
            self.p.data_device = Some(m.get_data_device(qh, &seat));
        }
        if cap == Capability::Pointer && self.p.pointer.is_none() {
            let pointer = seat.get_pointer(qh, PtrData);
            self.p.shape_device = self
                .p
                .cursor_shape
                .as_ref()
                .map(|m| m.get_shape_device(&pointer, qh));
            self.p.relative_ptr = self.p.relative.get_relative_pointer(&pointer, qh).ok();
            self.p.pointer = Some(pointer);
        }
        if cap == Capability::Keyboard && self.p.keyboard.is_none() {
            self.p.keyboard = Some(seat.get_keyboard(qh, KbData));
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer
            && let Some(p) = self.p.pointer.take()
        {
            if let Some(d) = self.p.shape_device.take() {
                d.destroy();
            }
            p.release();
        }
        if cap == Capability::Keyboard
            && let Some(k) = self.p.keyboard.take()
        {
            k.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for Shell {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl WindowHandler for Shell {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if let Some(w) = self.wins.iter().find(|w| w.is_window(window))
            && let Err(e) = w.x11.close()
        {
            warn!(%e, "WM_DELETE_WINDOW を送れない");
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        let Some(w) = self.wins.iter_mut().find(|w| w.is_window(window)) else {
            return;
        };
        w.configured = true;
        let xid = w.xid;
        if let (Some(cw), Some(ch)) = configure.new_size {
            self.resize_toplevel(xid, cw.get() as i32, ch.get() as i32);
        }
        self.flush_win(xid);
    }
}

impl PopupHandler for Shell {
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        popup: &Popup,
        config: PopupConfigure,
    ) {
        let Some(w) = self.wins.iter_mut().find(|w| w.is_popup(popup)) else {
            return;
        };
        w.configured = true;
        let xid = w.xid;
        self.popup_configured(xid, config.position);
        self.flush_win(xid);
    }

    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        if let Some(xid) = self.wins.iter().find(|w| w.is_popup(popup)).map(|w| w.xid) {
            self.hide(xid);
        }
    }
}
