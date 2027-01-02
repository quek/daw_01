//! 外から持ち込んだものを Mixer へ落とす。置き方はランチャー帯と同じ 1 本 (`view::session_drop`) で、ここは点を
//! 格子の列とシーンへ直し、着地の合図を縦横を入れ替えて描くだけ。
//!
//! - ファイル / Sampler / MIDI Capture / 別のタブのセルとクリップ: 格子の上だけ (フェーダーの上では何も起きない)。
//! - 別のタブのトラック: Mixer のどこでも、指した列の左に入る。

use daw_ui_core::Ui;
use daw_ui_renderer::Rect;

use crate::app::AppData;
use crate::app_types::{ImportTrackTarget, PROJECT_XFER_DRAG_KIND, ProjectTransferPayload};
use crate::clipboard::ClipboardPayload;
use crate::event_browser::BrowserDest;
use crate::event_launcher::LauncherRow;
use crate::state::browser::BrowserDragPayload;
use crate::view::browser;
use crate::view::mixer_columns::{MixerColumns, STRIP_WIDTH};
use crate::view::mixer_launcher::{CELL_H, GridPlace, View};
use crate::view::session_drop::{self, CellPoint, CellSlot};
use crate::view::track_gap;
use crate::widgets::arrangement::ClipCopyMode;
use crate::widgets::arrangement::launcher::carry::{ghost_rect, ghost_style};

/// Mixer の列を全部描いた後に呼ぶ。`place` = 格子 (段から見えている所)、`pane` = Mixer の面。
pub(super) fn run(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, columns: &MixerColumns, place: GridPlace, pane: Rect) {
    let target = |pos| point(app, view, columns, place, pos).and_then(|at| at.import_target(app));
    if let Some(drop) = ui.take_file_drop_in_rect(pane)
        && let Some(target) = target(drop.position)
    {
        session_drop::import_files(ui, drop.paths, target, None);
    }
    let pointer = ui.pointer();
    let pos = pointer.pos.filter(|&(x, y)| pane.contains(x, y));
    if let Some(pos) = pos
        && let Some(carried) = browser::drag::payload(ui)
    {
        from_browser(app, ui, view, columns, (place, pane), &carried, pos);
        return;
    }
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

/// ブラウザから運んできたもの。素材は格子のセルへ (ファイルの drop と同じ)、デバイスとプリセットは指した列のトラックへ
/// (グループとマスターも)。列の先には新しいトラックを作る。
fn from_browser(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    columns: &MixerColumns,
    (place, pane): (GridPlace, Rect),
    carried: &BrowserDragPayload,
    (x, y): (f32, f32),
) {
    let at = point(app, view, columns, place, (x, y));
    let gap = at.is_some_and(|at| at.gap.is_some());
    let to_cell = at.filter(|_| gap || carried.has_files());
    let strips = Rect { y: pane.y, h: pane.h, ..place.grid };
    let scrolled = strips.contains(x, y).then(|| columns.scrolled_at(x - place.origin_x).map(|c| (c, place.origin_x)));
    let column = match scrolled {
        Some(hit) => hit,
        None => columns.master_at(x - place.master_origin_x).map(|c| (c, place.master_origin_x)),
    };
    let refused = column.is_some_and(|(c, _)| !browser::drag::fits_track(app, carried, c.row.track_id()));
    if ui.pointer().primary_just_released {
        let dest = match (to_cell, column) {
            (Some(at), _) => at.import_target(app).map(|target| BrowserDest::Drop { target, beat: None }),
            (None, Some((c, _))) => (!refused).then(|| BrowserDest::track(c.row.track_id())),
            (None, None) => Some(BrowserDest::Drop { target: ImportTrackTarget::NEW_TRACK_BOTTOM, beat: None }),
        };
        match dest {
            Some(dest) => browser::drag::drop_on(ui, dest),
            None => ui.cancel_drag(),
        }
    } else if let Some((_, gap_x)) = track_gap::mixer_gap_at(app, columns, place, x).filter(|_| gap) {
        insert_line(app, ui, gap_x, place.grid);
    } else if let (None, Some((c, origin)), false) = (to_cell, column, refused) {
        browser::drag::target_frame(app, ui, Rect { x: origin + c.x, y: pane.y, w: c.w, h: pane.h });
    }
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
    let slots: Vec<(CellSlot, u32)> =
        at.map(|at| session_drop::transfer_slots(app, &rows, at, p, &cells)).unwrap_or_default().into_iter().flatten().collect();
    super::mixer_cell_drag::ghosts(ui, view, columns, place, slots.iter().copied(), ClipCopyMode::CloneIndependent);
    if slots.is_empty() {
        let (fill, border) = ghost_style(&view.style, ClipCopyMode::CloneIndependent);
        let r = Rect { x: x - STRIP_WIDTH * 0.5, y: y - CELL_H * 0.5, w: STRIP_WIDTH, h: CELL_H };
        ui.push_rect(ghost_rect(r, fill, border, Some(pane)));
    }
}

/// 入る境目の縦線 (`x` = 中心)。`area` の外なら近い側の端に出す。
fn insert_line(app: &AppData, ui: &mut Ui<'_, AppData>, x: f32, area: Rect) {
    let x = x.clamp(area.x + 1.5, (area.x + area.w - 1.5).max(area.x + 1.5));
    ui.push_rect(super::mixer_strips::insert_line(app, Rect { x: x - 1.5, y: area.y, w: 3.0, h: area.h }, area));
}
