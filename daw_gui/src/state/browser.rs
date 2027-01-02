//! ブラウザ (画面左の、素材と音源を探すパネル。`docs/plan_browser.md`) の状態。
//!
//! 保存するもの ([`BrowserPrefs`]: 場所 / コレクション / 幅 / 試聴の設定) と、この起動の間だけのもの ([`BrowserState`]:
//! 見ている分類 / 検索語 / 開いたフォルダ / 選択 / 試聴中の物) に分ける。一覧の行は状態から作る派生物で、作り直すのは
//! [`RowsKey`] が変わったときだけ ([`crate::browser_rows`])。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use common::audio_decode::AudioOverview;
use common::fm4_presets::{Category, factory};
use common::model::Note;
use common::plugin_preset::{AuditionRequest, PresetAddr};
use common::protocol::ProjectKey;
use common::recovery::DocId;
use serde::{Deserialize, Serialize};

use crate::app_types::PluginCategory;
use crate::browser_index::{FileKind, FolderIndex};
use crate::plugin_audition::Auditioner;
use crate::plugin_presets::Listed;
use crate::sample_facts::worker::Listener;
use crate::sample_facts::{Facts, Order, Shape, Tag, Wants};
use crate::state::fm4_preset::PresetKey;

/// コレクションの数 (数字キー 1〜7)。
pub const COLLECTIONS: usize = 7;
const COLLECTION_NAMES: [&str; COLLECTIONS] = ["お気に入り", "オレンジ", "黄", "緑", "水色", "青", "紫"];

pub const DEFAULT_W: f32 = 360.0;
pub const MIN_W: f32 = 300.0;
pub const MAX_W: f32 = 640.0;

/// 幅を有効範囲へ畳む (NaN は既定幅)。
#[must_use]
pub fn clamp_w(w: f32) -> f32 {
    if w.is_finite() { w.clamp(MIN_W, MAX_W) } else { DEFAULT_W }
}

pub const DEFAULT_PREVIEW_H: f32 = 184.0;
pub const MIN_PREVIEW_H: f32 = 108.0;
pub const MAX_PREVIEW_H: f32 = 640.0;

/// 試聴欄の高さを有効範囲へ畳む (NaN は既定)。
#[must_use]
pub fn clamp_preview_h(h: f32) -> f32 {
    if h.is_finite() { h.clamp(MIN_PREVIEW_H, MAX_PREVIEW_H) } else { DEFAULT_PREVIEW_H }
}

/// 保存する設定。曲ではなく「この人の作業のしかた」なので app_config に入る。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserPrefs {
    pub open: bool,
    pub w: f32,
    /// ユーザーが足したフォルダ (足した順)。
    pub places: Vec<PathBuf>,
    /// コレクションの名前 (`COLLECTIONS` 個)。
    pub collections: Vec<String>,
    /// [`ItemId::key`] → 入っているコレクションの bit (bit 0 = 1 番)。
    pub tagged: BTreeMap<String, u8>,
    /// 選んだだけで試聴する。
    pub auto_preview: bool,
    /// ループを曲のテンポに合わせて試聴し、そのとおりに曲へ入れる。
    pub sync_preview: bool,
    /// 試聴の音量 (0..=1、[`Self::gain`])。
    pub volume: f32,
    /// 試聴欄の高さ。
    pub preview_h: f32,
}

impl Default for BrowserPrefs {
    fn default() -> Self {
        Self {
            open: false,
            w: DEFAULT_W,
            places: Vec::new(),
            collections: COLLECTION_NAMES.map(str::to_string).to_vec(),
            tagged: BTreeMap::new(),
            auto_preview: true,
            sync_preview: true,
            volume: 0.8,
            preview_h: DEFAULT_PREVIEW_H,
        }
    }
}

impl BrowserPrefs {
    /// 手書き / 壊れた値を有効な範囲に畳む。
    pub fn sanitize(&mut self) {
        self.w = clamp_w(self.w);
        self.preview_h = clamp_preview_h(self.preview_h);
        self.volume = if self.volume.is_finite() { self.volume.clamp(0.0, 1.0) } else { Self::default().volume };
        let given = std::mem::take(&mut self.collections);
        self.collections = COLLECTION_NAMES.map(str::to_string).to_vec();
        for (name, given) in self.collections.iter_mut().zip(given) {
            *name = given;
        }
        self.tagged.retain(|_, bits| {
            *bits &= (1 << COLLECTIONS) - 1;
            *bits != 0
        });
    }

