//! Mixer の格子のセルを掴む・落とす。掴み (session) と着地の規則はランチャー帯と同じ 1 本 (`launcher::carry`) で、ここは
//! 押した場所と離した場所を、格子の列 (= ランチャーの行) とシーンへ直すだけ。

use daw_ui_core::{Ui, WidgetId};
use daw_ui_platform::CursorIcon;
use daw_ui_renderer::Rect;

use crate::app::AppData;
use crate::event_launcher::{LauncherEvent, LauncherPane, LauncherRow};
use crate::handler::launcher_cells::cell_key_in_row;
use crate::view::launcher_bridge::{convert, row_of};
use crate::view::mixer_columns::MixerColumns;
use crate::view::session_drop::CellSlot;
use crate::view::mixer_launcher::{self as ml, GridPlace, View};
use crate::widgets::arrangement::launcher::build::arrangement_row_key;
use crate::widgets::arrangement::launcher::carry::{self, ghost_style};
use crate::widgets::arrangement::{ArrangementRowKey, ClipCopyMode, LauncherCellKey, LauncherIntent};
use crate::widgets::select_modifier::SelectModifier;

/// セルの本体 `body` の press = 掴む。境目のつかみ代の上では掴まない。`(row, scene_index, clip_id)` = そのセル。
pub(super) fn press(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    columns: &MixerColumns,
    (row, scene_index, clip_id): (LauncherRow, usize, u32),
    body: Rect,
) {
    if !pressed(ui, view, body) {
        return;
    }
    let Some(scene) = view.scenes.get(scene_index) else { return };
    #[allow(clippy::cast_possible_truncation)]
    let primary = LauncherCellKey { row: arrangement_row_key(row), scene_index: scene_index as u32, scene_id: scene.id, clip_id };
    // 運ぶのは見えている行のセルだけではない (選択はスクロールで隠れた行にも及ぶ) ので、曲から引く。
    let song = app.cur.song_doc.song();
    let clip_at = |row: ArrangementRowKey, scene_id: u32| match row {
        ArrangementRowKey::Track(id) => song.track_by_id(id)?.session_clip(scene_id).map(|c| c.clip.id),
        ArrangementRowKey::Lane(k) => song.automation_lane_by_key(k.track, k.lane)?.session_clip(scene_id).map(|c| c.clip.id),
    };
    let selected = &app.cur.selection.selected_launcher_cells;
    let cells = carry::grab_set(primary, columns.rows().map(arrangement_row_key), &view.scenes, clip_at, |k| selected.contains(&k));
    carry::grab(app, ui, carry::Grab { owner: owner(), pane: LauncherPane::Mixer, primary, cells, size: (body.w, body.h) });
}

/// 列 `scene` (`scene_index` 行目) のまとめセルの本体の press = 受け持つセルを掴む。
pub(super) fn press_group(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    (row, scene_index, scene_id): (LauncherRow, usize, u32),
    body: Rect,
) {
    if !pressed(ui, view, body) {
        return;
    }
    #[allow(clippy::cast_possible_truncation)]
    let primary = LauncherCellKey { row: arrangement_row_key(row), scene_index: scene_index as u32, scene_id, clip_id: 0 };
    let cells = carry::group_set(app.cur.song_doc.song(), primary);
    carry::grab(app, ui, carry::Grab { owner: owner(), pane: LauncherPane::Mixer, primary, cells, size: (body.w, body.h) });
}

fn owner() -> WidgetId {
    WidgetId::ROOT.child(b"mixer_launcher_cell_drag")
}

/// 掴める本体 `body` を押したか。乗っていれば、掴める形のカーソルにする。
fn pressed(ui: &mut Ui<'_, AppData>, view: &View<'_>, body: Rect) -> bool {
    if ml::hovered(ui, body, view.handle) {
        ui.set_cursor(CursorIcon::Move);
    }
    ml::pressed(ui, owner(), body, view.handle)
}

