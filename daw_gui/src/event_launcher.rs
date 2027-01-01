//! r.md #87 クリップランチャーの GUI イベントと、その周辺の値型。
//!
//! [`AppEvent::Launcher`](crate::event::AppEvent::Launcher) が包む
//! [`LauncherEvent`] 1 本にランチャー操作を全部集約する。 `AppEvent` へ 25 個の
//! variant を並べないのは、 `AppData::handle_event` の巨大 match が
//! 実コード 1,000 行 budget (不変条件 9) の天井に張り付いていて **1 行も足せない**
//! から — 「1 arm = 1 サブ enum」 は既存の `AppEvent::Audio` / `AppEvent::Plugin`
//! (protocol event の direct-wrap) と同じ形なので、新しい流儀を作ってもいない。
//!
//! ここに置くのは **daw_gui が自分で持てるもの**だけ。 `Scene` / `SessionClip` /
//! `LaunchSettings` / `FollowAction` / `RowPlayback` は
//! [`common::model::session`] が SSoT で、この module はそれを **参照する**
//! (mirror 型を作らない)。
//!
//! ## 他の束との接点
//!
//! - **ランチャー帯の widget**: 押されたものを `LauncherIntent` で返し、`view::launcher_bridge` がここの
//!   [`LauncherEvent`] にして流す。
//! - **engine への送信**: [`LauncherAudioCommand`] を
//!   [`AppData::send_launcher_audio`](crate::state::AppData::send_launcher_audio) が
//!   `common::protocol::AudioCommand` へ 1:1 で写す (送信側はその 1 関数に閉じている)。
//! - **MIDI 割り当て**: 表は `Song.midi_bindings` **1 本**で、連続値のパラメータ (CC) と
//!   ランチャー操作 (ノート / CC) が同じ場所に載る (`common::model::MidiBindInput` /
//!   `BindingTarget`)。読み書きは `AppData::launcher_bindings` /
//!   `add_launcher_binding` / `clear_launcher_bindings` の 3 本だけを通す。

use common::model::{
    AutomationClipKey, AutomationLaneKey, ClipKey, FollowAction, FollowActionKind, LaunchMode,
    LaunchQuantize, LaunchSettings,
};

use common::protocol::CellPress;
use crate::widgets::select_modifier::SelectModifier;

/// ランチャーの **行** = 主導権 ([`RowPlayback`](common::model::RowPlayback)) を
/// 持つ単位。 arrangement の 1 行と 1:1 で、通常トラック行と展開した
/// オートメーションレーン行の両方がある (計画書 Q4)。
///
/// マスター行 (`MASTER_TRACK_ID`) は自分のクリップを持たないので
/// [`Self::Track`] にはならない。 マスターのオートメーションレーン
/// (`Song.song_lanes`) は `AutomationLaneKey { track: MASTER_TRACK_ID, .. }` で
/// [`Self::Lane`] として通る (`Song::automation_lane_by_key_mut` がそう解決する)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LauncherRow {
    /// 通常トラックの行 (`Track::id`)。
    Track(u32),
    /// 展開したオートメーションレーンの行。
    Lane(AutomationLaneKey),
}

impl LauncherRow {
    /// この行が属するトラック (レーン行なら親トラック / マスター sentinel)。
    #[must_use]
    pub fn track_id(self) -> u32 {
        match self {
            Self::Track(id) => id,
            Self::Lane(k) => k.track,
        }
    }

    /// レーン行ならそのレーン。
    #[must_use]
    pub fn lane_key(self) -> Option<AutomationLaneKey> {
        match self {
            Self::Track(_) => None,
            Self::Lane(k) => Some(k),
        }
    }
}