    /// 試聴の音量 (線形)。つまみの真ん中で -12dB。
    #[must_use]
    pub fn gain(&self) -> f32 {
        self.volume * self.volume
    }

    #[must_use]
    pub fn tags(&self, item: &ItemId) -> u8 {
        item.key().and_then(|k| self.tagged.get(&k).copied()).unwrap_or(0)
    }
}

/// 一覧に並ぶ、曲へ入れられるもの 1 つの住所。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ItemId {
    /// プラグイン / 内蔵デバイス (plugin picker と同じ id)。
    Device(String),
    /// 内蔵 FM シンセの音色。
    Fm4(PresetKey),
    /// 外部プラグインが自分で持つプリセット。
    PluginPreset { plugin_id: String, addr: PresetAddr },
    TrackPreset(DocId),
    File(PathBuf),
}

impl ItemId {
    /// コレクションに保存する名前。付属の音色は並び順でなく名前で持つ (版が変わって並びが変わっても同じ音色を指す)。
    #[must_use]
    pub fn key(&self) -> Option<String> {
        Some(match self {
            Self::Device(id) => format!("device:{id}"),
            Self::Fm4(PresetKey::Factory(i)) => format!("fm4_factory:{}", factory().get(*i)?.name),
            Self::Fm4(PresetKey::User(id)) => format!("fm4:{id}"),
            Self::PluginPreset { plugin_id, addr } => format!("plugin_preset:{}", serde_json::to_string(&(plugin_id, addr)).ok()?),
            Self::TrackPreset(id) => format!("track_preset:{id}"),
            Self::File(path) => format!("file:{}", path.to_str()?),
        })
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        let (kind, rest) = key.split_once(':')?;
        Some(match kind {
            "device" => Self::Device(rest.to_string()),
            "fm4_factory" => Self::Fm4(PresetKey::Factory(factory().iter().position(|f| f.name == rest)?)),
            "fm4" => Self::Fm4(PresetKey::User(DocId::parse(rest)?)),
            "plugin_preset" => {
                let (plugin_id, addr) = serde_json::from_str(rest).ok()?;
                Self::PluginPreset { plugin_id, addr }
            }
            "track_preset" => Self::TrackPreset(DocId::parse(rest)?),
            "file" => Self::File(rest.into()),
            _ => return None,
        })
    }

    #[must_use]
    pub fn as_file(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path),
            _ => None,
        }
    }

    #[must_use]
    pub fn file_kind(&self) -> Option<FileKind> {
        self.as_file().and_then(FileKind::of)
    }
}

/// 一覧の見出し (開閉できる、フォルダではないまとまり)。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Group {
    Devices(PluginCategory),
    Presets,
    Fm4,
    Fm4Category(Category),
    /// プラグインのプリセットと、その中のフォルダ (外側から。空 = プラグインそのもの)。
    PluginPresets { plugin_id: String, folder: Vec<String> },
    TrackPresets,
}

/// 一覧の 1 行の住所。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowId {
    Item(ItemId),
    Folder(PathBuf),
    Group(Group),
}

/// 左の欄で選んでいる分類。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum Label {
    Collection(u8),
    #[default]
    All,
    Devices(PluginCategory),
    Presets,
    Samples,
    Midi,
    /// 画像と動画。
    Visuals,
    /// 開いている曲が使っている素材。
    ThisProject,
    Place(PathBuf),
}

/// 一覧の 1 行 (表示用)。
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: RowId,
    pub depth: u8,
    pub name: String,
    /// 名前の右に薄く出す (メーカー / 入っているフォルダ)。
    pub detail: String,
    /// 開閉できる行なら、開いているか。
    pub expanded: Option<bool>,
    /// 使えない理由 (読めなかった / 見つからないプラグイン)。
    pub missing: Option<&'static str>,
    /// 素材の見立て。
    pub facts: Option<Facts>,
}

impl Row {
    #[must_use]
    pub fn item(&self) -> Option<&ItemId> {
        match &self.id {
            RowId::Item(item) => Some(item),
            _ => None,
        }
    }
}

