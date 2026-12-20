//! エディタの toplevel を本体窓の子にする (xdg-foreign v2。docs/plan_wayland_native.md §7.1 の R05 / R06)。
//!
//! daw_gui が本体の toplevel を export して得た handle を plugin-main が `ShellCmd::SetOwner` で渡す。wl-shell は
//! `import_toplevel(handle)` して、**エディタの toplevel を作った直後・最初の commit の前に** `set_parent_of` を呼ぶ
//! (mutter の `is_valid_child` はこの順序でないと親子を認めない)。handle は本体の寿命の間 1 つで、全エディタが同じ親。

use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, QueueHandle};
use smithay_client_toolkit::reexports::protocols::xdg::foreign::zv2::client::zxdg_imported_v2::{
    self, ZxdgImportedV2,
};
use smithay_client_toolkit::reexports::protocols::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2;
use tracing::warn;

use crate::shell::Shell;

/// 親の compositor の importer。xdg-foreign を出さない compositor では `None` (エディタは親なしの窓になる)。
pub(crate) fn bind_importer(
    globals: &GlobalList,
    qh: &QueueHandle<Shell>,
) -> Option<ZxdgImporterV2> {
    globals.bind::<ZxdgImporterV2, _, _>(qh, 1..=1, ()).ok()
}

impl Dispatch<ZxdgImporterV2, ()> for Shell {
    fn event(
        _: &mut Self,
        _: &ZxdgImporterV2,
        _: <ZxdgImporterV2 as smithay_client_toolkit::reexports::client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgImportedV2, ()> for Shell {
    fn event(
        state: &mut Self,
        imported: &ZxdgImportedV2,
        event: zxdg_imported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // 本体窓が消えた。以後のエディタは親なしで出す (今開いているものは compositor が親子を外す)。
        if matches!(event, zxdg_imported_v2::Event::Destroyed) {
            imported.destroy();
            if state.owner.as_ref() == Some(imported) {
                state.owner = None;
            }
        }
    }
}

impl Shell {
    /// `ShellCmd::SetOwner`。`None` は親なし。
    pub(crate) fn set_owner(&mut self, handle: Option<String>) {
        if let Some(old) = self.owner.take() {
            old.destroy();
        }
        let Some(handle) = handle else { return };
        let Some(importer) = self.p.importer.as_ref() else {
            warn!("親の compositor が xdg-foreign を出さない。エディタは親なしで出る");
            return;
        };
        self.owner = Some(importer.import_toplevel(handle, &self.p.qh, ()));
    }
}