/// ランチャーのセルを見せる面 (アレンジのランチャー帯 / Mixer の格子)。セルを選んだ面 (クリック / 矢印) を
/// 運び、面ごとに違う 2 つを決める:
///
/// - **行の並び** ([`AppData::launcher_rows_in`](crate::app::AppData::launcher_rows_in)) — 違うのはマスターの
///   レーン (`song_lanes`) の位置だけ。帯はアレンジと同じく先頭 (一番上)、Mixer の格子は末尾 (シーンの列の左隣、
///   `view::mixer_columns`)。Shift+click / Shift+矢印の長方形はこの並びで解く (面の見た目と違う並びで解くと、
///   画面で挟んでいない行のセルまで選ばれる)。
/// - **矢印キーの向き** — 帯は 行 = 縦 / シーン = 横、Mixer の格子は縦横が入れ替わる (行 = 横の列 / シーン = 縦)。
///   矢印は焦点を最後に置いた面 (`LauncherUiState::focus_pane`) の画面上の向きで動く。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LauncherPane {
    #[default]
    Band,
    Mixer,
}

impl LauncherPane {
    /// 改名の入力欄などを出す面。
    #[must_use]
    pub fn surface(self) -> crate::state::RenameSurface {
        match self {
            Self::Band => crate::state::RenameSurface::Header,
            Self::Mixer => crate::state::RenameSurface::Mixer,
        }
    }

    /// [`Self::surface`] の逆。
    #[must_use]
    pub fn of_surface(surface: crate::state::RenameSurface) -> Self {
        match surface {
            crate::state::RenameSurface::Header => Self::Band,
            crate::state::RenameSurface::Mixer => Self::Mixer,
        }
    }

    /// もう片方の面。
    #[must_use]
    pub fn other(self) -> Self {
        match self {
            Self::Band => Self::Mixer,
            Self::Mixer => Self::Band,
        }
    }

    /// 画面の向きの移動 (`dx` = 右が正 / `dy` = 下が正) を (行, シーン) の移動へ。
    #[must_use]
    pub fn row_scene_delta(self, dx: i32, dy: i32) -> (i32, i32) {
        match self {
            Self::Band => (dy, dx),
            Self::Mixer => (dx, dy),
        }
    }
}

/// ランチャーの **セル** 1 つ。`clip_id` は行の中で一意
/// (`clips` と `session_clips` が同じ id 空間を共有する) なので、
/// arrangement のクリップと同じ `ClipKey` / `AutomationClipKey` で指せる
/// (計画書 §3.3)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LauncherCellKey {
    Track(ClipKey),
    Lane(AutomationClipKey),
}

impl LauncherCellKey {
    /// このセルが乗っている行。
    #[must_use]
    pub fn row(self) -> LauncherRow {
        match self {
            Self::Track(k) => LauncherRow::Track(k.track_id),
            Self::Lane(k) => LauncherRow::Lane(k.lane_key()),
        }
    }

    /// 行内で一意なクリップ id。
    #[must_use]
    pub fn clip_id(self) -> u32 {
        match self {
            Self::Track(k) => k.clip_id,
            Self::Lane(k) => k.clip,
        }
    }
}

/// インスペクタ「ローンチ」セクションの 1 操作。 複数選択へ同じ編集を
/// broadcast するので、「どの field を何にするか」 だけを運ぶ
/// (値の解決は view、 適用は handler)。
///
/// `Follow*` はセルの [`LaunchSettings::follow`] にも列の
/// [`Scene::follow`](common::model::Scene::follow) にも同じ意味で当たるので、
/// 1 つの enum を両方が共有する ([`Self::apply_follow`])。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LaunchEdit {
    Quantize(LaunchQuantize),
    Mode(LaunchMode),
    Looping(bool),
    Legato(bool),
    FollowEnabled(bool),
    FollowA(FollowActionKind),
    FollowB(FollowActionKind),
    /// 0..=100 (%)。`b` の確率は `100 - chance_a`。
    FollowChanceA(u8),
    /// `true` = Linked (クリップ終端で発火) / `false` = Unlinked (時間で発火)。
    FollowLinked(bool),
    FollowTimeBeats(f64),
    FollowMultiplier(u8),
}

