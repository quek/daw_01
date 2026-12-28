//! カメラのレーンとショットの型 (`docs/plan_daw_screen_mv.md` §5.2)。
//!
//! `Song.camera` として `LoadSong` の wire を渡る `Song` の中に居るが、engine は使わないので **wire には空で載せる**
//! ([`CameraTrack`] の手書き bincode)。その形を変えたら検出できるよう `common/build.rs` の `WIRE_SOURCES` に登録する。
//! 式と時間操作は `camera_ops.rs` (登録しない)。

use serde::{Deserialize, Serialize};

use super::{
    AutomationClipKey, AutomationLaneKey, ClipKey, FollowMode, LaneRef, LauncherLayout, PanelLayout, PianoRollLane,
    RackPanelKey,
};
use crate::chord_name::ChordNotation;

/// 曲に 1 本のカメラのレーン。`shots` は `start_beat` 昇順で、同じ時刻には 1 つ (`CameraTrack::put`)。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CameraTrack {
    #[serde(default)]
    pub shots: Vec<Shot>,
}

impl CameraTrack {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shots.is_empty()
    }
}

/// 画面の見た目の切り替え点。次のショットまで続く。最初のショットより前も最初のショットの見た目になる。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shot {
    /// Song 内で安定な id (`IdAllocators::next_shot_id` で採番、`0` は sentinel)。
    #[serde(default)]
    pub id: u32,
    pub start_beat: f64,
    #[serde(default)]
    pub name: String,
    pub look: ShotLook,
}

/// アレンジの行 (ショットが縦の位置を覚える鍵)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShotRow {
    /// トラックの行 (master の行は `MASTER_TRACK_ID`)。
    Track(u32),
    Lane(AutomationLaneKey),
}

/// ショットが指すアレンジのクリップ / ランチャーのセル。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShotClip {
    /// このトラックの、ショットの頭にあるクリップ。適用するときに引くので、分割 / Glue / 複製で id が替わっても外れない。
    AtHead(u32),
    /// ショットの頭に掛かっていないクリップ。
    Clip(ClipKey),
    Cell(ClipKey),
}

/// ショットが指すオートメーションのクリップ ([`ShotClip`] のレーン版)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShotAutomationClip {
    AtHead(AutomationLaneKey),
    Clip(AutomationClipKey),
    Cell(AutomationClipKey),
}

/// ショットが覚えるアレンジの時間範囲の選択 ([`super::TimeSelection`])。ピアノロールとインスペクタの対象はここから決まる。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShotSelection {
    /// 両端。**ショットの頭からの差** (拍)。
    pub start_beats: f64,
    pub end_beats: f64,
    /// アレンジの行だけ (エディタの中の行は、そのクリップのトラックに直して入れる)。
    pub lanes: Vec<LaneRef>,
}

/// ショットが覚えるランチャーのセルの選択。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShotCell {
    Track(ClipKey),
    Lane(AutomationClipKey),
}

/// クリップのエディタの横の範囲 (拍)。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShotSpan {
    /// 左端。アレンジのクリップは曲の時間での**ショットの頭からの差** ([`ShotLook::left_beats`] と同じ)、セルは窓の頭からの拍。
    pub left_beats: f64,
    pub visible_beats: f64,
}

/// クリップのエディタが見せているもの。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ShotClipEditor {
    /// 並べるクリップは選択 ([`ShotLook::selection`] / [`ShotLook::selected_cells`]) が決める。
    PianoRoll {
        /// 並べたうち、新しいノートの入り先のクリップ。
        clip: ShotClip,
        span: ShotSpan,
        top_pitch: u8,
        visible_pitches: f32,
    },
    Audio { clip: ShotClip, span: ShotSpan },
    Automation { clip: ShotAutomationClip, span: ShotSpan },
}

/// 本体の中に開いている画面 (内蔵シンセとプラグインのエディタ、下から上)。位置を、動ける範囲 (本体の画面から自分の
/// 大きさを引いた分) に対する割合で持つ。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShotDeviceWindow {
    pub device_id: u64,
    pub x: f32,
    pub y: f32,
    /// プラグインのエディタの絵の倍率 (内蔵シンセは常に 1)。
    #[serde(default = "full_size")]
    pub scale: f32,
}

fn full_size() -> f32 {
    1.0
}

/// Mixer の段の見え方。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShotMixer {
    pub comp_open: bool,
    pub eq_open: bool,
    pub sends_open: bool,
    pub launcher_open: bool,
    /// クリップの格子の、最初に見えている行。
    pub launcher_row: usize,
    /// 一番左に見えている列と、その列のうち左へ隠れている割合。
    pub left_column: Option<(ShotRow, f32)>,
}

impl Default for ShotMixer {
    fn default() -> Self {
        Self { comp_open: false, eq_open: false, sends_open: true, launcher_open: false, launcher_row: 0, left_column: None }
    }
}

/// ランチャー帯の見え方 ([`super::ViewState`] の同名の項目)。
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ShotLauncher {
    pub layout: LauncherLayout,
    pub width: f32,
    pub scene_col_w: f32,
    pub scroll_scene: f32,
}

