//! 内蔵 FM シンセの音色 (プリセット) のイベント。
//!
//! [`DeviceEvent::Fm4Preset`](crate::event_device::DeviceEvent::Fm4Preset) が包む。処理は `handler/fm4_preset.rs`。
//! Song を書くのは `Load` / `Step` / `Move` / `ConfirmSave` / `CommitRename` (名前だけ)。

use common::fm4_presets::Category;
use common::recovery::DocId;
use daw_ui_renderer::Rect;

use crate::app::ParamSurface;
use crate::state::fm4_preset::{PresetKey, Tab};

#[derive(Debug, Clone, PartialEq)]
pub enum Fm4PresetEvent {
    /// 一覧を開く。`anchor` = 押した名前の欄 (この下に出す)。`surface` = その欄のある所。
    Open { device_id: u64, anchor: Rect, surface: ParamSurface },
    Close,
    SetTab(Tab),
    SetQuery(String),
    /// 一覧の音色を鳴らす音にする (一覧は開いたまま)。
    Load(PresetKey),
    /// 一覧の中で前後へ送る (↑↓)。
    Move(i32),
    /// 一覧を開かずに前後へ送る (◀ ▶)。
    Step { device_id: u64, by: i32 },
    BeginRename(DocId),
    SetRename(String),
    CommitRename,
    AskDelete(DocId),
    Delete(DocId),
    CancelRowAction,
    /// 保存の画面を開く。
    Save { device_id: u64 },
    SetName(String),
    SetCategory(Category),
    /// 保存する。自分の音色に同じ名前があれば 1 度目は確認を出し、2 度目で上書きする。
    ConfirmSave,
    CloseSave,
}