impl LaunchEdit {
    /// セルの [`LaunchSettings`] へ適用する。
    pub fn apply(self, s: &mut LaunchSettings) {
        match self {
            Self::Quantize(q) => s.quantize = q,
            Self::Mode(m) => s.mode = m,
            Self::Looping(v) => s.looping = v,
            Self::Legato(v) => s.legato = v,
            _ => {
                self.apply_follow(&mut s.follow);
            }
        }
    }

    /// [`FollowAction`] へ適用する。 フォローアクション以外の variant なら
    /// 何もせず `false` (列の編集はこちらだけを使うので、 誤って
    /// `Quantize` を渡しても黙って無視される)。
    pub fn apply_follow(self, f: &mut FollowAction) -> bool {
        match self {
            Self::FollowEnabled(v) => f.enabled = v,
            // 行動を選んだら有効にする (EQ / Comp のノブと同じ「触ったら ON」)。「次のセル」を
            // 選んだのに別の 有効 トグルを押すまで何も起きない、が「効かない」に見えていた。
            Self::FollowA(k) => {
                f.a = k;
                if k != FollowActionKind::NoAction {
                    f.enabled = true;
                }
            }
            Self::FollowB(k) => {
                f.b = k;
                if k != FollowActionKind::NoAction {
                    f.enabled = true;
                }
            }
            Self::FollowChanceA(v) => f.chance_a = v.min(100),
            Self::FollowLinked(v) => f.linked = v,
            Self::FollowTimeBeats(v) => f.time_beats = FollowAction::clamp_time_beats(v),
            Self::FollowMultiplier(v) => f.multiplier = v.max(1),
            _ => return false,
        }
        true
    }
}

/// セルの移動 / 複製 1 件 (drag&drop の release で確定する形)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LauncherCellMove {
    pub from: LauncherCellKey,
    pub to_row: LauncherRow,
    /// 落とした先の列を **表示順 index** で指す。 空きプレースホルダ列に落とせる
    /// ように id ではなく index で受け、handler が `Song::ensure_scene_at` で
    /// 実体化してから id へ解決する。
    pub to_scene_index: usize,
}

/// アレンジ側で掴んだクリップ。トラック行の MIDI / オーディオと、オートメーション
/// レーン行のクリップ — セルの 2 種 ([`LauncherCellKey`]) と 1:1 で、帯へ落とせるのは
/// どちらも同じ (行き先は同じ種別の行だけ)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangementClipRef {
    Track(ClipKey),
    Lane(AutomationClipKey),
}

impl ArrangementClipRef {
    /// クリップが居る行。
    #[must_use]
    pub fn row(self) -> LauncherRow {
        match self {
            Self::Track(k) => LauncherRow::Track(k.track_id),
            Self::Lane(k) => LauncherRow::Lane(k.lane_key()),
        }
    }
}

/// アレンジのクリップを**セルへ**落とした 1 件。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipToCellDrop {
    pub from: ArrangementClipRef,
    /// 運ぶ区間 (曲の拍)。クリップの一部だけなら、残りはアレンジに残る。
    pub span: (f64, f64),
    pub to_row: LauncherRow,
    /// [`LauncherCellMove::to_scene_index`] と同じ理由で **表示順 index**。
    pub to_scene_index: usize,
}

/// セルを**アレンジのレーンへ**落とした 1 件。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellToArrangerDrop {
    pub from: LauncherCellKey,
    pub to_row: LauncherRow,
    /// 落とした先の開始拍 (widget が snap 済で渡す)。
    pub to_start_beat: f64,
}

/// ドロップの意味。 既存のクリップ規約そのまま (素で移動 / `Ctrl` でリンクコピー /
/// `Ctrl+Shift` で独立コピー、`docs/plan_clip_share_clone.md`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherDropMode {
    Move,
    CopyLinked,
    CopyIndependent,
}

