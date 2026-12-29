//! ショットが切り替える画面の見方と、当てている間の退避 (`docs/plan_daw_screen_mv.md` §5.3)。

use std::collections::{BTreeSet, HashMap, HashSet};

use common::model::{
    AudioEditorViewState, AutomationClipKey, AutomationLaneKey, ClipKey, FollowMode, LauncherLayout, PanelLayout,
    PianoRollLane, PianoRollViewState, RackPanelKey, Shot,
};

use super::chord_band::ChordBandView;
use super::inspector_view::InspectorFolds;
use super::{ProjectState, SelectionState};
use super::AppData;
use crate::app_types::{EditSurface, ARRANGE_PX_PER_BEAT, ARRANGE_TRACK_HEIGHT};
use crate::handler::device_window::DeviceWindow;

/// カメラのショット ([`common::model::ShotLook`]) が切り替える見方。手元の画面での値そのもの (px)。
///
/// 「見方の都合」のうち画面に出るものは全部ここに置く。置けば、ショットを当てる前の退避 ([`ScreenState`]) と、当てて
/// いる間の保存 (`snapshot_view_state` は退避した方を書く) に自動で入る。snap や新規ノートの長さのような道具の設定は
/// [`super::ProjectView`] に置く。
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenLook {
    /// Par で LFO の代わりにエンベロープを出している Auto Filter (device id)。session-only。
    pub auto_filter_envelope: BTreeSet<u64>,
    /// Par でサイドチェインを開いている Auto Filter (device id)。session-only。
    pub auto_filter_sidechain: BTreeSet<u64>,
    /// 折り畳み中の group track id 集合。 group 自身が `kind == Group`
    /// (= 子を持つ) かつこの set に含まれていれば子孫の row を hide。
    /// **arrangement と mixer が共有する SSoT** で、 反転は
    /// `AppEvent::ToggleGroupCollapsed` の 1 経路のみ (r.md #74)。
    /// `ViewState` に保存する (dirty は立てない・Undo 対象外)。track 削除 / ungroup / undo-redo 後の照合で
    /// 生存 id へ prune。
    pub collapsed_groups: HashSet<u32>,
    /// Mixer 帯の組み込み Comp のセクションを開いているか (**全 ch 一括**、
    /// `docs/plan_channel_strip.md` §4)。既定は折り畳み。
    /// session-only: 保存 / Undo 対象外 (見方の都合)。
    pub strip_comp_open: bool,
    /// Mixer 帯の組み込み EQ のセクションを開いているか (同上)。
    pub strip_eq_open: bool,
    /// mixer strip 下部の Sends 帯の送り一覧を開いているか (**全 ch 一括**、r.md #137)。
    /// 既定は開。畳むと帯はヘッダ行 (開閉 ▼ + 「＋ Send」) だけになり、その分
    /// フェーダー / メーターが伸びる。session-only: 保存 / Undo 対象外 (見方の都合)。
    pub sends_band_open: bool,
    /// Mixer の格子 (クリップランチャー、`docs/plan_midi_devices_launchpad.md` Q4) を開いているか。**全トラック
    /// 一括**、既定は閉。session-only: 保存 / Undo 対象外 (見方の都合、EQ / Comp の帯と同じ)。
    pub mixer_launcher_open: bool,
    /// Mixer の格子の最初に見えているシーンの位置 (縦スクロール、行数)。session-only。
    pub mixer_launcher_scroll: usize,
    /// r.md #129 Q11 / Q18: 開いている Rack Par (plugin / 映像 FX / VOICEVOX / 字幕 / Transform /
    /// Native / Limiter)。Par は行ごとに独立して何枚でも開ける。「見方の都合」なので dirty は
    /// 立てないが `ViewState.open_rack_panels` で保存する (存在しない device は保存時に落とす)。
    pub open_rack_panels: BTreeSet<RackPanelKey>,
    /// 本体の中に開いている画面 (内蔵シンセとプラグインのエディタ、下から上)。開閉は保存しない (外部プラグインの窓と
    /// 同じ)。位置は `plugin_editor_panels` が覚える。
    pub device_windows: Vec<DeviceWindow>,
    /// 内蔵 FM シンセの Par でエンベロープを見ている行 (`common::fm4::env_param` の添字。device_id ごと、無ければ OP1)。
    /// session-only。
    pub fm4_selected_env: HashMap<u64, usize>,
    /// r.md #158: インスペクタの帯と「詳細」の開閉 (種類ごとに共通、全トラック共通)。「見方の都合」なので
    /// dirty は立てないが `ViewState.inspector_collapsed` / `inspector_open_details` で保存する。
    pub inspector_folds: InspectorFolds,
    /// gui_01 #028 (M14 Phase 63n-1): automation lane 群を **展開中** の
    /// track id 集合 (Bitwig 流: 既定は折り畳み)。 含まれない track の
    /// `automation_lanes_collapsed = true` を widget へ渡す。 `+` / `-` click
    /// で `ToggleTrackAutomationCollapsed` イベント経由に insert/remove。
    /// 「見方の都合」 なので dirty は立てないが `ViewState` で保存する。
    pub expanded_automation_tracks: HashSet<u32>,
    /// r.md #110: 折り畳んでいる Parallel / chain の id (既定は展開、閉じた id だけ持つ)。
    /// 「見方の都合」 なので dirty は立てないが `ViewState` で保存する。
    pub collapsed_parallel_nodes: HashSet<u64>,
    /// gui_01 #034 (Phase 63n-10): master row の automation 展開状態。
    /// `expanded_automation_tracks` と直交した 1 bool で持つ (= track id
    /// 集合に MASTER_TRACK_ID を入れる方式は sentinel が混ざって SSoT が
    /// 曖昧、 master 専用 field の方が intent が明瞭)。 起動時 false、
    /// `ToggleTrackAutomationCollapsed { track_id: MASTER_TRACK_ID }` で flip。
    /// Undo 対象外、 dirty は立てないが `ViewState` で保存する。
    pub master_row_automation_expanded: bool,
    /// v37: アレンジで隠しているオートメーションレーン (既定は表示、隠したものだけ持つ)。
    /// パラメータを触ったときに自動生成されるレーンが入り、Alt+A (A ボタン) で全部出す /
    /// 全部隠す。「見方の都合」 なので **Song には置かず dirty も立てない**、`ViewState` で保存。
    pub hidden_automation_lanes: HashSet<AutomationLaneKey>,
    /// gui_01 #031 (M14 Phase 63n-6): track ごとの row 高さ override。
    /// `Some(px)` で個別 track 高さ、`None` (= map に entry なし) で
    /// global default `arrange_track_row_h` を使う。 widget の Alt+drag
    /// or 下端 splitter drag で `SetSingleTrackRowH` 発火 → ここに反映。
    /// Alt+wheel は引き続き global を変える (`SetTrackRowH`)。
    /// Undo 対象外、 dirty は立てないが `ViewState` で保存する。
    pub track_row_overrides: HashMap<u32, u16>,
    /// 右カラムの段 (上から アレンジ / Mixer / エディタ) の開閉と高さ。`ViewState::panels` として保存する。
    /// 描き方は `view::right_column`。
    pub panels: PanelLayout,
    /// (B13 r.md #8) Audio Editor の波形 縦 gain (振幅表示の拡大率)。 Alt+wheel で
    /// 増減。 session-only (描画スケールのみ、 model / 音声には非影響)。
    pub audio_editor_vertical_gain: f32,
    /// Audio Editor の表示状態を **クリップごと** (`ClipKey`) に記憶する
    /// (Ableton Live / Bitwig 流)。 entry が無い (= 初回) クリップは
    /// `open_audio_editor` がクリップ全長を見せる初期 view を入れる。 値域は
    /// `audio_editor_view_state` / `set_audio_editor_*` 経由で読み書きし、 描画前に
    /// clip 長で clamp する。 `ViewState.audio_editor_views` として永続化される。
    pub audio_editor_views:
        HashMap<ClipKey, AudioEditorViewState>,
    /// Automation Editor の表示状態 (クリップごと)。`start_beat` は窓ローカル拍。entry が
    /// 無いクリップは全体表示なので、開くだけでは entry を作らない。
    pub automation_editor_views: HashMap<
        AutomationClipKey,
        AudioEditorViewState,
    >,
    pub arrange_zoom_x: f32,
    /// 表示左端の拍。サンプル単位まで拡大しても位置が刻まれないよう f64 (f32 だと 1000 拍目で 1〜2 サンプル刻み)。
    pub arrange_scroll_beat: f64,
    /// 再生中プレイヘッド追従スクロールの方式 (Off / Scroll / Page、 `Alt+F` で循環)。
    /// `ViewState` でプロジェクト単位に保存 (snap 設定と同じ idiom)。 再生中に
    /// ユーザーが手動で横スクロール / ズームすると `Off` に落ちる (ユーザー選択)。
    /// `on_tick` が再生中のみこの mode に応じて `arrange_scroll_beat` を更新する。
    pub arrange_follow: FollowMode,
    /// arrangement の縦 scroll offset (px、 smooth)。 `0.0` で first track
    /// が lanes 上端、 wheel scroll で増減。 widget 側で `SetTrackTop` を
    /// 発火するので handler がここに書き込む。 overscroll (lanes 領域
    /// 外への描画) の scissor は widget 側 (gui_01 #048) の責務。
    pub arrange_track_top: f32,
    /// arrangement の 1 track row 高さ (px)。Alt+wheel で 16..96 に縦ズーム。
    /// default は `ARRANGE_TRACK_HEIGHT`。
    pub arrange_track_row_h: f32,
    /// automation lane の行高 override (= `Z` 縦ズームで選択 automation clip のレーンを
    /// 画面いっぱいに拡大した値 / fit (`X`) が縮めた値。 model の `AutomationLane.height_px` は
    /// 曲の中身なので汚さず、 これで上書き表示する)。
    /// 該当 lane の splitter resize (`set_lane_height`) と `X` (zoom back) で解除。
    /// `track_row_overrides` の lane 版。 Undo 対象外、 dirty は立てないが `ViewState` で保存する。
    pub automation_lane_row_overrides:
        HashMap<AutomationLaneKey, u16>,
    /// arrangement の track header 幅 (px、 default 160.0)。 header と
    /// lanes の境界 (右端 splitter) drag で gui_01 arrangement widget が
    /// `SetHeaderW` を発火 → `SetArrangeHeaderW` 経由でここを更新する。 widget は
    /// 毎フレーム `view.header_w` としてこの値を読む。 Undo 対象外、 dirty は立てないが
    /// `ViewState` で保存する (`arrange_track_row_h` と同じ扱い)。
    pub arrange_header_w: f32,
    /// ピアノロールの表示状態を **クリップごと** (`ClipKey`) に記憶する
    /// (Ableton Live / Bitwig 流)。 旧来のフラットな `pianoroll_zoom_x` 等は撤去し、
    /// `selected_clip` (= 現在ピアノロールで開いているクリップの `ClipKey`) で引く
    /// accessor (`pianoroll_zoom_x()` / `pianoroll_zoom_y()` / `pianoroll_top_pitch()` /
    /// `pianoroll_scroll_beat()`) に一本化した (= 重複所有を作らない、 SSoT)。 entry が
    /// 無い (= 初回選択) クリップは `select_clip` が `fit_piano_roll_to_clip` で埋める。
    /// `ViewState.piano_roll_views` として永続化される。
    pub piano_roll_views:
        HashMap<ClipKey, PianoRollViewState>,
    /// **複数クリップ同時表示**中の共有 viewport (song-absolute scroll)。
    /// 単一表示は per-clip 永続 `piano_roll_views` を使うが、複数表示は表示クリップ集合に
    /// 依存する 1 つの transient viewport を使う (非永続)。`multi_clip_view_key` と組で持ち、
    /// 表示クリップ集合が変わったら union bbox に再 fit する。
    pub multi_clip_view: PianoRollViewState,
    /// `multi_clip_view` がどの表示クリップ集合 (`shown_pianoroll_clips` の
    /// `ClipKey` 列) に対して fit 済かを記録。draw でこれと現在の集合が違えば再 fit。
    pub multi_clip_view_key: Vec<ClipKey>,
    /// Phase 7 B5 (`docs/plan_scale.html` §4.4): piano_roll が Fold mode か。
    /// `true` で out-of-scale 行を非表示 (Ableton K キー Fold to Scale 相当)、
    /// `false` で Highlight mode (root 行強調 + in-scale 通常 + out 行 dim)。
    /// piano_roll snap toolbar の「Fold」 toggle で切替、 dirty は立てないが `ViewState` で保存する。
    /// `Song.scale_changes` が空のときは `view.scale = None` で機能 OFF。
    pub piano_roll_fold: bool,
    /// r.md #157: piano_roll にコード適合 (ノートの色分け + 背景の構成音のガイド) を出すか。
    /// snap toolbar の「Chord」 で切替、 dirty は立てないが `ViewState` で保存する。
    /// 曲にコードが無ければ何も出ない (トグルの値に関係なく)。
    pub piano_roll_chord_guide: bool,
    /// r.md #163: piano_roll 下段のレーンが見せて編集する値 (ベロシティ / 発音確率)。 レーン左の切り替えで
    /// 選ぶ。 dirty は立てないが `ViewState` で保存する。 表示中のクリップが全部歌唱トラックなら、値に
    /// 関係なくベロシティを出す (`widgets::piano_roll::lane::NoteLane::for_shown`)。
    pub piano_roll_lane: PianoRollLane,
    /// ランチャー帯とアレンジのレーンをどう見せるか (`Tab` で巡回)。
    pub launcher_layout: LauncherLayout,
    /// [`LauncherLayout::Both`](LauncherLayout::Both) のときの
    /// ランチャー帯の幅 (px)。`0` 以下 = 未設定 (widget の既定幅)。
    pub launcher_width: f32,
    /// シーン 1 列の幅 (px、全列共通)。`0` 以下 = 未設定 (widget の既定幅)。
    pub launcher_scene_col_w: f32,
    /// ランチャー帯の横スクロール位置 (列数、小数可)。
    pub launcher_scroll_scene: f32,
    /// r.md #157: コードトラックの帯の表示 / 表記 (`ViewState` に保存、dirty は立てない)。
    pub chord_band: ChordBandView,
    /// カメラのレーンの帯を出すか (`ViewState` に保存)。
    pub camera_lane: bool,
    /// Mixer のストリップの横スクロール (px)。session-only。
    pub mixer_scroll_x: f32,
    /// インスペクタの本文の縦スクロール (px)。session-only。
    pub inspector_scroll: f32,
}

