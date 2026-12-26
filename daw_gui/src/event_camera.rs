//! カメラのレーンのイベント (`docs/plan_daw_screen_mv.md` §5)。
//!
//! [`AppEvent::Camera`](crate::event::AppEvent::Camera) が包む (「1 arm = 1 サブ enum」)。処理は `handler/camera.rs`。
//! ショットは曲の一部 (undo / `*`) — 書き出す映像が変わるため。

use common::model::FollowMode;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CameraEvent {
    /// 今の画面をショットとして `beat` に置く (同じ時刻にあれば見た目を差し替える)。`None` = 再生位置。
    PutShot { beat: Option<f64> },
    /// ショットの見た目を今の画面で差し替える (時刻・名前・追従方式は残す)。
    UpdateShot { id: u32 },
    MoveShot { id: u32, beat: f64 },
    DeleteShot { id: u32 },
    /// カメラ (ショットに合わせて画面を切り替える) の ON / OFF。
    ToggleCamera,
    /// カメラのレーンの帯を出す / 隠す。
    ToggleLane,
    /// ショットの横スクロールの追従方式。
    SetShotFollow { id: u32, follow: FollowMode },
}

impl CameraEvent {
    #[must_use]
    pub fn undo_label(self) -> &'static str {
        match self {
            Self::PutShot { .. } => "ショットを置く",
            Self::UpdateShot { .. } => "ショットを更新",
            Self::MoveShot { .. } => "ショットの移動",
            Self::DeleteShot { .. } => "ショットの削除",
            Self::SetShotFollow { .. } => "ショットの追従方式",
            Self::ToggleCamera | Self::ToggleLane => "カメラ",
        }
    }
}