/// 一覧を作る元。これが前と同じなら行は作り直さない。
#[derive(Debug, Clone, PartialEq)]
pub struct RowsKey {
    pub label: Label,
    pub query: String,
    /// 開閉 / 索引 / プラグインの一覧 / プリセット / コレクションを変えた回数。
    pub generation: u64,
    /// 素材を見せる分類なら、聴いた結果の版。
    pub heard: u64,
    /// 「このプロジェクト」を見ているときだけ、曲の素材の版。
    pub project: Option<(ProjectKey, u64)>,
    pub wants: Wants,
    pub order: Order,
}

impl RowsKey {
    /// 探していない間は木、探すか並べ替えるときは平らな一覧。
    #[must_use]
    pub fn is_tree(&self) -> bool {
        self.query.trim().is_empty() && !self.wants.any() && self.order == Order::Best
    }
}

/// 絞り込みの選び方 (曲のテンポとキーは、行を組むときに読む)。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Filter {
    pub tag: Option<Tag>,
    pub shape: Option<Shape>,
    pub tempo: Option<TempoChoice>,
    pub key: Option<KeyChoice>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TempoChoice {
    /// 曲のテンポに近い。
    Song,
    Between(f32, f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyChoice {
    /// 曲のキーに合う。
    Song,
    Tonic(u8),
}

/// 1 つの場所の索引。
#[derive(Debug, Default)]
pub struct PlaceIndex {
    pub index: Option<Arc<FolderIndex>>,
    /// `index` の並びの見立て。
    pub facts: Vec<Facts>,
    /// まだ聴いていない素材の数。
    pub unheard: usize,
    /// 読んでいる途中。
    pub scan: Option<Scan>,
    /// `index` を読み終えて、変わるのを見張っている。
    pub watch: Option<Scan>,
}

impl PlaceIndex {
    /// 読んだとき、フォルダが無かった。
    #[must_use]
    pub fn gone(&self) -> bool {
        self.index.is_none() && self.scan.is_none()
    }
}

/// 場所を読んで、そのあと見張るスレッド。番号が違う答えは捨てる。落とすとやめさせる。
#[derive(Debug)]
pub struct Scan {
    pub request: u64,
    pub cancel: Arc<AtomicBool>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 試聴欄に描く中身。
#[derive(Debug, PartialEq)]
pub enum PreviewContent {
    Wave(AudioOverview),
    Notes(PreviewNotes),
}

/// 試聴欄に出す絵 (画像 / 動画の最初のコマ)。
#[derive(Debug, PartialEq)]
pub struct Picture {
    /// 元の大きさ。
    pub size: (u32, u32),
    /// 縮めた絵の大きさと中身 (BGRA8)。
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
    pub film: Option<Film>,
}

/// 動画の続き。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Film {
    pub secs: f64,
    pub has_audio: bool,
}

/// GPU に載せてある絵。
#[derive(Debug, Clone, Copy)]
pub struct PictureTexture {
    /// 絵を読んだ要求の番号 ([`Preview::request`])。
    pub request: u64,
    pub handle: daw_ui_renderer::TextureHandle,
    pub size: (u32, u32),
}

#[derive(Debug, PartialEq)]
pub struct PreviewNotes {
    /// 全トラックのノート (始まりの順)。
    pub notes: Vec<Note>,
    pub beats: f64,
}

impl PreviewContent {
    /// 鳴らす長さ (秒)。MIDI は曲のテンポ `bpm` で数える (曲へ置いたときの速さ)。
    #[must_use]
    pub fn secs(&self, bpm: f64) -> f64 {
        match self {
            Self::Wave(w) => w.frames as f64 / f64::from(w.sample_rate.max(1)),
            Self::Notes(n) => n.beats * 60.0 / bpm.max(1.0),
        }
    }
}

/// 鳴らしている口。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Playback {
    /// daw_audio がファイルを読んで (`AudioEvent::FilePreviewStarted` の速さと折り返し)。
    Audio { rate: f64, repeat: Option<f64> },
    /// MIDI を、この曲の選んでいるトラックの音源で。
    Midi(ProjectKey),
    /// 音の無い動画を、時計で。
    Silent,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum PreviewState {
    #[default]
    Stopped,
    /// 読めるのを待っている (`from` = 始める秒)。
    Starting { from: f64 },
    Playing { from: f64, since: Instant, by: Playback },
}

/// 鳴らして作った音。
#[derive(Debug, Clone, PartialEq)]
pub struct MadeSound {
    pub name: String,
    /// 「FM シンセの音色」「Surge XT のプリセット」。
    pub of: String,
}

/// 試聴欄に出ている 1 件。
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub path: PathBuf,
    /// `path` が、音色を鳴らして作った WAV なら、その音色。
    pub made: Option<MadeSound>,
    /// `path` がまだ無い (daw_plugin_host が作る)。
    pub rendering: bool,
    /// 鳴らすときに頼む (プラグインを読み込むので、選んだだけでは頼まない)。頼んだら `None`。
    pub to_ask: Option<Box<AuditionRequest>>,
    pub kind: FileKind,
    /// 中身を読む要求の番号。
    pub request: u64,
    /// いまの音の番号。鳴らすたびに取り直す (前の音の終わりの知らせで、次の音を止めない)。
    pub sound: u64,
    pub content: Option<Arc<PreviewContent>>,
    pub picture: Option<Arc<Picture>>,
    pub state: PreviewState,
    /// 読めなかった理由。
    pub error: Option<String>,
}

impl Preview {
    /// いまの位置 (秒)。鳴っていなければ `None`。
    #[must_use]
    pub fn position(&self, now: Instant) -> Option<f64> {
        match &self.state {
            PreviewState::Playing { from, since, by } => {
                let gone = now.saturating_duration_since(*since).as_secs_f64();
                Some(match by {
                    Playback::Audio { rate, repeat: Some(repeat) } => (from + gone * rate) % repeat.max(1e-3),
                    _ => from + gone,
                })
            }
            _ => None,
        }
    }

    /// 中身の長さ (秒。まだ分からなければ 0)。MIDI は曲のテンポ `bpm` で数える。
    #[must_use]
    pub fn secs(&self, bpm: f64) -> f64 {
        let film = self.picture.as_ref().and_then(|p| p.film).map_or(0.0, |f| f.secs);
        self.content.as_ref().map_or(0.0, |c| c.secs(bpm)).max(film)
    }

    #[must_use]
    pub fn is_on(&self) -> bool {
        self.state != PreviewState::Stopped
    }
}

/// 一覧の中の 1 か所。同じものが 2 か所に出ることがある (複数の種別を名乗るプラグイン / 場所の中の場所) ので、行の位置も
/// 覚える。行が作り直されて位置がずれたら `row` で探す。
#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    pub row: RowId,
    pub at: usize,
}