impl ScreenLook {
    /// `owner` (track id か `MASTER_TRACK_ID`) のオートメーション行を開く。
    pub fn expand_automation(&mut self, owner: u32) {
        if owner == common::model::MASTER_TRACK_ID {
            self.master_row_automation_expanded = true;
        } else {
            self.expanded_automation_tracks.insert(owner);
        }
    }
}

impl Default for ScreenLook {
    fn default() -> Self {
        Self {
            collapsed_groups: HashSet::new(),
            strip_comp_open: false,
            strip_eq_open: false,
            sends_band_open: true,
            mixer_launcher_open: false,
            mixer_launcher_scroll: 0,
            open_rack_panels: BTreeSet::new(),
            device_windows: Vec::new(),
            fm4_selected_env: HashMap::new(),
            auto_filter_envelope: BTreeSet::new(),
            auto_filter_sidechain: BTreeSet::new(),
            inspector_folds: InspectorFolds::default(),
            expanded_automation_tracks: HashSet::new(),
            collapsed_parallel_nodes: HashSet::new(),
            master_row_automation_expanded: false,
            hidden_automation_lanes: HashSet::new(),
            track_row_overrides: HashMap::new(),
            panels: PanelLayout::default(),
            audio_editor_vertical_gain: 1.0,
            audio_editor_views: HashMap::new(),
            automation_editor_views: HashMap::new(),
            arrange_zoom_x: ARRANGE_PX_PER_BEAT,
            arrange_scroll_beat: 0.0,
            arrange_follow: FollowMode::default(),
            arrange_track_top: 0.0,
            arrange_track_row_h: ARRANGE_TRACK_HEIGHT,
            automation_lane_row_overrides: HashMap::new(),
            arrange_header_w: 160.0,
            piano_roll_views: HashMap::new(),
            multi_clip_view: PianoRollViewState::default(),
            multi_clip_view_key: Vec::new(),
            piano_roll_fold: false,
            piano_roll_chord_guide: true,
            piano_roll_lane: PianoRollLane::Velocity,
            launcher_layout: LauncherLayout::default(),
            launcher_width: 0.0,
            launcher_scene_col_w: 0.0,
            launcher_scroll_scene: 0.0,
            chord_band: ChordBandView::default(),
            camera_lane: true,
            mixer_scroll_x: 0.0,
            inspector_scroll: 0.0,
        }
    }
}

