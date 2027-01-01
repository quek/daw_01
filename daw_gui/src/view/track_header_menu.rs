//! トラックヘッダの右クリックメニューと、改名中の text_input overlay。
//! Mixer の strip の名前も同じメニュー ([`menu`]) と入力欄 ([`draw_rename_input`]) を使う。
//!
//! widget (`widgets::arrangement`) は `track_header_rects` の収集までを担い、
//! メニュー項目の発行と改名 overlay は view 側 (ここ) が重ねる。
//! `arrangement_view::draw` から切り出した (r.md #130 / #131 が項目を足すため、
//! ファイル budget 1,000 行に余地を作った。`docs/plan_rmd_130_133_index.md`)。

use crate::widgets::arrangement::ArrangementResponse;
use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use common::model::{AutomationLaneKey, ChordFollow};

use crate::app::{AppData, AppEvent, ColorPickerTarget};
use crate::event_chord::ChordFollowEvent;
use crate::event_track_preset::TrackPresetEvent;
use crate::state::{RenameSurface, RenameTarget};
use crate::view::checked;

/// メニュー項目。**並び順は [`TrackMenuItem::ALL`] が SSoT** (ラベルと発行を index で割らない。
/// 順は `docs/plan_rmd_130_133_index.md` の約束)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackMenuItem {
    Rename,
    DuplicateUnique,
    DuplicateShared,
    Color,
    /// 自分で選んだ色を外す (名前の表か、id のパレットの色に戻る)。
    AutoColor,
    ResetClipColors,
    /// r.md #130: チェック付きの「移調に追従」。
    FollowTranspose,
    /// r.md #157 Q6: 「コードに追従: <モード>」(モードごとに 1 行、今のモードにチェック。メニューは平坦な文字列の
    /// 列なので 2 段にせず並べる)。
    FollowChords(ChordFollow),
    /// r.md #157 Q5: 「鳴る音で確定」(トラックのクリップを今の追従結果で書き換え、追従を Off にする)。
    FreezePitch,
    /// r.md #131: 「無効化」/「有効化」(右クリックしたトラックの状態で文言が変わる)。
    ToggleEnabled,
    /// 選択トラック (グループは子ごと) を名前を付けて保存する。
    SavePreset,
    /// 保存したプリセットの一覧を開き、右クリックしたトラックの上へ足す。
    InsertPreset,
    Delete,
}

impl TrackMenuItem {
    const ALL: [Self; 17] = [
        Self::Rename,
        Self::DuplicateUnique,
        Self::DuplicateShared,
        Self::Color,
        Self::AutoColor,
        Self::ResetClipColors,
        Self::FollowTranspose,
        Self::FollowChords(ChordFollow::Off),
        Self::FollowChords(ChordFollow::Parallel),
        Self::FollowChords(ChordFollow::Narrow),
        Self::FollowChords(ChordFollow::Bass),
        Self::FollowChords(ChordFollow::Scale),
        Self::FreezePitch,
        Self::ToggleEnabled,
        Self::SavePreset,
        Self::InsertPreset,
        Self::Delete,
    ];

    /// 表示ラベル。`state` は右クリックしたトラック自身の状態 (メニューを開いたフレームの値)。
    fn label(self, state: TrackMenuState) -> String {
        match self {
            Self::Rename => "Rename".into(),
            Self::DuplicateUnique => "複製 (独立)".into(),
            Self::DuplicateShared => "複製 (リンク)".into(),
            Self::Color => "色...".into(),
            Self::AutoColor => "色を自動に戻す".into(),
            Self::ResetClipColors => "クリップ色をトラックに揃える".into(),
            Self::FollowTranspose => checked("移調に追従", state.follows),
            Self::FollowChords(mode) => {
                checked(&format!("コードに追従: {}", mode.label()), state.chord_follow == Some(mode))
            }
            Self::FreezePitch => "鳴る音で確定".into(),
            Self::ToggleEnabled => if state.enabled { "無効化" } else { "有効化" }.into(),
            Self::SavePreset => "トラックをプリセットに保存...".into(),
            Self::InsertPreset => "トラックプリセットを追加...".into(),
            Self::Delete => "Delete".into(),
        }
    }
}