/// 格子の上を運んでいる間は着地先にゴーストを出し、離したら確定する。動かさずに離したら選ぶ。列を全部描いた後に呼ぶ
/// (列の画面の位置は横スクロールの外で分かる)。
pub(super) fn land(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, columns: &MixerColumns, place: GridPlace) {
    let released = ui.pointer().primary_just_released;
    let rows = || columns.rows().map(arrangement_row_key).collect::<Vec<_>>();
    #[allow(clippy::cast_possible_truncation)]
    let target = |(x, y)| place.slot_at(view, columns, x, y).map(|at| (arrangement_row_key(at.row), at.scene_index as u32));
    // アレンジのクリップ。格子の外 (フェーダーなど) では何も起きない。
    if let Some(clips) = carry::take_clips(ui) {
        let Some(target) = target(clips.at) else { return };
        let landing = clips.plan(app, &rows(), target);
        if released {
            landing.explain(ui);
            let group = clips.group_lands_at(&landing.items);
            send(ui, &LauncherIntent::DropClipsToCells { drops: landing.items, mode: clips.mode });
            select_group(ui, group);
        } else {
            let slots = clips.ghost_slots(&landing.items).into_iter().map(|(row, scene)| (CellSlot::Row(row_of(row)), scene));
            ghosts(ui, view, columns, place, slots, clips.mode);
        }
        return;
    }
    let Some(cd) = carry::current(ui) else { return };
    if !cd.moved() {
        if released && cd.grip.pane == LauncherPane::Mixer {
            let m = cd.grip.modifiers();
            let (row, modifier, pane) = (row_of(cd.primary.row), SelectModifier::from_modifiers(m.shift, m.ctrl), LauncherPane::Mixer);
            ml::send(ui, match cd.group() {
                Some(_) => LauncherEvent::SelectSlot { row, scene_index: cd.primary.scene_index as usize, modifier, pane },
                None => LauncherEvent::SelectCell { cell: cell_key_in_row(row, cd.primary.clip_id), modifier, pane },
            });
        }
        return;
    }
    let Some(target) = cd.grip.at().and_then(target) else { return };
    let landing = carry::plan_moves(app, &cd, &rows(), target);
    if released {
        landing.explain(ui);
        let group = cd.group_lands_at(&landing.items);
        send(ui, &LauncherIntent::MoveCells { moves: landing.items, mode: cd.grip.mode() });
        select_group(ui, group.map(|at| (at.row, at.scene_index)));
    } else if !landing.items.is_empty() {
        carry::mark_landed(ui);
        let slots = cd.ghost_slots(&landing.items).into_iter().map(|(row, scene)| (CellSlot::Row(row_of(row)), scene));
        ghosts(ui, view, columns, place, slots, cd.grip.mode());
    }
}

/// 子をまとめて運んだ後は、その先のまとめセルを選ぶ。
fn select_group(ui: &mut Ui<'_, AppData>, at: Option<(ArrangementRowKey, u32)>) {
    if let Some((row, scene_index)) = at {
        let (row, scene_index) = (row_of(row), scene_index as usize);
        ml::send(ui, LauncherEvent::SelectSlot { row, scene_index, modifier: SelectModifier::Single, pane: LauncherPane::Mixer });
    }
}

/// 帯と同じ意図を送る (運ぶものが無ければ何も起きない)。
fn send(ui: &mut Ui<'_, AppData>, intent: &LauncherIntent) {
    if let Some(ev) = convert(intent) {
        ml::send(ui, ev);
    }
}

/// 着地先のセルにゴーストを敷く。
pub(super) fn ghosts(
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    columns: &MixerColumns,
    place: GridPlace,
    slots: impl Iterator<Item = (CellSlot, u32)>,
    mode: ClipCopyMode,
) {
    let (fill, border) = ghost_style(&view.style, mode);
    for (slot, scene) in slots {
        let at = match slot {
            CellSlot::Row(row) => place.rect_of(view, columns, row, scene as usize),
            CellSlot::NewTrack(n) => Some(place.new_track_rect(view, columns, n, scene as usize)),
        };
        if let Some((r, clip)) = at {
            let r = Rect { x: r.x + 1.0, y: r.y + 1.0, w: r.w - 2.0, h: r.h - 2.0 };
            ui.push_rect(carry::ghost_rect(r, fill, border, Some(clip)));
        }
    }
}