/// 全タブ共通のサイドパネル (インスペクタ / マスターパネル) の見え方。`app_config` に保存する。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SidePanels {
    /// r.md #158: 画面左のトラックインスペクタを出すか。View メニュー / `I` で toggle。
    pub inspector_open: bool,
    /// トラックインスペクタの幅 (px)。右端ドラッグで変わる。読むときは `track_inspector::panel_width`
    /// (有効範囲へクランプ) を通す。
    pub inspector_w: f32,
    /// r.md #50: 画面右端のマスターパネルを出すか。View メニュー / `M` / `Ctrl+Alt+M` で toggle。
    pub master_panel_open: bool,
    /// マスターパネルの幅 (px)。左端ドラッグで変わる。
    pub master_panel_w: f32,
    /// マスターパネルのセクション高さ配分 (MASTER / スペクトラム / オシロ / ゴニオ)。合計 1.0 に正規化されている。
    /// 境界ドラッグで変わる。
    pub master_panel_sections: [f32; 4],
}

/// 1 つのプロジェクトの画面を決める状態一式 (サイドパネル以外)。ショットを当てる前の退避と、カメラが「最後に当てた画面」
/// を覚えて手の操作を見分けるのに使う。
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenState {
    pub look: ScreenLook,
    pub selection: SelectionState,
    pub audio_editor_clip: Option<ClipKey>,
    pub automation_editor_clip: Option<AutomationClipKey>,
    pub pianoroll_focus_clip: Option<ClipKey>,
}