/// 右クリックしたトラック**自身**の値 (無効な group / 追従しない group の子でも自分の値で文言と向きを決める)。
/// コードへの追従だけは、グループなら設定が入る子孫の値 (`AppData::track_menu_chord_follow`)。
#[derive(Debug, Clone, Copy)]
struct TrackMenuState {
    /// `Track::follow_transpose`。
    follows: bool,
    /// チェックを付ける追従モード (曲全体のスイッチを切っていても設定の値)。グループの子孫で混ざっていれば `None`。
    chord_follow: Option<ChordFollow>,
    /// `Track::enabled`。
    enabled: bool,
}

/// track header の右クリックメニュー (Rename / 複製 / 色 / 移調に追従 / コードに追従 / 鳴る音で確定 / 無効化 /
/// プリセット / Delete) と改名 overlay。
///
/// rename 対象は安定 ID で直接持つ (index 経由の解決はしない = reorder/delete で
/// 別 track にすり替わらない、 SSoT)。
pub(crate) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, resp: &ArrangementResponse) {
    for &(track_id, rect) in &resp.track_header_rects {
        menu(app, ui, RenameSurface::Header, track_id, rect);
        // Mixer の strip で始めた改名はそちらに入力欄を出す (`mixer_strips::draw`)。
        draw_rename_input(app, ui, RenameSurface::Header, track_id, rect);
    }
}

/// `rect` の右クリックで出すトラックのメニュー。アレンジのヘッダと Mixer の strip の名前で同じ項目を出す。
/// `surface` = メニューを出した面 (「Rename」の入力欄をその面に出す)。
///
/// popup の id は **面とトラックの安定 id** から作る (`context_menu_for` の rect 座標由来の id だと、開いたまま
/// スクロール / 並べ替え / undo で strip が動くと別のトラックのメニューに化ける。`master_panel::MENU_IDS` と同じ理由)。
pub(crate) fn menu(app: &AppData, ui: &mut Ui<'_, AppData>, surface: RenameSurface, track_id: u32, rect: Rect) {
    let id = ("track_menu", surface, track_id);
    let open_at = ui.take_secondary_click_in_rect(rect);
    // 右クリックも開いたメニューも無いフレームは何もしない (見えている行ごとに毎フレーム 17 本のラベルを組まない)。
    if open_at.is_none() && !ui.is_context_menu_open(id) {
        return;
    }
    // master 行は `song.tracks` に居ない = 既定の値 (追従 / 有効) で出し、「無効化」を選ぶと handler が
    // 理由を status に出す (r.md #131)。
    let track = app.cur.song_doc.song().track_by_id(track_id);
    let state = TrackMenuState {
        follows: track.is_none_or(|t| t.follow_transpose),
        chord_follow: if track.is_some() { app.track_menu_chord_follow(track_id) } else { Some(ChordFollow::Off) },
        enabled: track.is_none_or(|t| t.enabled),
    };
    let labels = TrackMenuItem::ALL.map(|item| item.label(state));
    let items = labels.each_ref().map(String::as_str);
    ui.context_menu_at(id, open_at, &items, move |idx, ui| {
        if let Some(&item) = TrackMenuItem::ALL.get(idx) {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| apply(app, item, surface, track_id, rect, state)));
        }
    });
}

