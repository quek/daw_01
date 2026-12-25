//! カメラのレーンとショットの型 (`docs/plan_daw_screen_mv.md` §5.2)。
//!
//! `Song.camera` として `LoadSong` の wire を渡る `Song` の中に居るが、engine は使わないので **wire には空で載せる**
//! ([`CameraTrack`] の手書き bincode)。その形を変えたら検出できるよう `common/build.rs` の `WIRE_SOURCES` に登録する。
//! 式と時間操作は `camera_ops.rs` (登録しない)。

use serde::{Deserialize, Serialize};

use super::{AutomationLaneKey, FollowMode, PanelLayout, RackPanelKey};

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

/// ショットが覚える画面の状態。解像度に依らない形で持つ: 横は拍、行の高さと縦の位置はレーン領域や行に対する割合。
/// 文字が固定 px の欄 (ヘッダ / インスペクタ / マスターパネル) の幅は px のまま。
///
/// 指す track / device が消えても剪定せず、適用するときに無いものを飛ばす (Undo で戻る)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShotLook {
    // ---- アレンジの横 ----
    /// 左端。**ショットの頭からの差** (拍、負もある) なので、時間操作は `Shot::start_beat` だけを動かせばよい。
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
    pub inspector_collapsed: Vec<String>,
    pub inspector_open_details: Vec<String>,
    pub open_rack_panels: Vec<RackPanelKey>,
    pub collapsed_parallel_nodes: Vec<u64>,
    // ---- マスターパネル ----
    pub master_panel_open: bool,
    pub master_panel_w: f32,
    pub master_panel_sections: [f32; 4],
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
            inspector_collapsed: Vec::new(),
            inspector_open_details: Vec::new(),
            open_rack_panels: Vec::new(),
            collapsed_parallel_nodes: Vec::new(),
            master_panel_open: false,
            master_panel_w: 240.0,
            master_panel_sections: [0.25; 4],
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