/// handler が engine へ送るランチャー操作の **GUI 側の形**。
///
/// [`AppData::send_launcher_audio`](crate::state::AppData::send_launcher_audio) が
/// `common::protocol::AudioCommand` へ 1:1 で写す。行を `LauncherRow` (GUI の語彙) の
/// まま持てるので、呼び出し側が `(track_id, lane_id)` へ潰す必要がない。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LauncherAudioCommand {
    /// セルを撃つ / 止める / 離す。`immediate` = 量子化を待たず今すぐ (r.md #126 の Alt+click)。
    LaunchCell { row: LauncherRow, clip_id: u32, press: CellPress, immediate: bool },
    /// セルを `phase_beats` (セルの `start_beat` からの拍) の位置から鳴らす。
    /// [`LaunchMode`] は見ない (押下 / 離しの対を持たない操作)。
    LaunchCellFrom { row: LauncherRow, clip_id: u32, phase_beats: f64 },
    /// セルを鳴らしている全行を、それぞれのセル内の拍 `phase_beats` へ揃える。
    RephaseRows { phase_beats: f64 },
    /// 列を丸ごと撃つ。空セルの行は停止 (計画書 Q11)。
    LaunchScene { scene_id: u32, pressed: bool, immediate: bool },
    /// `immediate` = 量子化を待たず今すぐ (r.md #126 の Alt+click)。
    StopRow { row: LauncherRow, immediate: bool },
    StopAllRows { immediate: bool },
    SwitchRowToArranger { row: LauncherRow, when: common::protocol::ArrangerReturn },
    /// トラックの行を、いまの録音でアレンジへ録るか。
    SetRowRecording { track: u32, recording: common::protocol::RowRecording },
    SwitchAllToArranger,
    /// セルへの録音 `take` の予約: 始まっていなければ次の小節の頭で始め、始まっていれば次の区切りで終えてループに移る。
    RecordCell { take: u64 },
}

/// ランチャーの GUI イベント。 発生源は 4 つ — ランチャー widget (束 C) /
/// インスペクタ / トランスポート・メニュー・ショートカット / MIDI。
/// **どれも同じ入口 (`AppEvent::Launcher`) を通る**ので、
/// 「セルを撃つ」 の意味が発生源ごとに分岐しない。
#[derive(Debug, Clone, PartialEq)]
pub enum LauncherEvent {
    // ---- 発火 (計画書 §3.1 / §5) --------------------------------------
    /// 行 `row` の、表示順で `scene_index` 番目の場所を押した (まだ無い列も)。セルがあれば撃ち、録音待機のトラックの空セルなら
    /// 録り、ほかの空セルなら行を止める (`AppData::press_slot`)。セルを撃ったときの離しは [`Self::LaunchCell`]
    /// (`AppData::held_press`)。
    PressSlot { row: LauncherRow, scene_index: usize, immediate: bool },
    /// 表示順で `scene_index` 番目の、まだ無い列のシーンか、グループ `group` のまとめセルを撃つ (`AppData::launch_beyond`)。
    LaunchBeyond { group: Option<u32>, scene_index: usize, immediate: bool },
    /// セルを撃つ / 離す。`Song` 側は「ユーザーが最後に撃った状態」だけを
    /// 書き換える (走行位置は engine が持つ、計画書 §1.4)。
    /// `immediate` = 量子化を待たず今すぐ (r.md #126: ▶ の Alt+click)。
    LaunchCell { cell: LauncherCellKey, pressed: bool, immediate: bool },
    /// グループ `group` のまとめセルを撃つ / 離す: 列 `scene_id` にある子孫のセルを一斉に撃ち、その列が空の子孫は止める。
    LaunchGroup { group: u32, scene_id: u32, pressed: bool, immediate: bool },
    /// ピアノロールの `f` = **全体をセル内の拍 `phase_beats` から再生**。
    /// 3 つを同時に行う:
    /// - `cell` をその拍から撃つ ([`LauncherAudioCommand::LaunchCellFrom`]。`Song` 側は
    ///   [`Self::LaunchCell`] と同じく「最後に撃った状態」だけを書く。[`LaunchMode`] は
    ///   見ない — Toggle で鳴っているセルを止めたり Gate で握ったりしない)
    /// - セルを鳴らしている他の全行も同じ拍へ揃える ([`LauncherAudioCommand::RephaseRows`])
    /// - song の playhead を **相対 seek** する (鳴っている `cell` の今の周回を基準に、
    ///   その拍に当たる song 位置へ。アレンジは今いる場所の近くに留まる)。`cell` が
    ///   鳴っていなければ seek せず、停止中ならホームから再生を始める
    ///
    /// Launch の量子化は待たない (アレンジの `f` と同じ即時の頭出し)。
    PlayFromCellBeat { cell: LauncherCellKey, phase_beats: f64 },
    /// 列 (シーン) を撃つ / 離す。
    LaunchScene { scene_id: u32, pressed: bool, immediate: bool },
    /// 行の Stop Clips (ランチャーが握ったまま無音)。 `immediate` = 量子化を待たず今すぐ
    /// (r.md #126: 停止ボタンの Alt+click)。
    StopRow { row: LauncherRow, immediate: bool },
    /// 全行の Stop Clips。
    StopAllRows { immediate: bool },
    /// 行をアレンジ主導へ戻す (Switch Playback to Arranger)。
    RowToArranger { row: LauncherRow },
    /// 全行をアレンジ主導へ戻す (帯の返す列の上端)。
    AllToArranger,
    /// トランスポートのグローバルローンチ量子化。
    SetGlobalQuantize(LaunchQuantize),
    /// r.md #161: フォローアクションの全体 on/off (トランスポートのボタン)。Song は書かない
    /// (`handler::follow_global`)。
    SetFollowActionsEnabled(bool),

