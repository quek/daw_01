//! プロジェクトに同梱する GUI 表示状態 ([`ViewState`])。`model.rs` の肥大化を避けて
//! 分離 (r.md #96 で下部パネルの開閉を加えた際に分割)。**serde 専用** で IPC を渡らない
//! ので `common/build.rs` の `WIRE_SOURCES` 対象外。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::{
    AudioEditorViewState, AutomationClipKey, AutomationLaneKey, ClipKey, EditorPanelPlace, EditorWindowGeometry,
    FollowMode, LauncherLayout, LoopRegion, PianoRollViewState, default_true,
};

/// プロジェクトに同梱する GUI 表示状態のスナップショット。
/// `AppData` (live SSoT) から save 時に `snapshot_view_state` で作り、load 時に
/// `restore_view_state` で流し込む。**serde 専用** (bincode derive 無し) ＝ IPC を渡らない。
/// `ClipKey` は struct で JSON の map key にできないため、per-clip view は
/// `Vec<(ClipKey, _)>` で持つ。各フィールドは `#[serde(default)]` で前方互換。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ViewState {
    // ---- Arrangement (タイムラインは曲に 1 つ = グローバル) ----
    #[serde(default)]
    pub arrange_zoom_x: f32,
    #[serde(default)]
    pub arrange_scroll_beat: f64,
    #[serde(default)]
    pub arrange_track_top: f32,
    #[serde(default)]
    pub arrange_track_row_h: f32,
    #[serde(default)]
    pub arrange_header_w: f32,
    /// per-track の行高 override (track_id → px)。
    #[serde(default)]
    pub track_row_overrides: HashMap<u32, u16>,
    /// automation lane を展開中の track_id (順序非依存、save 時に sort)。
    #[serde(default)]
    pub expanded_automation_tracks: Vec<u32>,
    /// オートメーションレーンの表示行高 (`track_row_overrides` のレーン版)。
    ///
    /// **model の `AutomationLane.height_px` とは別の面**で、こちらは「見方の都合」
    /// (Fit / `Z` 縦ズームの結果) を持つ。ここが保存されないと、Fit した直後に
    /// 保存しても開き直しで model の `height_px` が復活する — 過去に `Z` で
    /// 画面いっぱいへ拡大したレーンがあると、**そのレーン 1 本がビューポートを
    /// 占有して全トラックが画面外へ押し出される**。トラック行高
    /// (`arrange_track_row_h`) は保存されるので、片側だけ Fit が効いた状態になる。
    #[serde(default)]
    pub automation_lane_row_overrides: Vec<(AutomationLaneKey, u16)>,
    #[serde(default)]
    pub master_row_automation_expanded: bool,
    /// v37: アレンジで隠しているオートメーションレーン (既定は表示、隠したものだけ持つ)。
    /// パラメータを触ったときに自動生成されるレーンがここへ入り、Alt+A で全部出す。
    /// 「見方の都合」 なので dirty は立てないが保存する。save 時に sort、消えたレーンは落とす。
    /// v36 以前は `AutomationLane.visible` (Song 側) だったので loader が移す。
    #[serde(default)]
    pub hidden_automation_lanes: Vec<AutomationLaneKey>,
    /// 再生中プレイヘッド追従スクロールの方式 (Alt+F で循環)。旧 .daw は
    /// フィールド欠落 → `FollowMode::default()` (= Page) で読まれる。
    #[serde(default)]
    pub arrange_follow: FollowMode,
    /// 再生ループ (ON/OFF + 範囲)。 ズーム / スクロールと同じ「聴き方の都合」 として
    /// ここに永続化する (`Song` には無い = 変えても `*` が付かない)。 旧 `.daw` は
    /// `Song.loop_start_beat` / `loop_end_beat` を持つので、`crate::project::load_project`
    /// が読み出して [`crate::project::LoadedProject::loop_region`] へ移す。
    #[serde(default)]
    pub loop_region: LoopRegion,
    // ---- Snap / grid / piano roll モード ----
    #[serde(default)]
    pub arrange_snap_enabled: bool,
    #[serde(default)]
    pub arrange_snap_choice: u8,
    /// エディタの段 (ピアノロール / Audio Editor / Automation Editor) のグリッド。旧名は、ピアノロールだけの設定だった頃のもの。
    #[serde(default, alias = "pianoroll_snap_enabled")]
    pub editor_snap_enabled: bool,
    #[serde(default, alias = "pianoroll_snap_choice")]
    pub editor_snap_choice: u8,
    #[serde(default)]
    pub piano_roll_fold: bool,
    #[serde(default)]
    pub snap_on_draw: bool,
    /// r.md #157: piano_roll のコード適合の表示 (ノートの色分け + 構成音のガイド)。
    /// フィールドの無い旧ファイルは既定の ON。
    #[serde(default = "default_true")]
    pub piano_roll_chord_guide: bool,
    /// r.md #163: piano_roll 下段のレーンが見せて編集する値 (ベロシティ / 発音確率)。
    /// 見方の都合なので dirty は立てない。フィールドの無い旧ファイルはベロシティ。
    #[serde(default)]
    pub piano_roll_lane: PianoRollLane,
    #[serde(default)]
    pub snap_live_input: bool,
    // ---- 右カラムの段 (アレンジ / Mixer / エディタ) ----
    /// 開閉と高さ。これを持たない旧ファイル (下部パネルが Mixer / Piano Roll の **タブ** だった頃の
    /// `bottom_panel` / `arrangement_split_ratio`) は、`crate::project::load_project` が deserialize の
    /// 前に移す。
    #[serde(default)]
    pub panels: PanelLayout,
    // ---- per-clip view (Ableton Live / Bitwig 流) ----
    #[serde(default)]
    pub piano_roll_views: Vec<(ClipKey, PianoRollViewState)>,
    #[serde(default)]
    pub audio_editor_views: Vec<(ClipKey, AudioEditorViewState)>,
    /// Automation Editor のズーム / スクロール。`start_beat` はクリップの窓ローカル拍
    /// (窓の左端 = 0)。entry が無いクリップは全体表示。
    #[serde(default)]
    pub automation_editor_views: Vec<(AutomationClipKey, AudioEditorViewState)>,
    // ---- プラグインエディタ窓のジオメトリ (r.md #65) ----
    /// device_id → 最後に観測したエディタ窓の位置 / client サイズ。
    /// save 時に **現存する device の分だけ**を device_id 昇順で書き出す
    /// (per-clip view と同じ orphan GC + 決定的順序の idiom)。
    #[serde(default)]
    pub plugin_editor_windows: Vec<(u64, EditorWindowGeometry)>,
    /// device_id → 本体の中に出したエディタの見え方 (同じく現存する device の分だけ、device_id 昇順)。
    #[serde(default)]
    pub plugin_editor_panels: Vec<(u64, EditorPanelPlace)>,
    // ---- クリップランチャー (r.md #87) ----
    // どれも「聴き方 / 見方の都合」なので **`*` は立てない**が保存はする
    // (ズーム / スクロールと同じ扱い、`docs/plan_rmd_87_clip_launcher.md` §1.3)。
    // 曲の一部 (列・セル・主導権) は `Song` 側に居る。
    /// ランチャー帯とアレンジのレーンをどう見せるか。
    #[serde(default)]
    pub launcher_layout: LauncherLayout,
    /// [`LauncherLayout::Both`] のときのランチャー帯の幅 (px)。`Tab` で
    /// レイアウトを一巡して戻ってきたとき、手で決めたこの幅に復帰する。
    /// `0` 以下 = 未設定 (表示側の既定幅)。
    #[serde(default)]
    pub launcher_width: f32,
    /// シーン 1 列の幅 (px)。全列共通。`0` 以下 = 未設定 (表示側の既定幅)。
    #[serde(default)]
    pub launcher_scene_col_w: f32,
    /// ランチャー帯の横スクロール位置 (列数、小数可)。
    #[serde(default)]
    pub launcher_scroll_scene: f32,
    /// r.md #110: 折り畳んでいる Parallel / chain の id (既定は展開、閉じたものだけ持つ)。
    /// 「見方の都合」 なので dirty は立てないが保存する。 save 時に sort、消えた id は落とす。
    #[serde(default)]
    pub collapsed_parallel_nodes: Vec<u64>,
    /// 畳んでいるグループトラックの track_id (アレンジとミキサー共通。既定は展開、畳んだものだけ持つ)。
    /// 「見方の都合」なので dirty は立てないが保存する。save 時に sort、消えた id は落とす。
    #[serde(default)]
    pub collapsed_groups: Vec<u32>,
    /// r.md #129 Q18: 開いている Rack Par (plugin / 映像 FX / VOICEVOX / 字幕 / Transform / Native /
    /// Limiter)。「見方の都合」なので dirty は立てないが保存する。save 時に sort、存在しない device は落とす。
    #[serde(default)]
    pub open_rack_panels: Vec<RackPanelKey>,
    /// r.md #158: インスペクタで畳んでいる帯 (既定は開、畳んだものだけ持つ)。**id の文字列**で持つ
    /// (`"clip.audio"` / `"track.rack"` 等、正本は daw_gui の `InspectorBand::id`) — 新しい版が足した種類を
    /// 古い版が読んでも、知らない id を捨てるだけで読み込みを失敗させない。「見方の都合」なので dirty は
    /// 立てないが保存する。
    #[serde(default)]
    pub inspector_collapsed: Vec<String>,
    /// r.md #158: インスペクタで開いている「詳細」(既定は閉、開いたものだけ持つ)。id の文字列。
    #[serde(default)]
    pub inspector_open_details: Vec<String>,
    /// r.md #157: コードトラックの帯を隠しているか (既定は表示)。「見方の都合」。
    #[serde(default)]
    pub chord_lane_hidden: bool,
    /// カメラのレーンの帯を隠しているか。
    #[serde(default)]
    pub camera_lane_hidden: bool,
    /// r.md #157: コード名の表記 (音名 / 数字 / ローマ数字)。「見方の都合」。
    #[serde(default)]
    pub chord_notation: crate::chord_name::ChordNotation,
    /// r.md #157: コードの試聴 / voicing / 検出の設定 (聴き方 / 道具の都合なので Song に載せない)。
    #[serde(default)]
    pub chord_tools: ChordToolsView,
}