impl ScreenState {
    #[must_use]
    pub fn capture(cur: &ProjectState) -> Self {
        Self {
            look: cur.view.look.clone(),
            selection: cur.selection.clone(),
            audio_editor_clip: cur.peph.audio_editor_clip,
            automation_editor_clip: cur.peph.automation_editor_clip,
            pianoroll_focus_clip: cur.peph.pianoroll_focus_clip,
        }
    }

    /// 画面がこの状態のままか。
    #[must_use]
    pub fn is_shown(&self, cur: &ProjectState) -> bool {
        self.look == cur.view.look
            && self.shows_selection_of(&cur.selection)
            && self.audio_editor_clip == cur.peph.audio_editor_clip
            && self.automation_editor_clip == cur.peph.automation_editor_clip
            && self.pianoroll_focus_clip == cur.peph.pianoroll_focus_clip
    }

    /// 選択が `now` と同じに見えるか。最後に触った面 (キーの宛先) と、Shift+クリックの起点は、見た目でないので比べない。
    fn shows_selection_of(&self, now: &SelectionState) -> bool {
        let hidden = |s: &SelectionState| (s.last_edit_select, s.range_anchor);
        let (last_edit_select, range_anchor) = hidden(now);
        self.selection == *now
            || (hidden(&self.selection) != hidden(now)
                && SelectionState { last_edit_select, range_anchor, ..self.selection.clone() } == *now)
    }

