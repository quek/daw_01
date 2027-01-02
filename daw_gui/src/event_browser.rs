//! ブラウザの操作 (`docs/plan_browser.md`)。[`AppEvent::Browser`](crate::event::AppEvent::Browser) が包む。処理は
//! `handler::browser` / `handler::browser_insert` / `handler::browser_preview`。

use std::path::PathBuf;
use std::sync::Arc;

use common::model::ChainRef;

use crate::app_types::ImportTrackTarget;
use crate::browser_index::{FolderIndex, NodeId};
use crate::plugin_presets::Listed;
use common::plugin_preset::AuditionDone;
use crate::sample_facts::{Facts, Order};
use crate::sample_facts::sound::SoundFacts;
use crate::state::browser::{Filter, ItemId, Label, Picture, PreviewContent, RowId};
use crate::widgets::select_modifier::SelectModifier;

/// 曲のどこへ入れるか。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BrowserDest {
    /// 選んでいるトラック (ファイルは再生位置。セルを選んでいればそのセル)。
    Selected,
    NewTrack,
    /// このチェーンの、この位置 (ファイル以外)。
    Chain { chain: ChainRef, index: u32 },
    /// ファイルの着地先と、アレンジの拍。ファイル以外は、そのトラック (新しいトラックなら作ってそこ) に入れる。
    Drop { target: ImportTrackTarget, beat: Option<f64> },
}

impl BrowserDest {
    /// このトラック (ファイルは再生位置)。
    #[must_use]
    pub fn track(id: u32) -> Self {
        Self::Drop { target: ImportTrackTarget::Track(id), beat: None }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BrowserEvent {
    Toggle,
    /// 開いて「すべて」の検索欄へ。
    Find,
    SetWidth { w: f32, commit: bool },
    SetPreviewHeight { h: f32, commit: bool },
    /// 左の欄の分類を選ぶ。
    Show(Label),
    /// 見てきた分類を戻る (-1) / 進む (1)。
    Go(i32),
    SetQuery(String),
    /// 検索語を消して、打ち直せるように検索欄へ。
    ClearQuery,
    SetFilter(Filter),
    SetOrder(Order),
    /// ばらばらに並べ直す (押すたびに違う並び)。
    Shuffle,
    /// 素材を聴いた結果。
    Heard { root: PathBuf, index: Arc<FolderIndex>, facts: Vec<(NodeId, SoundFacts)>, left: usize },
    /// 一覧の行を作り直す (元が変わったのを画面が見つけた)。
    Refresh,
    /// 一覧がキーを受け取るか。
    Focus(bool),
    SearchFocused,
    /// `at` = 押した行の位置 (同じものが 2 か所に出ることがある)。
    Click { row: RowId, at: usize, modifier: SelectModifier },
    /// 右クリック: 選んでいない行なら、それだけを選ぶ (試聴はしない)。
    PointAt { row: RowId, at: usize },
    /// 上下の矢印。
    Move(i32),
    /// → : 開く / 中へ / 試聴。
    Inward,
    /// ← : 閉じる / 親へ。
    Outward,
    /// Enter。ダブルクリックは先の click で選ばれている。
    Activate,
    /// 選んでいるものを入れる。
    AddSelected(BrowserDest),
    /// 運んできたものを入れる。
    Drop { items: Vec<ItemId>, dest: BrowserDest },
    /// 選んでいるものの、コレクション `n` (0 始まり) を付け外しする。
    ToggleTag(u8),
    ClearTags,
    BeginRenameCollection(u8),
    SetCollectionName(String),
    CommitCollectionName,
    CancelRenameCollection,
    PickPlaces,
    AddPlaces(Vec<PathBuf>),
    RemovePlace(PathBuf),
    /// 場所を全部読み直す。
    Rescan,
    /// `facts` は索引の並び。
    Scanned { request: u64, root: PathBuf, index: Option<Arc<FolderIndex>>, facts: Vec<Facts> },
    /// 読み終えた場所の中身が変わった。
    PlaceChanged { request: u64, root: PathBuf },
    /// プラグインが自分で持つプリセットの一覧 (`None` = 集められなかった)。`done` = 集め終わった (控えを読んだだけではない)。
    PluginPresets { presets: Option<Vec<Listed>>, done: bool },
    /// ファイルマネージャーで、入っているフォルダを開く。
    OpenFolder(PathBuf),
    /// 試聴を始める / 止める。
    TogglePreview,
    /// この秒から鳴らす。
    SeekPreview(f64),
    SetAutoPreview(bool),
    SetSyncPreview(bool),
    SetPreviewVolume { volume: f32, commit: bool },
    PreviewPicture { request: u64, picture: Arc<Picture> },
    PreviewLoaded { request: u64, content: Result<Arc<PreviewContent>, String> },
    /// プリセットを鳴らした WAV ができた (`error` = できなかった)。
    PresetAuditioned(AuditionDone),
}

impl BrowserEvent {
    /// 曲のファイルを入れると、別のタブで開く。
    #[must_use]
    pub(crate) fn may_open_project(&self) -> bool {
        matches!(self, Self::Activate | Self::AddSelected(_) | Self::Drop { .. })
    }
}
