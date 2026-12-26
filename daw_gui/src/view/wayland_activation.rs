//! Wayland で本体窓を前面へ出す (docs/plan_wayland_native.md §7.4)。
//!
//! winit 0.31 の Wayland の `focus_window` は何もしない。前面化は `xdg_activation_v1` の token を本体の
//! `wl_surface` に使う他にない。token は 2 つ目の起動が持つ (launcher が環境変数 `XDG_ACTIVATION_TOKEN` で渡す)
//! ので、socket で本体へ運ぶ。本体は winit の `wl_display` の上に **自分専用の EventQueue** を張り、
//! `activate` を 1 つ送るだけにする (`wl_seat` も serial の追跡も持たない)。
//!
//! FFI 境界: ポインタは null を検査する。接続は `activate` の中だけで生き、winit の display より長生きしない。

use std::ffi::c_void;

use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;

/// 両方の用途 (activation と export) が使う、何も持たない state。export だけ handle を受ける。
#[derive(Default)]
struct Nop {
    handle: Option<String>,
}

impl Dispatch<WlRegistry, GlobalListContents> for Nop {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationV1, ()> for Nop {
    fn event(
        _: &mut Self,
        _: &XdgActivationV1,
        _: <XdgActivationV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// winit の `wl_display` の上に、自分専用の EventQueue を張る。
///
/// # Safety
/// `display` は生きている winit の `wl_display*` で、返す値より長く生きる。
///
/// # Errors
/// null、registry を読めないとき。
pub unsafe fn connect<S>(display: *mut c_void) -> Result<(Connection, GlobalList, EventQueue<S>), String>
where
    S: Dispatch<WlRegistry, GlobalListContents> + 'static,
{
    if display.is_null() {
        return Err("wl_display が null".into());
    }
    // SAFETY: 呼び出し側の約束。
    let backend = unsafe { wayland_client::backend::Backend::from_foreign_display(display.cast()) };
    let conn = Connection::from_backend(backend);
    let (globals, queue) = registry_queue_init::<S>(&conn).map_err(|e| format!("registry: {e}"))?;
    Ok((conn, globals, queue))
}

/// 本体窓 (`surface`) を `token` で前面へ出す。
///
/// # Safety
/// `display` / `surface` は生きている winit の窓の `wl_display*` / `wl_surface*` で、この呼び出しの間
/// 破棄されない (呼び出し側が窓を持ったまま同期で呼ぶ)。
///
/// # Errors
/// null、`xdg_activation_v1` が無い、送信に失敗したとき。
pub unsafe fn activate(display: *mut c_void, surface: *mut c_void, token: &str) -> Result<(), String> {
    if surface.is_null() {
        return Err("wl_surface が null".into());
    }
    // SAFETY: 呼び出し側の約束 (関数の Safety)。
    let (conn, globals, mut queue) = unsafe { connect::<Nop>(display) }?;
    let qh = queue.handle();
    let activation: XdgActivationV1 =
        globals.bind(&qh, 1..=1, ()).map_err(|e| format!("xdg_activation_v1 が無い: {e}"))?;
    // SAFETY: 同上。surface は winit の `wl_surface*`。
    let id = unsafe {
        wayland_client::backend::ObjectId::from_ptr(WlSurface::interface(), surface.cast())
            .map_err(|e| format!("wl_surface: {e}"))?
    };
    let surface = WlSurface::from_id(&conn, id).map_err(|e| format!("wl_surface: {e}"))?;
    activation.activate(token.to_owned(), &surface);
    queue.roundtrip(&mut Nop::default()).map_err(|e| format!("roundtrip: {e}"))?;
    activation.destroy();
    conn.flush().map_err(|e| format!("flush: {e}"))
}

impl Dispatch<ZxdgExporterV2, ()> for Nop {
    fn event(_: &mut Self, _: &ZxdgExporterV2, _: <ZxdgExporterV2 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZxdgExportedV2, ()> for Nop {
    fn event(state: &mut Self, _: &ZxdgExportedV2, event: zxdg_exported_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            state.handle = Some(handle);
        }
    }
}

/// 本体の toplevel の xdg-foreign v2 の export。**生きている間だけ handle が有効**なので、本体窓と同じ寿命で持つ。
/// エディタの子窓 (plugin_host の入れ子 compositor) が `import_toplevel(handle)` で親にする (§7.1)。
pub struct MainExport {
    handle: String,
    exported: ZxdgExportedV2,
    _queue: EventQueue<Nop>,
}

impl MainExport {
    /// # Safety
    /// [`activate`] と同じ (生きている winit の窓の `wl_display*` / `wl_surface*`。この値より長く生きること)。
    ///
    /// # Errors
    /// null、`zxdg_exporter_v2` が無い、handle が届かないとき。
    pub unsafe fn new(display: *mut c_void, surface: *mut c_void) -> Result<Self, String> {
        if surface.is_null() {
            return Err("wl_surface が null".into());
        }
        // SAFETY: 呼び出し側の約束。
        let (conn, globals, mut queue) = unsafe { connect::<Nop>(display) }?;
        let qh = queue.handle();
        let exporter: ZxdgExporterV2 =
            globals.bind(&qh, 1..=1, ()).map_err(|e| format!("zxdg_exporter_v2 が無い: {e}"))?;
        // SAFETY: 同上。
        let id = unsafe {
            wayland_client::backend::ObjectId::from_ptr(WlSurface::interface(), surface.cast())
                .map_err(|e| format!("wl_surface: {e}"))?
        };
        let surface = WlSurface::from_id(&conn, id).map_err(|e| format!("wl_surface: {e}"))?;
        let exported = exporter.export_toplevel(&surface, &qh, ());
        let mut state = Nop::default();
        queue.roundtrip(&mut state).map_err(|e| format!("roundtrip: {e}"))?;
        exporter.destroy();
        let handle = state.handle.ok_or("export の handle が届かない")?;
        Ok(Self { handle, exported, _queue: queue })
    }

    #[must_use]
    pub fn handle(&self) -> &str {
        &self.handle
    }
}

impl Drop for MainExport {
    fn drop(&mut self) {
        self.exported.destroy();
    }
}

/// Wayland のとき、本体窓を xdg-foreign v2 で export する (エディタの親にする handle。§7.1)。X11 / Windows は `None`。
pub fn export_main_window(window: &daw_ui_platform::WinitWindow) -> Option<MainExport> {
    use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle};
    if !crate::display_backend::DisplayBackend::selected().is_wayland() {
        return None;
    }
    let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) =
        (window.display_handle().ok()?.as_raw(), window.window_handle().ok()?.as_raw())
    else {
        return None;
    };
    // SAFETY: `window` は生きている本体窓で、返す export は RunnerState の中で窓と同じ寿命。
    match unsafe { MainExport::new(d.display.as_ptr(), w.surface.as_ptr()) } {
        Ok(e) => {
            // handle は不透明な識別子で秘密ではない。検査 (`make test-wayland`) が log から読む。
            tracing::info!(handle = e.handle(), "main window exported (xdg-foreign v2)");
            Some(e)
        }
        Err(err) => {
            tracing::warn!(error = %err, "本体窓を export できない: プラグインのエディタは本体に従属しない");
            None
        }
    }
}

