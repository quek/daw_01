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
use crate::view::mixer_launcher::{self as ml, GridPlace, View};
use crate::widgets::arrangement::launcher::build::arrangement_row_key;
use crate::widgets::arrangement::launcher::carry::{self, ghost_style};
use crate::widgets::arrangement::{ArrangementRowKey, LauncherCellKey, LauncherIntent};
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
    if ml::hovered(ui, body, view.handle) {
        ui.set_cursor(CursorIcon::Move);
    }
    let owner = WidgetId::ROOT.child(b"mixer_launcher_cell_drag");
    if !ml::pressed(ui, owner, body, view.handle) {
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
    carry::grab(app.pk(), ui, carry::Grab { owner, pane: LauncherPane::Mixer, primary, cells, size: (body.w, body.h) });
}

/// 格子の上を運んでいる間は着地先にゴーストを出し、離したら確定する。動かさずに離したら選ぶ。列を全部描いた後に呼ぶ
/// (列の画面の位置は横スクロールの外で分かる)。`pane` = Mixer の面。
pub(super) fn land(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, columns: &MixerColumns, place: GridPlace, pane: Rect) {
    let Some(cd) = carry::current(ui) else { return };
    carry::set_over_mixer(ui, pane.contains(cd.last_mouse.0, cd.last_mouse.1));
    let released = ui.pointer().primary_just_released;
    if !cd.moved() {
        if released && cd.pane == LauncherPane::Mixer {
            let m = cd.modifiers();
            let cell = cell_key_in_row(row_of(cd.primary.row), cd.primary.clip_id);
            ml::send(ui, LauncherEvent::SelectCell { cell, modifier: SelectModifier::from_modifiers(m.shift, m.ctrl), pane: LauncherPane::Mixer });
        }
        return;
    }
    let (x, y) = cd.last_mouse;
    let Some(at) = place.slot_at(view, columns, x, y) else { return };
    let rows: Vec<ArrangementRowKey> = columns.rows().map(arrangement_row_key).collect();
    #[allow(clippy::cast_possible_truncation)]
    let moves = carry::plan_moves(app, &cd, &rows, (arrangement_row_key(at.row), at.scene_index as u32));
    if released {
        carry::explain_refusal(app, ui, &cd, arrangement_row_key(at.row));
    }
    if moves.is_empty() {
        return;
    }
    if released {
        if let Some(ev) = convert(&LauncherIntent::MoveCells { moves, mode: cd.mode() }) {
            ml::send(ui, ev);
        }
        return;
    }
    carry::mark_landed(ui);
    let (fill, border) = ghost_style(&view.style, cd.mode());
    for m in moves {
        if let Some((r, clip)) = place.rect_of(view, columns, row_of(m.to_row), m.to_scene_index as usize) {
            let r = Rect { x: r.x + 1.0, y: r.y + 1.0, w: r.w - 2.0, h: r.h - 2.0 };
            ui.push_rect(carry::ghost_rect(r, fill, border, Some(clip)));
        }
    }
}
