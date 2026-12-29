//! S3b-1: AppData state group (SelectionState)。 docs/plan_arch_refactor.md §7.5
//! の分割表に従って app.rs の AppData から機械移送したフィールド群。

use crate::app::EditSurface;

/// ピアノロールに開いているクリップ。空なら、選択から求める (`handler::pianoroll_open`)。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PianorollOpened {
    /// 開いた順。消えたクリップも残る (読むときに除く) ので、取り消しで戻る。
    pub clips: Vec<common::model::ClipKey>,
    /// いまの位置と倍率が、どのクリップを出しているときのものか。
    pub viewed: Vec<common::model::ClipKey>,
}

/// 範囲で選ぶ面でクリックできる物 (Shift+クリックの両端)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeEnd {
    /// アレンジのクリップ。
    Clip(common::model::ClipKey),
    Note(crate::note_ops::NoteKey),
    /// オーディオエディタのイベント (`AudioEvent::id`)。
    AudioEvent { clip: common::model::ClipKey, event: u32 },
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct SelectionState {
    /// **選択の SSoT** — 「時間区間 × レーン集合」1 本
    /// (`docs/plan_range_selection.md`)。 クリップ / ノート / automation 点 /
    /// automation クリップ / audio event の選択はすべてここからの**導出**で、
    /// 面ごとの選択集合とアンカーは持たない。 session-only (保存しない)。
    ///
    /// 「レーン」 は面ごとに読み替える — アレンジャーはトラック行 /
    /// オートメーションレーン行、 ピアノロールは鍵盤行、 オーディオエディタは波形行。
    pub time: Option<common::model::TimeSelection>,
    /// Shift+クリックで [`Self::time`] を伸縮する起点。最後にクリックした (素か Ctrl)・動かした・描いた物。範囲から外れたら無いのと同じ
    /// (`AppData::live_range_anchor`)。
    pub range_anchor: Option<RangeEnd>,
    /// 直接クリックして選んだ、クリップの窓の外に隠れたノート。隠れたノートは範囲に入っていても選ばれず
    /// (`AppData::selected_notes`)、これだけが例外。範囲を選び直すと外れる。
    pub hidden_note: Option<crate::note_ops::NoteKey>,
    /// ピアノロールに開いているクリップ。session-only (保存しない・カメラのショットにも入れない)。
    pub opened: PianorollOpened,
    /// ランチャー (セッション) のセル選択。 **グリッドに時間軸が無いので範囲では
    /// 表せない**唯一の「オブジェクト選択」。 session-only。
    ///
    /// **行の種類でここを割らない。** トラック行のセルもオートメーションレーン行の
    /// セルも [`LauncherCellKey`](crate::event_launcher::LauncherCellKey) 1 本で入る。
    /// 以前はレーン行のセルだけ [`Self::selected_automation_clips`]
    /// (= アレンジの automation クリップの集合) に相乗りしていたため、
    /// 1 つの集合が 2 つの意味を持ち、
    /// **両方の行のセルを選ぶと Delete / Copy が片方にしか効かない**、
    /// アレンジで範囲を引き直すだけで (`prune_automation_selection` が)
    /// レーン行のセル選択が消える、という形で出ていた。
    pub selected_launcher_cells: Vec<crate::event_launcher::LauncherCellKey>,
    /// ランチャーセル選択のアンカー (Shift+click / Shift+矢印の基点)。**位置**で持つ — 空セルを選んで (クリック /
    /// 矢印) から Shift+矢印で広げると、基点は空セルになる。基点の行が並びから消えたら (畳んだレーン / 消したトラック)、
    /// 次の Shift が焦点 (無ければ押した所) から起こし直す (`AppData::select_launcher_slot`)。
    pub launcher_cell_anchor: Option<crate::state::LauncherFocus>,

    // -------- Selection --------
    /// Track multi-selection (Ableton Live / Reaper 互換)。 末尾要素 =
    /// 「最後にクリックした anchor」 = カーソル相当。 widget 側 (gui_01
    /// arrangement) からは `selected_tracks: &[u32]` として渡す。 id
    /// ベース (Track::id) で持ち、 track 並び替えでも安定。
    pub selected_track_ids: Vec<u32>,
    /// クリップ / セルを選んだ**後で**、トラックを押したか (ヘッダ / ストリップの click、トラックの追加・複製など)。
    /// クリップの選択は残るので、インスペクタがどちらを見せるかをこれで決める (`AppData::inspector_selection`)。
    /// クリップ / 範囲 / セルを選び直すと降りる。
    pub track_pressed: bool,
    /// 選択中の Arranger セクション id 集合 (`selected_track_ids` と同 idiom、
    /// 末尾 = anchor)。 gui_01 の `SelectSection` で更新、 帯のハイライト + キーボード Delete
    /// の対象。 section を選ぶと他面 (clip/note/track) の選択はクリアして Delete の曖昧さを避ける。
    pub selected_section_ids: Vec<u32>,
    /// r.md #87: 選択中の列 (シーン) id 集合。末尾 = anchor。
    ///
    /// **セル選択とは排他**にする — 列とセルはインスペクタの同じ面 (ローンチ) を
    /// 使うので、両方を非空にすると「セルの設定」と「列の設定」が同時に出て
    /// どちらを触っているのか分からなくなる。列を選べばセルの選択は落ち、
    /// セルを選べば列の選択は落ちる (`select_scene` / `select_launcher_cell`)。
    /// session-only (保存しない)。
    pub selected_scene_ids: Vec<u32>,
    /// gui_01 #028 (M14 Phase 63n-3): 選択中の automation clip。 MIDI
    /// clip 用 `selected_clips` と直交 (= 同時に両方を持てる、 他 DAW
    /// 互換)。 widget の `SelectAutomationClips` で上書き、 widget へは
    /// 毎フレーム `&[AutomationClipKey]` で渡して selected highlight を
    /// 描画させる。 session-only。
    ///
    /// **アレンジの `lane.clips` だけ**が入る。ランチャーのセル
    /// (`lane.session_clips`) は [`Self::selected_launcher_cells`] が持つ。
    pub selected_automation_clips: Vec<common::model::AutomationClipKey>,
    /// 直近に確定した編集面 (clip / automation 点 / automation クリップ / note /
    /// audio event)。 これらは共存選択できる (lasso は点とクリップを両方拾う、
    /// clip 選択は automation 選択を消さない) ため、 copy / cut / delete の対象面が
    /// 曖昧になる。 「最後に選んだ面を対象にする」 (last-wins、 #071) ための
    /// タイブレーカ。 `None` は初期状態。 session-only。 edit_surface (view) が
    /// この値で対象面を解決する。
    pub last_edit_select: Option<EditSurface>,
    /// 選択中のオートメーションの点。見えなくなった点が残っていることがあるので、編集の対象にする側は
    /// [`AppData::live_automation_points`](crate::app::AppData::live_automation_points) から読む。session-only。
    pub selected_automation_points: Vec<common::model::AutomationPointKey>,
    /// r.md #71 (プラグインのコピー / 移動): インスペクタのチェーンで選択中の
    /// device (安定 `PluginInstance::id`)。 末尾 = 「最後にクリックした anchor」。
    /// session-only (保存しない)。
    ///
    /// **読む側は必ず `live_device_ids()` で正規化する** — この集合は
    /// 「カーソルトラックのチェーン」 という面の上にあるので、 cursor track が
    /// 動いた瞬間に元トラックの id が stale になる。
    pub selected_device_ids: Vec<u64>,

    // -------- Shift+click 範囲選択のアンカー (r.md #35) --------
    // `docs/plan_selection_modifiers.md` §4.3。 無修飾 click / Ctrl+click で更新し、
    // Shift+click では更新しない (= 同じ基点から繰り返し Shift+click して範囲を伸縮できる。
    // ファイルマネージャ / REAPER と同じ)。 「選択集合の末尾 = アンカー」 という旧 idiom は
    // RangeFromAnchor が集合ごと書き換えるので基点に使えず、 面ごとの明示フィールドが所有する。
    // すべて session-only (保存しない)。 対象が消えたら range 解決が None に倒れて Single 相当。
    /// トラック選択のアンカー (`Track::id`)。 旧 `ArrangementState.selection_anchor` から移設。
    pub track_anchor: Option<u32>,
    /// Arranger セクション選択のアンカー (`Section::id`)。
    pub section_anchor: Option<u32>,
    /// automation point 選択のアンカー。
    pub automation_point_anchor: Option<common::model::AutomationPointKey>,
    /// automation clip 選択のアンカー。
    pub automation_clip_anchor: Option<common::model::AutomationClipKey>,
    /// r.md #71 (プラグインのコピー / 移動): device 選択のアンカー
    /// (Shift+click 範囲選択の基点)。
    pub device_anchor: Option<u64>,
    /// r.md #87: 選択中の列 (シーン) 選択のアンカー。
    pub scene_anchor: Option<u32>,
    /// r.md #157: 選択中のコードトラックの箱 (`ChordEvent::id`)。帯のハイライト + Delete / Cut / Copy /
    /// 移調の対象。session-only。
    pub selected_chord_ids: Vec<u32>,
    /// 上の選択のアンカー (Shift+click 範囲選択の基点)。
    pub chord_anchor: Option<u32>,
}