    /// 画面へ書き戻す。[`Self::capture`] と対 (分解しているので、片方に足し忘れるとコンパイルで分かる)。
    pub fn restore(self, cur: &mut ProjectState) {
        let Self { look, selection, audio_editor_clip, automation_editor_clip, pianoroll_focus_clip } = self;
        cur.view.look = look;
        // 帯で選んだショットは画面の外の状態なので、画面が替わっても Delete の宛先のまま。
        let tag = cur.selection.last_edit_select.filter(|s| *s == EditSurface::Shots);
        cur.selection = selection;
        if tag.is_some() {
            cur.selection.last_edit_select = tag;
        }
        cur.peph.audio_editor_clip = audio_editor_clip;
        cur.peph.automation_editor_clip = automation_editor_clip;
        cur.peph.pianoroll_focus_clip = pianoroll_focus_clip;
    }
}

/// 画面 1 枚分: タブの画面と、全タブ共通のサイドパネル。
#[derive(Debug, Clone)]
pub struct WholeScreen {
    pub screen: ScreenState,
    pub side: SidePanels,
}

impl WholeScreen {
    #[must_use]
    pub fn capture(app: &AppData) -> Self {
        Self { screen: ScreenState::capture(&app.cur), side: app.ui_prefs.side }
    }

    #[must_use]
    pub fn is_shown(&self, app: &AppData) -> bool {
        self.side == app.ui_prefs.side && self.screen.is_shown(&app.cur)
    }
}