    // ---- 表示 (計画書 Q5 / Q5-b) --------------------------------------
    SetLayout(common::model::LauncherLayout),
    /// `Tab` / View メニュー: 両方 → ランチャーのみ → アレンジのみ。
    CycleLayout,
    /// Mixer の格子を開閉する (Mixer の上の `Tab` / View メニュー / 格子の下の名前の帯のクリック)。
    ToggleMixerGrid,

    // ---- 選択とフォーカス ---------------------------------------------
    /// セル本体クリック = 選択 (修飾キーは既存のクリップ規約どおり)。`pane` = クリックした面
    /// (Shift+click の長方形を解く並びと、続く矢印キーの向き)。キーボードの焦点もこのセルへ移る。
    SelectCell { cell: LauncherCellKey, modifier: SelectModifier, pane: LauncherPane },
    /// シーン見出しの本体クリック = **列 (シーン) の選択**。
    ///
    /// これが無いと列そのものを指す手段が無く、列のフォローアクションは
    /// 「その列にセルを持つ行を 1 つ選ぶ」経由でしか触れない (= セルの無い列は
    /// 設定できない)。修飾キーの意味はセル / クリップと同じ規約。
    SelectScene { scene_id: u32, modifier: SelectModifier },
    /// セルのダブルクリック = 選択してからそのセルの編集面を開く
    /// (MIDI ならピアノロール / オーディオならオーディオエディタ / レーン行なら
    /// Automation Editor)。
    /// アレンジのクリップのダブルクリックと**同じ到達先**。
    OpenCellEditor(LauncherCellKey),
    /// **位置** (行 + シーンの表示位置) を選ぶ: 空セルのクリック / Launchpad のパッドの選択。空セルにも置けるので
    /// id ではなく位置で指す (末尾の空きプレースホルダ列も)。選択はそこのセル (空なら空集合) で、
    /// キーボードの焦点もここへ移る — 焦点と選択は 1 つ ([`AppData::select_launcher_slot`])。
    ///
    /// [`AppData::select_launcher_slot`]: crate::app::AppData::select_launcher_slot
    SelectSlot { row: LauncherRow, scene_index: usize, modifier: SelectModifier, pane: LauncherPane },
    /// 面 `pane` でポインタが乗っているセル (描いた面が毎フレーム更新、`None` = その面の外)。
    /// **貼り付け先の解決**に使う — arrangement の `arrange_hovered_track` +
    /// `arrangement_hover_beat` と同じ役割。
    SetHover { pane: LauncherPane, at: Option<(LauncherRow, usize)> },
    /// 矢印キー = 選択 (と焦点) を隣の位置へ移す。`dx` / `dy` は **画面の向き** (右 / 下が正) で、(行, シーン) への
    /// 読み替えは焦点を置いた面が決める ([`LauncherPane::row_scene_delta`])。`extend` = Shift (Shift+click と
    /// 同じ規則で範囲を広げる)。
    MoveFocus { dx: i32, dy: i32, extend: bool },
    /// `Enter`: フォーカス中の場所を押す (`AppData::press_slot`)。
    LaunchFocused,

