//! トラックプリセットのイベント (`docs/plan_track_preset.md`)。
//!
//! [`AppEvent::TrackPreset`](crate::event::AppEvent::TrackPreset) が包む (「1 arm = 1 サブ enum」)。処理は
//! `handler/track_preset.rs`。Song を書くのは [`TrackPresetEvent::Insert`] だけ。

use common::recovery::DocId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackPresetEvent {
    /// 保存のダイアログを開く。
    Save { track_ids: Vec<u32> },
    SetName(String),
    /// 保存する。同じ名前があれば 1 度目は確認を出し、2 度目で上書きする。
    ConfirmSave,
    /// 一覧を開く。`above` のトラックの上へ足す (`None` = 選択中のトラックの上、無ければ一番下)。
    Browse { above: Option<u32> },
    SetQuery(String),
    MoveCursor(i32),
    /// 一覧のプリセットのトラックを曲に足して閉じる。
    Insert(DocId),
    BeginRename(DocId),
    SetRename(String),
    CommitRename,
    AskDelete(DocId),
    Delete(DocId),
    /// 改名 / 削除の確認をやめる。
    CancelRowAction,
    Close,
}