/// コードトラックの試聴・voicing・検出の設定 (r.md #157 §3.4)。「聴き方 / 道具の都合」なので
/// dirty は立てないが保存する。
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct ChordToolsView {
    /// コードの試聴を鳴らすトラック (Q7: 既存の音源トラックを 1 本)。`None` = 無音。
    #[serde(default)]
    pub audition_track: Option<u32>,
    /// 再生中もコードトラックを試聴トラックで鳴らす。
    #[serde(default)]
    pub audition_while_playing: bool,
    /// 試聴とノート化の並べ方。
    #[serde(default)]
    pub voicing: crate::chord_voicing::Voicing,
    /// 「コードを抽出…」の設定 (MIDI / オーディオ共通)。
    #[serde(default)]
    pub detect: crate::chord_detect::DetectOptions,
}

/// Rack の Par パネル 1 枚の鍵 (r.md #129 Q18)。serde 専用で IPC を渡らない。
/// widget id の鍵にもこれを使う (同じ形の enum を増やさない)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RackPanelKey {
    /// device (plugin / native / Parallel) の Par。
    Device(u64),
    /// master のフェーダー後 Limiter の Par (device ではない)。
    MasterLimiter,
}

/// 右カラムの段の開閉と高さ ([`ViewState::panels`])。上から **アレンジ / Mixer / エディタ** の順に積む
/// (Bitwig / Live と同じく、エディタを開いても Mixer は残る)。「見方の都合」なので dirty は立てないが保存する。
///
/// 高さは右カラムの高さに対する割合で持つ (窓の大きさを変えると比例して変わる)。アレンジは残りを使う。
///
/// 欠けたフィールドは [`Default`] の値で読む (struct 単位の `serde(default)` — フィールド単位にすると `mixer_open`
/// だけ欠けたファイルが `false` で読めて既定と食い違う)。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelLayout {
    pub mixer_open: bool,
    pub editor_open: bool,
    /// エディタの段で見せるタブ (閉じても覚えている)。知らないタブ (新しい版が足したもの) はクリップのタブで読む
    /// — 読み込み全体を失敗させない。
    #[serde(deserialize_with = "lenient_editor_tab")]
    pub editor_tab: EditorTab,
    /// アレンジを畳んでいる (Mixer / エディタが右カラムの全高を使う)。下の段が 1 つも開いていなければ効かない。
    pub arrangement_collapsed: bool,
    /// Mixer の段の高さ。EQ / Comp の帯・Sends の行・クリップの格子を開いて伸びたぶんは含まない (それらは
    /// フェーダーを動かさないよう、表示のときに上へ足す)。
    pub mixer_frac: f32,
    /// エディタの段の高さ。
    pub editor_frac: f32,
}