    // ---- 列 (シーン) の CRUD (計画書 §6) ------------------------------
    /// 表示順 `index` の位置に列を実体化する (プレースホルダ列の右クリック)。
    /// 末尾に足すと「列 5 を右クリックしたのに列 1 が生える」。
    AddSceneAt(usize),
    DeleteScenes(Vec<u32>),
    /// r.md #108: 列を丸ごと複製する (名前 / 色 / フォローアクション + 全行のセル)。
    /// 複製は **選んだ列の直後** に表示順のまま並び、複製後はそちらが選択になる
    /// (Live の Duplicate Scene)。`unique` の意味は [`Self::DuplicateCells`] と同じ。
    DuplicateScenes { scene_ids: Vec<u32>, unique: bool },
    /// 表示順の並べ替え (見出しのドラッグ)。
    MoveScenes { scene_ids: Vec<u32>, gap: usize },
    SetSceneColor { scene_id: u32, color: [f32; 3] },
    /// 「今鳴っているセルを新しいシーンとして取り込む」 (Capture)。
    CaptureScene,
    /// 列 (シーン) のフォローアクション編集。
    SetSceneFollow { scene_ids: Vec<u32>, edit: LaunchEdit },

    // ---- セルの CRUD (計画書 §6) --------------------------------------
    /// 空セルに空クリップを作る (ダブルクリック / 右クリック)。
    /// プレースホルダ列なら `Song::ensure_scene_at` で列も実体化する。
    CreateCell { row: LauncherRow, scene_index: usize },
    /// 空セルに Text クリップを作る (トラック行だけ)。列の実体化は [`Self::CreateCell`] と同じ。
    CreateTextCell { row: LauncherRow, scene_index: usize },
    DeleteCells(Vec<LauncherCellKey>),
    /// `unique = false` でリンク複製 (content 共有) / `true` で独立複製。
    /// 複製先は同じ行の **右隣の空き列**。
    DuplicateCells { cells: Vec<LauncherCellKey>, unique: bool },
    /// ドラッグの release で確定する移動 / コピー。
    MoveCells { moves: Vec<LauncherCellMove>, mode: LauncherDropMode },
    /// アレンジのクリップをセルへ運んだ (帯とレーンを跨ぐドラッグ)。
    DropClipsToCells { drops: Vec<ClipToCellDrop>, mode: LauncherDropMode },
    /// セルをアレンジのレーンへ運んだ。
    DropCellsToArranger { drops: Vec<CellToArrangerDrop>, mode: LauncherDropMode },
    /// 列 (シーン) の見出しをアレンジへ運んだ: 列のセルを全部、それぞれの行へ置く。
    /// `group` があれば、そのグループのまとめセルを運んだ: 受け持つセルだけを置く。
    DropSceneToArranger { scene_id: u32, group: Option<u32>, to_start_beat: f64, mode: LauncherDropMode },