/// カメラ (曲のショットに合わせて画面を切り替える機能) の動き。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CameraMode {
    #[default]
    Off,
    /// 再生位置のショットを画面に当てている。
    Following,
    /// 手で画面を動かしたので待っている。次の再生 / シークで [`Self::Following`] に戻る。
    Detached,
}

/// 画面に当てているショット。
#[derive(Debug)]
pub struct AppliedShot {
    pub shot: Shot,
    /// 最後に当てた画面。今の画面がこれと違えば、手で動かされている。
    pub screen: WholeScreen,
    /// 当てたときの画面の大きさとレーン領域の実寸。変われば当て直す。
    pub sizes: ScreenSizes,
    /// 寸法が落ち着くのを待っている間だけ `Some`。
    pub settle: Option<Settle>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScreenSizes {
    pub screen: (f32, f32),
    pub lanes: (f32, f32),
    /// 映しているエディタの絵の大きさ (位置は、画面から絵の大きさを引いた分に対する割合)。
    pub editors: Vec<(u64, (u32, u32))>,
}

impl ScreenSizes {
    /// この寸法で当てた `shot` が、`now` でも合っているか。エディタが閉じただけなら、残りの位置は変わらない。ショットに
    /// 無いエディタは手で開いたもので、絵が届いたからと当て直すと消えてしまう。
    #[must_use]
    pub fn still_fits(&self, now: &Self, shot: &Shot) -> bool {
        let placed = |id: u64| shot.look.device_windows.iter().any(|w| w.device_id == id);
        self.screen == now.screen
            && self.lanes == now.lanes
            && now.editors.iter().all(|e| !placed(e.0) || self.editors.contains(e))
    }
}

#[derive(Debug, Default)]
pub struct Settle {
    pub frames: usize,
    pub before: Option<crate::handler::camera_look::LayoutProbe>,
}

/// カメラの状態 (プロジェクトごと、session-only)。
#[derive(Debug, Default)]
pub struct CameraState {
    pub mode: CameraMode,
    pub applied: Option<AppliedShot>,
    /// 帯で選んでいるショット (`Shot::id`)。画面の選択とは別なので、選んでもカメラは外れない。
    pub selected: Option<u32>,
    /// 帯の右クリックメニュー: 右クリックしたショット (最初のショットより前や、ショットが無ければ `None`) と拍。
    pub menu: Option<(Option<u32>, f64)>,
    pub editors: ShotEditors,
}

/// カメラと書き出しのために開いておくエディタ (`AppData::sync_shot_editors`)。
#[derive(Debug, Default)]
pub struct ShotEditors {
    pub wanted: BTreeSet<u64>,
    /// `wanted` のうち、開くのを試したもの (開けないもの・ユーザーが閉じたものを、繰り返し開かない)。
    pub tried: BTreeSet<u64>,
    /// そのために開いたもの (要らなくなったら閉じる)。
    pub opened: BTreeSet<u64>,
    /// 閉じるように頼んで、まだ閉じていないもの。
    pub closing: BTreeSet<u64>,
}
