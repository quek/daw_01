//! トラックプリセットのダイアログの状態 (`docs/plan_track_preset.md`)。

use common::recovery::DocId;

use crate::track_preset_store::PresetEntry;

/// 開いているダイアログ。
#[derive(Debug, Clone)]
pub enum TrackPresetDialog {
    /// 名前を付けて保存。
    Save(SaveDialog),
    /// 一覧から選んで追加。
    Browse(BrowseDialog),
}

#[derive(Debug, Clone)]
pub struct SaveDialog {
    /// 保存するトラック (グループは子孫まで開いたもの)。
    pub track_ids: Vec<u32>,
    pub name: String,
    /// 保存済みの一覧 (同じ名前を探す)。
    pub presets: Vec<PresetEntry>,
    /// 同じ名前があり、上書きしてよいか聞いている。名前を変えると消える。
    pub confirm_overwrite: bool,
}

impl SaveDialog {
    /// 入力中の名前と同じ名前のプリセット。
    #[must_use]
    pub fn same_name(&self) -> Option<&PresetEntry> {
        self.presets.iter().find(|p| p.name == self.name.trim())
    }
}

#[derive(Debug, Clone, Default)]
pub struct BrowseDialog {
    pub presets: Vec<PresetEntry>,
    pub query: String,
    /// [`Self::visible`] の中の位置。
    pub cursor: usize,
    /// 次の描画で、`cursor` の行が見える所まで一覧を送る。
    pub reveal: bool,
    /// このトラックの上に足す。`None` = 選択中のトラック (無ければ一番下)。
    pub above: Option<u32>,
    pub row_action: Option<RowAction>,
}

/// 一覧の 1 行で進行中の操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowAction {
    Rename { id: DocId, name: String },
    ConfirmDelete(DocId),
}

impl BrowseDialog {
    /// 検索語 (名前かトラック名に含む、大文字小文字は区別しない) に合うもの。
    #[must_use]
    pub fn visible(&self) -> Vec<&PresetEntry> {
        let query = self.query.trim().to_lowercase();
        let hit = |s: &String| s.to_lowercase().contains(&query);
        self.presets.iter().filter(|p| query.is_empty() || hit(&p.name) || p.tracks.iter().any(hit)).collect()
    }
}

/// 保存の依頼 (plugin state の往復を待つ間も持つ)。
#[derive(Debug, Clone)]
pub struct SaveTrackPreset {
    pub track_ids: Vec<u32>,
    pub name: String,
    /// 上書きで置き換えるプリセット。
    pub replace: Option<DocId>,
}
