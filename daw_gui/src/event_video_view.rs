//! 映像の見え方のイベント: 本体の画面への重ね表示と配置編集モード (`docs/plan_daw_screen_mv.md` P1 / P2)。
//!
//! [`AppEvent::VideoView`](crate::event::AppEvent::VideoView) が包む (「1 arm = 1 サブ enum」)。処理は
//! [`AppData::handle_video_view_event`](crate::state::AppData::handle_video_view_event)。どれも見方の都合で、
//! Song を書かない (undo / dirty の対象外。選択は Song の外)。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoViewEvent {
    /// `F12`: Video Preview 窓を開閉する (`docs/plan_video.md` P4)。runner が `preview_window_visible` を見て
    /// 第二の winit 窓を作る / 壊す。
    TogglePreviewWindow,
    /// `Shift+F12`: 映像トラックを本体の画面に重ねるか (app_config に保存)。
    ToggleScreenOverlay,
    /// `Alt+F12`: 配置編集モード。入ると重ね表示も ON にする。
    TogglePlacementEdit,
    /// 配置編集で、動画 / Transform 配置のトラックの絵をクリックした: そのトラックを選ぶ。
    SelectTrack(u32),
    /// File → Export Screen Video...: 「DAW の画面ごと」を入れた状態で映像の書き出し設定を開く (P3)。
    OpenScreenExport,
    /// View → 書き出しサイズで表示 (P3)。
    ToggleExportSizeView,
    /// `Ctrl+Shift+F12`: マスターの映像効果を、手元の画面にもかけるか (§6)。
    ToggleScreenFxView,
    /// インスペクタの「縦横比 固定」: 画像 / Transform の大きさを変えるとき縦横比を保つか (app_config に保存)。
    ToggleAspectLock,
    /// 映像の書き出し設定の「DAW の画面ごと書き出す」。
    SetExportScreen(bool),
}