#[derive(Debug, Default)]
pub struct BrowserState {
    pub label: Label,
    pub query: String,
    /// 前に見た分類と検索語 (最後が直前) と、そこから戻ったときの、次に進む先。
    pub back: Vec<(Label, String)>,
    pub forward: Vec<(Label, String)>,
    /// パネルを 1 度開いた (プリセットはそのときに読む)。
    pub loaded: bool,
    /// 場所を 1 度読んだ (開いていなくても、素材を聴くために読む)。
    pub places_read: bool,
    pub filter: Filter,
    pub order: Order,
    /// 素材を聴いて回るスレッド (場所を読んだら起こす)。
    pub listener: Option<Listener>,
    pub first_tick: Option<Instant>,
    pub expanded: HashSet<RowId>,
    pub rows: Vec<Row>,
    pub rows_key: Option<RowsKey>,
    /// 検索の当たりが多すぎて出していない数。
    pub hidden_hits: usize,
    pub generation: u64,
    /// 素材を聴いた結果が届いた回数。
    pub heard: u64,
    pub selected: HashSet<RowId>,
    /// Shift+クリックの起点。
    pub anchor: Option<Spot>,
    /// 矢印で動く行 (選択の代表)。
    pub cursor: Option<Spot>,
    /// 次のフレームに `cursor` が見える所まで送る。
    pub reveal: bool,
    /// 一覧がキーを受け取る (矢印 / Enter / 数字)。
    pub focused: bool,
    /// 次のフレームに検索欄へ focus を移す。
    pub focus_search: bool,
    /// 名前を変えているコレクションと、打ちかけの名前。
    pub renaming: Option<(u8, String)>,
    pub places: HashMap<PathBuf, PlaceIndex>,
    pub track_presets: Vec<crate::track_preset_store::PresetEntry>,
    /// 並べてある (`plugin_presets::arrange`)。
    pub plugin_presets: Vec<Listed>,
    pub collecting_presets: bool,
    /// 集めている間に、もう 1 度頼まれた (プラグインの一覧が変わった)。
    pub collect_again: bool,
    pub preview: Option<Preview>,
    /// 音色を鳴らした WAV の置き場。終わると消える。
    pub sounds_dir: Option<tempfile::TempDir>,
    /// プラグインのプリセットを鳴らす。初めて頼むときに作る。
    pub auditioner: Option<Auditioner>,
    /// `view::browser::picture` が載せる。
    pub picture_texture: Option<PictureTexture>,
    /// 鳴らしている動画の絵。
    pub reel: Option<crate::browser_preview::Reel>,
    /// 試聴の中身を読んでいるスレッドが見る、いま欲しい番号。
    pub preview_wanted: Arc<AtomicU64>,
    pub last_request: u64,
}

