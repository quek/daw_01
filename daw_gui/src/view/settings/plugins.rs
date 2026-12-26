//! 設定 window の「プラグイン」ページ: エディタをどこに開くか (docs/plan_daw_screen_mv.md §5.1)。

use daw_ui_core::{Edit, Ui};

use super::page::Page;
use crate::app::AppData;

pub(super) fn draw(ui: &mut Ui<'_, AppData>, pg: &mut Page<'_>) {
    let app = pg.app;
    pg.heading(ui, "plugin_editors", "エディタの画面", true);
    let rect = pg.full_row();
    ui.checkbox_at("settings_editors_in_main", rect, app.ui_prefs.editors_in_main, "エディタを本体の中で開く", |on| {
        Edit::mutate(move |app: &mut AppData| app.set_editors_in_main(on))
    });
    pg.hint(
        ui,
        "plugin_editors",
        "OFF なら別の窓で開きます。プラグインごとに変えるには、インスペクタの行の右クリックから選びます。",
    );
}
