//! 本体窓の xdg-foreign v2 の export (エディタの親にする handle。docs/plan_wayland_native.md §7.1)。

use crate::app::AppData;
use daw_ui_platform::WinitWindow;

pub use super::wayland_activation::MainExport;

/// 本体窓を export し、handle を `AppData` へ渡す。返す値は窓と同じ寿命で持つ (drop で handle が無効になる)。
pub fn attach(window: &WinitWindow, app: &mut AppData) -> Option<MainExport> {
    let export = super::wayland_activation::export_main_window(window);
    app.ui_ephemeral.main_window_foreign_handle = export.as_ref().map(|e| e.handle().to_owned());
    export
}
