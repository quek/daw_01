//! 外から持ち込んだものを Mixer へ落とす。置き方はランチャー帯と同じ 1 本 (`view::session_drop`) で、ここは点を
//! 格子の列とシーンへ直し、着地の合図を縦横を入れ替えて描くだけ。
//!
//! - ファイル / Sampler / MIDI Capture / 別のタブのセルとクリップ: 格子の上だけ (フェーダーの上では何も起きない)。
//! - 別のタブのトラック: Mixer のどこでも、指した列の左に入る。

use daw_ui_core::Ui;
use daw_ui_renderer::Rect;

use crate::app::AppData;
use crate::app_types::{PROJECT_XFER_DRAG_KIND, ProjectTransferPayload};
use crate::clipboard::ClipboardPayload;
use crate::event_launcher::LauncherRow;
use crate::view::mixer_columns::{MixerColumns, STRIP_WIDTH};
use crate::view::mixer_launcher::{CELL_H, GridPlace, View};
use crate::view::session_drop::{self, CellPoint, CellSlot};
use crate::view::track_gap;
use crate::widgets::arrangement::ClipCopyMode;
use crate::widgets::arrangement::launcher::carry::{ghost_rect, ghost_style};

/// Mixer の列を全部描いた後に呼ぶ。`place` = 格子 (段から見えている所)、`pane` = Mixer の面。
pub(super) fn run(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, columns: &MixerColumns, place: GridPlace, pane: Rect) {
    let song = app.cur.song_doc.song();
    let target = |pos| point(app, view, columns, place, pos).and_then(|at| at.import_target(song));
    if let Some(drop) = ui.take_file_drop_in_rect(pane)
        && let Some(target) = target(drop.position)
    {
        session_drop::import_files(ui, drop.paths, target, None);
    }
    let pointer = ui.pointer();
    let pos = pointer.pos.filter(|&(x, y)| pane.contains(x, y));
    let capture = pos.filter(|_| session_drop::is_capture_drag(ui));
    if let Some(pos) = capture.filter(|_| pointer.primary_just_released) {
        session_drop::drop_capture(ui, target(pos), None);
        return;
    }
    if let Some((x, y)) = ui.file_hover_pos().or(capture)
        && place.grid.contains(x, y)
        && let Some((_, gap_x)) = track_gap::mixer_gap_at(app, columns, place, x)
    {
        insert_line(app, ui, gap_x, place.grid);
    }
    if let Some(pos) = pos
        && let Some(p) = ui.drag_payload::<ProjectTransferPayload>(PROJECT_XFER_DRAG_KIND)
    {
        transfer(app, ui, view, columns, (place, pane), &p, pos);
    }
}

/// 格子の上の点が指す所 (格子の外なら `None`)。
fn point(app: &AppData, view: &View<'_>, columns: &MixerColumns, place: GridPlace, (x, y): (f32, f32)) -> Option<CellPoint> {
    let (row, gap) = if place.grid.contains(x, y) {
        let row = columns.scrolled_at(x - place.origin_x).map(|c| c.row);
        (row, track_gap::mixer_gap_at(app, columns, place, x).map(|(slot, _)| slot))
    } else if place.master.contains(x, y) {
        (Some(columns.master_at(x - place.master_origin_x)?.row), None)
    } else {
        return None;
    };
    #[allow(clippy::cast_possible_truncation)]
    Some(CellPoint { row, scene_index: place.scene_at(view, y) as u32, gap })
}

/// 別のタブから運んできたものの、着地の合図と確定。
fn transfer(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    columns: &MixerColumns,
    (place, pane): (GridPlace, Rect),
    p: &ProjectTransferPayload,
    (x, y): (f32, f32),
) {
    let released = ui.pointer().primary_just_released;
    if matches!(p.envelope.payload, ClipboardPayload::Tracks(_)) {
        // 指した列 (レーンの列はその持ち主) の左。列の先は末尾。
        let strips = Rect { y: pane.y, h: pane.h, ..place.grid };
        let track = strips.contains(x, y).then(|| columns.scrolled_at(x - place.origin_x)).flatten().map(|c| c.row.track_id());
        let gap = track.and_then(|id| columns.track_ids().position(|t| t == id)).unwrap_or(columns.track_count());
        if released {
            ui.cancel_drag();
            session_drop::drop_tracks(app, ui, p, track);
        } else {
            insert_line(app, ui, place.origin_x + columns.gap_line_x(gap), strips);
        }
        return;
    }
    let Some(cells) = session_drop::transfer_cells(p) else { return };
    let at = point(app, view, columns, place, (x, y));
    let rows: Vec<LauncherRow> = columns.rows().collect();
    if released {
        ui.cancel_drag();
        if let Some(at) = at {
            session_drop::drop_cells(app, ui, p, &rows, at);
        }
        return;
    }
    let (fill, border) = ghost_style(&view.style, ClipCopyMode::CloneIndependent);
    let slots: Vec<(CellSlot, u32)> =
        at.map(|at| session_drop::transfer_slots(app, &rows, at, &cells)).unwrap_or_default().into_iter().flatten().collect();
    for &(slot, scene) in &slots {
        let r = match slot {
            CellSlot::Row(row) => place.rect_of(view, columns, row, scene as usize),
            CellSlot::NewTrack(n) => Some(place.new_track_rect(view, columns, n, scene as usize)),
        };
        if let Some((r, clip)) = r {
            let r = Rect { x: r.x + 1.0, y: r.y + 1.0, w: r.w - 2.0, h: r.h - 2.0 };
            ui.push_rect(ghost_rect(r, fill, border, Some(clip)));
        }
    }
    if slots.is_empty() {
        let r = Rect { x: x - STRIP_WIDTH * 0.5, y: y - CELL_H * 0.5, w: STRIP_WIDTH, h: CELL_H };
        ui.push_rect(ghost_rect(r, fill, border, Some(pane)));
    }
}

/// 入る境目の縦線 (`x` = 中心)。`area` の外なら近い側の端に出す。
fn insert_line(app: &AppData, ui: &mut Ui<'_, AppData>, x: f32, area: Rect) {
    let x = x.clamp(area.x + 1.5, (area.x + area.w - 1.5).max(area.x + 1.5));
    ui.push_rect(super::mixer_strips::insert_line(app, Rect { x: x - 1.5, y: area.y, w: 3.0, h: area.h }, area));
}