impl BrowserState {
    /// 番号を 1 つ取る (走査と試聴が、古い答えを見分けるのに使う)。
    pub fn next_request(&mut self) -> u64 {
        self.last_request += 1;
        self.last_request
    }

    #[must_use]
    pub fn cursor_index(&self) -> Option<usize> {
        self.index_of(self.cursor.as_ref()?)
    }

    #[must_use]
    pub fn index_of(&self, spot: &Spot) -> Option<usize> {
        let here = self.rows.get(spot.at).is_some_and(|r| r.id == spot.row);
        if here { Some(spot.at) } else { self.rows.iter().position(|r| r.id == spot.row) }
    }

    /// 選んでいるもののうち、曲へ入れられるもの (一覧の並び順)。
    #[must_use]
    pub fn selected_items(&self) -> Vec<ItemId> {
        self.rows.iter().filter(|r| r.missing.is_none() && self.selected.contains(&r.id)).filter_map(|r| r.item().cloned()).collect()
    }

    #[must_use]
    pub fn is_scanning(&self) -> bool {
        self.places.values().any(|p| p.scan.is_some())
    }

    #[must_use]
    pub fn can_go(&self, by: i32) -> bool {
        !(if by < 0 { &self.back } else { &self.forward }).is_empty()
    }
}

/// 一覧から運んでいるもの (daw-ui の drag payload)。
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserDragPayload {
    pub items: Vec<ItemId>,
    /// ポインタの横に出す名前。
    pub label: String,
}

impl BrowserDragPayload {
    #[must_use]
    pub fn has_files(&self) -> bool {
        self.items.iter().any(|i| i.as_file().is_some())
    }

    #[must_use]
    pub fn files(&self) -> Vec<PathBuf> {
        self.items.iter().filter_map(|i| i.as_file().map(Path::to_path_buf)).collect()
    }
}

pub const BROWSER_DRAG_KIND: &str = "daw_01.browser";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 住所は保存名と行き来する() {
        let items = [
            ItemId::Device("com.example:synth".into()),
            ItemId::Fm4(PresetKey::Factory(3)),
            ItemId::Fm4(PresetKey::User(DocId::new())),
            ItemId::TrackPreset(DocId::new()),
            ItemId::PluginPreset { plugin_id: "a:b".into(), addr: PresetAddr::Clap { file: None, load_key: Some("x:\"1".into()) } },
            ItemId::File("/a b/キック:1.wav".into()),
        ];
        for item in items {
            assert_eq!(ItemId::from_key(&item.key().unwrap()), Some(item));
        }
        assert_eq!(ItemId::from_key("fm4_factory:もう無い音色"), None);
    }

    #[test]
    fn 壊れた設定は有効な範囲へ畳む() {
        let json = r#"{"w": 9999, "volume": -3, "collections": ["自分の"], "tagged": {"device:a": 255, "device:b": 128}}"#;
        let mut prefs: BrowserPrefs = serde_json::from_str(json).unwrap();
        prefs.sanitize();
        assert_eq!((prefs.w, prefs.volume, prefs.collections.len()), (MAX_W, 0.0, COLLECTIONS));
        assert_eq!((prefs.collections[0].as_str(), prefs.collections[1].as_str()), ("自分の", COLLECTION_NAMES[1]));
        assert_eq!(prefs.tagged, BTreeMap::from([("device:a".to_string(), 127)]));
    }
}