/// [`PanelLayout::editor_tab`] を読む。知らない名前は [`EditorTab::Clip`]。
fn lenient_editor_tab<'de, D: serde::Deserializer<'de>>(d: D) -> Result<EditorTab, D::Error> {
    Ok(match String::deserialize(d)?.as_str() {
        "Sampler" => EditorTab::Sampler,
        "MidiCapture" => EditorTab::MidiCapture,
        "Lyrics" => EditorTab::Lyrics,
        _ => EditorTab::Clip,
    })
}

/// エディタの段のタブ ([`PanelLayout::editor_tab`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EditorTab {
    /// クリップのエディタ (Piano Roll / Audio Editor / Automation Editor のうち開いたクリップに合うもの)。
    #[default]
    Clip,
    /// Global Sampler (`docs/plan_global_sampler.md`)。
    Sampler,
    MidiCapture,
    /// 歌詞シート (`docs/plan_daw_screen_mv.md` P6)。
    Lyrics,
}

/// r.md #163: piano_roll 下段のレーン ([`ViewState::piano_roll_lane`]) が見せて編集する値。
/// どちらも同じロリポップ・同じドラッグ規則で、上下の振れ幅だけが違う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PianoRollLane {
    /// ノートのベロシティ (`Note::velocity`、0..=127)。
    #[default]
    Velocity,
    /// ノートの発音確率 (`Note::probability`、0..=100 %)。
    Probability,
}

