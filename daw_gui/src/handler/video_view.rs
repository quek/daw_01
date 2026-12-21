//! 映像の見え方の切り替え: Video Preview 窓 (`docs/plan_video.md` P4) と、本体の画面への重ね表示
//! (`docs/plan_daw_screen_mv.md` P1)。窓や合成の資源を実際に作る / 捨てるのは runner
//! (`sync_preview_window` / `sync_screen_overlay`) で、ここは `UiPrefs` の旗を倒すだけ。

use crate::app::AppData;

impl AppData {
    /// `F12`: Video Preview 窓を開閉する。
    pub(crate) fn toggle_preview_window(&mut self) {
        self.ui_prefs.preview_window_visible = !self.ui_prefs.preview_window_visible;
        self.ui_ephemeral.status_message = if self.ui_prefs.preview_window_visible {
            "Video preview: 表示".into()
        } else {
            "Video preview: 非表示".into()
        };
    }

    /// `Shift+F12`: 映像トラックを本体の画面に重ねるかを切り替える (app_config に保存)。
    pub(crate) fn toggle_screen_overlay(&mut self) {
        self.ui_prefs.screen_overlay_visible = !self.ui_prefs.screen_overlay_visible;
        self.ui_ephemeral.status_message = if self.ui_prefs.screen_overlay_visible {
            "映像の重ね表示: 表示".into()
        } else {
            "映像の重ね表示: 非表示".into()
        };
        self.persist_app_config();
    }
}