/// ショットが覚える画面の状態。解像度に依らない形で持つ: 横は拍、行の高さと縦の位置はレーン領域や行に対する割合。
/// 文字が固定 px の欄 (ヘッダ / インスペクタ / マスターパネル) の幅は px のまま。
///
/// 指す track / device が消えても剪定せず、適用するときに無いものを飛ばす (Undo で戻る)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShotLook {
    // ---- アレンジの横 ----
    /// 左端。**ショットの頭からの差** (拍、負もある)。頭と一緒に動くものを指している限り、時間操作で直さなくてよい (`Shot::ripple`)。
    pub left_beats: f64,
    pub visible_beats: f64,
    pub follow: FollowMode,
    // ---- アレンジの縦 ----
    /// 一番上に見えている行と、その行のうち上へ隠れている割合。
    pub top_row: Option<(ShotRow, f32)>,
    /// トラックの行の高さ (レーン領域の高さに対する割合)。
    pub row_h: f32,
    /// 行の高さを個別に変えたトラック。
    pub track_row_h: Vec<(u32, f32)>,
    /// 見えているオートメーションレーンの高さ。
    pub lane_row_h: Vec<(AutomationLaneKey, f32)>,
    pub header_w: f32,
    pub expanded_automation_tracks: Vec<u32>,
    pub master_automation_expanded: bool,
    pub hidden_automation_lanes: Vec<AutomationLaneKey>,
    pub collapsed_groups: Vec<u32>,
    // ---- 段 ----
    pub panels: PanelLayout,
    // ---- インスペクタ ----
    pub inspector_open: bool,
    pub inspector_w: f32,
    /// インスペクタに出すトラック (選択の順。末尾がカーソル)。
    pub selected_tracks: Vec<u32>,
    /// クリップを選んだ後でトラックを押した画面か (インスペクタがクリップでなくトラックを見せる)。
    pub track_pressed: bool,
    pub inspector_collapsed: Vec<String>,
    pub inspector_open_details: Vec<String>,
    pub open_rack_panels: Vec<RackPanelKey>,
    pub collapsed_parallel_nodes: Vec<u64>,
    // ---- マスターパネル ----
    pub master_panel_open: bool,
    pub master_panel_w: f32,
    pub master_panel_sections: [f32; 4],
    /// インスペクタの縦の位置 (px)。
    pub inspector_scroll: f32,
    // ---- 帯 / ランチャー / Mixer ----
    pub chord_lane: bool,
    pub chord_notation: ChordNotation,
    pub camera_lane: bool,
    pub launcher: ShotLauncher,
    pub mixer: ShotMixer,
    // ---- クリップのエディタ ----
    pub selection: Option<ShotSelection>,
    pub selected_cells: Vec<ShotCell>,
    pub clip_editor: Option<ShotClipEditor>,
    pub piano_roll_fold: bool,
    pub piano_roll_chord_guide: bool,
    pub piano_roll_lane: PianoRollLane,
    pub audio_editor_gain: f32,
    // ---- 本体の中に浮かぶ画面 ----
    pub device_windows: Vec<ShotDeviceWindow>,
    /// Par でエンベロープを見ているオペレーター (device ごと)。
    pub selected_envelopes: Vec<(u64, usize)>,
    /// Auto Filter の Par で、LFO の代わりにエンベロープを出している device / サイドチェインを開いている device。
    pub auto_filter_envelope: Vec<u64>,
    pub auto_filter_sidechain: Vec<u64>,
}

impl Default for ShotLook {
    fn default() -> Self {
        Self {
            left_beats: 0.0,
            visible_beats: 32.0,
            follow: FollowMode::default(),
            top_row: None,
            row_h: 0.1,
            track_row_h: Vec::new(),
            lane_row_h: Vec::new(),
            header_w: 160.0,
            expanded_automation_tracks: Vec::new(),
            master_automation_expanded: false,
            hidden_automation_lanes: Vec::new(),
            collapsed_groups: Vec::new(),
            panels: PanelLayout::default(),
            inspector_open: true,
            inspector_w: 360.0,
            selected_tracks: Vec::new(),
            track_pressed: false,
            inspector_collapsed: Vec::new(),
            inspector_open_details: Vec::new(),
            open_rack_panels: Vec::new(),
            collapsed_parallel_nodes: Vec::new(),
            master_panel_open: false,
            master_panel_w: 240.0,
            master_panel_sections: [0.25; 4],
            inspector_scroll: 0.0,
            chord_lane: true,
            chord_notation: ChordNotation::default(),
            camera_lane: true,
            launcher: ShotLauncher::default(),
            mixer: ShotMixer::default(),
            selection: None,
            selected_cells: Vec::new(),
            clip_editor: None,
            piano_roll_fold: false,
            piano_roll_chord_guide: true,
            piano_roll_lane: PianoRollLane::default(),
            audio_editor_gain: 1.0,
            device_windows: Vec::new(),
            selected_envelopes: Vec::new(),
            auto_filter_envelope: Vec::new(),
            auto_filter_sidechain: Vec::new(),
        }
    }
}

// engine も plugin host もショットを見ないので、wire には 1 byte も載せない (受け手では空のレーンになる)。
impl bincode::Encode for CameraTrack {
    fn encode<E: bincode::enc::Encoder>(&self, _: &mut E) -> Result<(), bincode::error::EncodeError> {
        Ok(())
    }
}

impl<Ctx> bincode::Decode<Ctx> for CameraTrack {
    fn decode<D: bincode::de::Decoder<Context = Ctx>>(_: &mut D) -> Result<Self, bincode::error::DecodeError> {
        Ok(Self::default())
    }
}

impl<'de, Ctx> bincode::BorrowDecode<'de, Ctx> for CameraTrack {
    fn borrow_decode<D: bincode::de::BorrowDecoder<'de, Context = Ctx>>(
        _: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        Ok(Self::default())
    }
}