/// メニュー項目 1 つを発行する。`state` はメニューを開いたときの右クリックしたトラックの値。
fn apply(
    app: &mut AppData,
    item: TrackMenuItem,
    surface: RenameSurface,
    track_id: u32,
    rect: Rect,
    state: TrackMenuState,
) {
    // 複製 (r.md #30) / 移調に追従 (r.md #130) / 無効化 (r.md #131) / 削除 (r.md #43) の対象: 右クリック track が
    // 選択集合に含まれるなら選択全体、 含まれないなら右クリック track 単独 (REAPER / Ableton 流)。
    // メニュー内で規則を割らない。
    let target_ids = |app: &AppData| {
        if app.cur.selection.selected_track_ids.contains(&track_id) {
            app.cur.selection.selected_track_ids.clone()
        } else {
            vec![track_id]
        }
    };
    match item {
        TrackMenuItem::Rename => app.handle_event(AppEvent::BeginRename { target: RenameTarget::Track(track_id), surface }),
        // 独立複製 (Alt+D 相当): 元と切り離した別コピー。
        TrackMenuItem::DuplicateUnique => app.handle_event(AppEvent::DuplicateTracksUnique(target_ids(app))),
        // リンク複製 (D 相当): クリップ中身を元と content_id 共有。
        TrackMenuItem::DuplicateShared => app.handle_event(AppEvent::DuplicateTracksShared(target_ids(app))),
        // v18 (`docs/plan_track_clip_color.md`): color_picker を開く
        // (anchor = 右クリックした track header rect)。
        TrackMenuItem::Color => app.open_color_picker(ColorPickerTarget::Track(track_id), rect),
        TrackMenuItem::AutoColor => app.handle_event(AppEvent::SetTrackColor { track_ids: target_ids(app), color: None }),
        // Ableton 流: track の全 clip の色上書きを外して track 色継承に戻す。
        TrackMenuItem::ResetClipColors => app.handle_event(AppEvent::ResetTrackClipColors { track: track_id }),
        // 右クリックしたトラックのチェックを反転した値に、対象全部を揃える (混在していても 1 回で揃う)。
        TrackMenuItem::FollowTranspose => {
            app.handle_event(AppEvent::SetTracksFollowTranspose { track_ids: target_ids(app), follow: !state.follows });
        }
        // r.md #157: 対象全部を選んだモードに揃える / 鳴る音で確定して追従を切る。
        TrackMenuItem::FollowChords(mode) => app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::SetTracks {
            track_ids: target_ids(app),
            mode,
        })),
        TrackMenuItem::FreezePitch => {
            app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezeTracks { track_ids: target_ids(app) }));
        }
        // r.md #131: 対象全体を右クリック track の反対へ揃える。
        TrackMenuItem::ToggleEnabled => {
            app.handle_event(AppEvent::SetTracksEnabled { track_ids: target_ids(app), enabled: !state.enabled });
        }
        TrackMenuItem::SavePreset => app.handle_event(AppEvent::TrackPreset(TrackPresetEvent::Save { track_ids: target_ids(app) })),
        TrackMenuItem::InsertPreset => app.handle_event(AppEvent::TrackPreset(TrackPresetEvent::Browse { above: Some(track_id) })),
        TrackMenuItem::Delete => app.handle_event(AppEvent::DeleteTracks(target_ids(app))),
    }
}

/// `track_id` を `surface` の面で改名中なら、track header (Mixer では strip の名前バンド) `rect` の上端に入力欄を
/// 被せる (ヘッダでは M/S トグル等は隠れる)。
pub(crate) fn draw_rename_input(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    surface: RenameSurface,
    track_id: u32,
    rect: Rect,
) {
    let input_rect = Rect { x: rect.x + 2.0, y: rect.y + 2.0, w: rect.w - 4.0, h: 22.0 };
    crate::view::rename_input::draw(app, ui, RenameTarget::Track(track_id), surface, input_rect);
}

/// レーンの名前の右クリックメニュー (アレンジの見出しと Mixer のレーンの列)。`rect` = 名前の見えている所。
/// 開いている間に名前の場所がずれても別のレーンに効かないよう、場所でなく面とレーンで見分ける。
pub(crate) fn lane_menu(ui: &mut Ui<'_, AppData>, surface: RenameSurface, lane: AutomationLaneKey, rect: Rect) {
    let open_at = ui.take_secondary_click_in_rect(rect);
    ui.context_menu_at(("lane_menu", surface, lane), open_at, &["色...", "クリップ色をレーンに揃える"], move |idx, ui| {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| match idx {
            0 => app.open_color_picker(ColorPickerTarget::AutomationLane(lane), rect),
            1 => app.handle_event(AppEvent::ResetAutomationLaneClipColors { lane }),
            _ => {}
        }));
    });
}
