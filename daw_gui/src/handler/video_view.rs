//! 映像の見え方の切り替え: Video Preview 窓 (`docs/plan_video.md` P4)、本体の画面への重ね表示と
//! 配置編集モード (`docs/plan_daw_screen_mv.md` P1 / P2)。窓や合成の資源を実際に作る / 捨てるのは runner
//! (`sync_preview_window` / `sync_screen_overlay`)、配置編集の pointer も runner が受ける。ここは旗を倒すだけ。

use crate::app::AppData;
use crate::event_video_view::VideoViewEvent;

impl AppData {
    pub(crate) fn handle_video_view_event(&mut self, ev: VideoViewEvent) {
        match ev {
            VideoViewEvent::TogglePreviewWindow => self.toggle_preview_window(),
            VideoViewEvent::ToggleScreenOverlay => self.toggle_screen_overlay(),
            VideoViewEvent::TogglePlacementEdit => self.toggle_placement_edit(),
            VideoViewEvent::SelectTrack(track_id) => self.select_track(track_id),
        }
    }

    /// `Alt+F12`: 配置編集モードに入る / 出る。入るときは重ね表示も ON にする (編集する絵が見えないと困る)。
    fn toggle_placement_edit(&mut self) {
        let on = !self.ui_ephemeral.placement_edit;
        self.ui_ephemeral.placement_edit = on;
        if on && !self.ui_prefs.screen_overlay_visible {
            self.ui_prefs.screen_overlay_visible = true;
            self.persist_app_config();
        }
        self.ui_ephemeral.status_message = if on {
            "配置編集: 絵をクリックで選択、枠とハンドルをドラッグで移動 / 拡大 / 回転 (Alt+F12 で終了)".into()
        } else {
            "配置編集: 終了".into()
        };
    }

    /// `F12`: Video Preview 窓を開閉する。
    fn toggle_preview_window(&mut self) {
        self.ui_prefs.preview_window_visible = !self.ui_prefs.preview_window_visible;
        self.ui_ephemeral.status_message = if self.ui_prefs.preview_window_visible {
            "Video preview: 表示".into()
        } else {
            "Video preview: 非表示".into()
        };
    }

    /// `Shift+F12`: 映像トラックを本体の画面に重ねるかを切り替える (app_config に保存)。
    fn toggle_screen_overlay(&mut self) {
        self.ui_prefs.screen_overlay_visible = !self.ui_prefs.screen_overlay_visible;
        self.ui_ephemeral.status_message = if self.ui_prefs.screen_overlay_visible {
            "映像の重ね表示: 表示".into()
        } else {
            "映像の重ね表示: 非表示".into()
        };
        // 重ね表示を消したら、配置編集も続けられない。
        if !self.ui_prefs.screen_overlay_visible {
            self.ui_ephemeral.placement_edit = false;
        }
        self.persist_app_config();
    }
}