/// 段の高さの既定値 (旧レイアウトの下部パネルの既定の取り分と同じ)。
pub const DEFAULT_TIER_FRAC: f32 = 0.35;
/// 段の高さとして受け付ける範囲 (壊れた保存値で段が消える / 画面を埋めるのを防ぐ)。
pub const TIER_FRAC_RANGE: (f32, f32) = (0.05, 0.95);

impl Default for PanelLayout {
    /// 新しいプロジェクト: Mixer だけ開いている (旧レイアウトの既定と同じ見え方)。
    fn default() -> Self {
        Self {
            mixer_open: true,
            editor_open: false,
            editor_tab: EditorTab::Clip,
            arrangement_collapsed: false,
            mixer_frac: DEFAULT_TIER_FRAC,
            editor_frac: DEFAULT_TIER_FRAC,
        }
    }
}

impl PanelLayout {
    /// 下部パネルが 1 つのタブ切り替えだった頃の保存値から作る。`bottom_panel`: `None` = 閉じている /
    /// `Some(0)` = Mixer / `Some(1)` = Piano Roll / `Some(2)` = Sampler / `Some(3)` = MIDI Capture。
    /// `split_ratio` = アレンジの取り分 (`0` 以下 / NaN = 未設定)。下部パネルの高さは、開いていた方の段の
    /// 高さとして引き継ぐ (もう片方も同じ高さで開く)。
    #[must_use]
    pub fn from_legacy(bottom_panel: Option<u8>, split_ratio: f32) -> Self {
        let lower = if split_ratio.is_finite() && split_ratio > 0.0 { 1.0 - split_ratio } else { DEFAULT_TIER_FRAC };
        Self {
            mixer_open: bottom_panel == Some(0),
            editor_open: matches!(bottom_panel, Some(1..=3)),
            editor_tab: match bottom_panel {
                Some(2) => EditorTab::Sampler,
                Some(3) => EditorTab::MidiCapture,
                _ => EditorTab::Clip,
            },
            arrangement_collapsed: false,
            mixer_frac: lower,
            editor_frac: lower,
        }
        .sanitized()
    }

    /// 読んだ値を受け付ける範囲へ寄せる (NaN / 範囲外は既定値)。
    #[must_use]
    pub fn sanitized(self) -> Self {
        let frac = |f: f32| if f.is_finite() { f.clamp(TIER_FRAC_RANGE.0, TIER_FRAC_RANGE.1) } else { DEFAULT_TIER_FRAC };
        Self { mixer_frac: frac(self.mixer_frac), editor_frac: frac(self.editor_frac), ..self }
    }

    /// アレンジが実際に畳まれているか (畳む指定があっても、下の段が無ければアレンジが全高を使う)。
    #[must_use]
    pub fn arrangement_hidden(&self) -> bool {
        self.arrangement_collapsed && (self.mixer_open || self.editor_open)
    }

    /// エディタの段でクリップのエディタ (Piano Roll / Audio Editor / Automation Editor) を見せているか。
    #[must_use]
    pub fn clip_editor_shown(&self) -> bool {
        self.editor_open && self.editor_tab == EditorTab::Clip
    }

    /// エディタの段で `tab` を見せているか。
    #[must_use]
    pub fn editor_shows(&self, tab: EditorTab) -> bool {
        self.editor_open && self.editor_tab == tab
    }
}