    // ---- ローンチ設定 (計画書 §3.4) ------------------------------------
    SetLaunchSettings { cells: Vec<LauncherCellKey>, edit: LaunchEdit },
    /// セルの長さ (= ループ長、拍)。インスペクタの数値欄 (選択した全セルへ一括)。
    SetCellLength { cells: Vec<LauncherCellKey>, beats: f64 },
    /// トラック行のセルのループ範囲 `[start, end)` (**content-local 拍**)。ピアノロールのルーラーの帯。
    SetCellLoop { cell: common::model::ClipKey, start: f64, end: f64 },

    // ---- MIDI (計画書 §3.5) --------------------------------------------
    /// 次に届いたノート / CC をこの操作へ bind する。
    StartLearn(common::model::BindingTarget),
    CancelLearn,
    /// bind 表を空にする (インスペクタの MIDI 割り当ての「割り当てを全部消す」)。
    ClearBindings,
}

impl LauncherEvent {
    /// r.md #29: この event が undo step を積んだときの履歴ラベル。
    /// `AppEvent::undo_label` から委譲される。
    #[must_use]
    pub fn undo_label(&self) -> &'static str {
        use LauncherEvent as E;
        match self {
            // 再生状態だけを書く event は undo step を積まない (`edit_playback`)。
            // ラベルは match の網羅性のためだけに残す。
            E::PressSlot { .. }
            | E::LaunchBeyond { .. }
            | E::LaunchCell { .. }
            | E::LaunchGroup { .. }
            | E::PlayFromCellBeat { .. }
            | E::LaunchScene { .. }
            | E::LaunchFocused => "セルを撃つ",
            E::StopRow { .. } | E::StopAllRows { .. } => "ランチャーを止める",
            E::RowToArranger { .. } | E::AllToArranger => "アレンジに戻す",
            E::AddSceneAt(..) | E::CaptureScene => "シーン追加",
            E::DeleteScenes(..) => "シーン削除",
            E::DuplicateScenes { .. } => "シーン複製",
            E::MoveScenes { .. } => "シーン並べ替え",
            E::SetSceneColor { .. } => "シーン色変更",
            E::CreateCell { .. } => "セル作成",
            E::CreateTextCell { .. } => "テキストクリップ追加",
            E::DeleteCells(..) => "セル削除",
            E::DuplicateCells { .. } => "セル複製",
            E::MoveCells { .. } => "セル移動",
            E::DropClipsToCells { .. } => "セルへ運ぶ",
            E::DropCellsToArranger { .. } => "アレンジへ運ぶ",
            E::DropSceneToArranger { group: Some(_), .. } => "アレンジへ運ぶ",
            E::DropSceneToArranger { group: None, .. } => "シーンをアレンジへ運ぶ",
            E::SetLaunchSettings { .. } => "ローンチ設定",
            E::SetCellLength { .. } => "セルの長さ",
            E::SetCellLoop { .. } => "セルのループ範囲",
            E::SetSceneFollow { .. } => "フォローアクション",
            // 非編集 (表示 / 選択 / MIDI learn) は snapshot を積まないので
            // ラベルは記録されない。
            _ => crate::state::song_doc::GENERIC_UNDO_LABEL,
        }
    }

    /// 押して撃ったものを、離したときに送るもの。`None` = 押した瞬間だけで済む操作。
    #[must_use]
    pub fn release(&self) -> Option<Self> {
        match *self {
            Self::LaunchCell { cell, .. } => Some(Self::LaunchCell { cell, pressed: false, immediate: false }),
            Self::LaunchGroup { group, scene_id, .. } => {
                Some(Self::LaunchGroup { group, scene_id, pressed: false, immediate: false })
            }
            Self::LaunchScene { scene_id, .. } => {
                Some(Self::LaunchScene { scene_id, pressed: false, immediate: false })
            }
            _ => None,
        }
    }
}
