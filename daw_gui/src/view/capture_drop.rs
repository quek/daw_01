//! Global Sampler / MIDI Capture の範囲をアレンジ / ランチャーのセルへ落とす受け口
//! (`docs/plan_global_sampler.md` Q4)。
//!
//! 下部タブが `Ui::begin_drag` で持ち出した payload を、**ファイル drop と同じ着地解決**
//! ([`arrangement_view::file_drop_target`] + 同じ pixel→beat + snap) で受ける。
//! レーン / ランチャー帯の上で離したときだけ消費し、それ以外は host が frame 末に
//! 捨てる (= キャンセル)。`arrangement_view.rs` の外に置くのはファイル budget
//! (不変条件 9) のため。

use daw_ui_core::Ui;
use daw_ui_renderer::Rect;

use crate::app::AppData;
use crate::app_types::{PROJECT_XFER_DRAG_KIND, ProjectTransferPayload};
use crate::clipboard::ClipboardPayload;
use crate::event_launcher::{LauncherPane, LauncherRow};
use crate::view::arrangement_view::file_drop_target;
use crate::view::launcher_bridge::row_of;
use crate::view::session_drop;
use crate::widgets::arrangement::ArrangementResponse;

pub(crate) fn take_capture_drops(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    resp: &ArrangementResponse,
    canvas_area: Rect,
    scroll_beat: f64,
    zoom: f32,
    arr_snap: &common::snap::SnapConfig,
) {
    let pointer = ui.pointer();
    if !pointer.primary_just_released {
        return;
    }
    let Some(pos) = pointer.pos else { return };
    let in_launcher = resp.launcher.pane_rect.w > 0.0 && resp.launcher.pane_rect.contains(pos.0, pos.1);
    let kind = ui.dragging_kind();
    if kind == Some(PROJECT_XFER_DRAG_KIND) {
        // §5.6: トラックは **ヘッダ列** に落とすのが自然 (アレンジ内の並べ替えと同じ) なので、
        // レーンだけでなくヘッダ列 (行の無い下の余白も含む) でも受ける。
        let header_col = resp
            .track_header_rects
            .first()
            .map(|(_, r)| Rect { x: r.x, y: canvas_area.y, w: r.w, h: canvas_area.h });
        let in_headers = header_col.is_some_and(|r| r.contains(pos.0, pos.1));
        if !in_launcher && !in_headers && !canvas_area.contains(pos.0, pos.1) {
            tracing::info!(?pos, "project transfer released outside the arrangement; dropped");
            return;
        }
        take_project_transfer_drop(app, ui, resp, canvas_area, scroll_beat, zoom, arr_snap, pos, in_launcher);
        return;
    }
    if !in_launcher && !canvas_area.contains(pos.0, pos.1) {
        return;
    }
    if !session_drop::is_capture_drag(ui) {
        return;
    }
    let Some(target) = file_drop_target(app, resp, pos) else {
        // 帯の停止列 / 見出しなど、置けない場所: 消費して何もしない (ファイルと同じ契約)。
        ui.cancel_drag();
        return;
    };
    let raw = scroll_beat + ((pos.0 - canvas_area.x) as f64 / zoom as f64);
    let target_beat = Some(arr_snap.snap_beat(raw.max(0.0), /* alt: */ false, zoom));
    session_drop::drop_capture(ui, Some(target), target_beat);
}

/// `docs/plan_project_tabs.md` §5.6: 別のタブから運んできたクリップ / トラックを落とす。
/// 着地は **既存の cross-project paste** (`paste_clips_at` / `paste_tracks_at`、
/// `source_project_id` 不一致 → 独立コピー) そのもの。どの行へ入るかは [`session_drop`]。
#[allow(clippy::too_many_arguments)]
fn take_project_transfer_drop(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    resp: &ArrangementResponse,
    canvas_area: Rect,
    scroll_beat: f64,
    zoom: f32,
    arr_snap: &common::snap::SnapConfig,
    pos: (f32, f32),
    in_launcher: bool,
) {
    if in_launcher {
        take_project_transfer_drop_on_launcher(app, ui, resp, pos);
        return;
    }
    let Some(p) = ui.take_drag_payload::<ProjectTransferPayload>(PROJECT_XFER_DRAG_KIND) else {
        return;
    };
    let Some(pointed) = arrangement_row_at(app, resp, pos.1) else { return };
    tracing::info!(?pos, ?pointed, project = app.pk().0, "project transfer dropped");
    if matches!(p.envelope.payload, ClipboardPayload::Tracks(_)) {
        // 落とした行のトラックの直上へ。余白なら末尾。
        session_drop::drop_tracks(app, ui, &p, pointed.map(LauncherRow::track_id));
        return;
    }
    let raw = scroll_beat + ((pos.0 - canvas_area.x) as f64 / zoom as f64) - p.grab_beat_offset;
    let at = arr_snap.snap_beat(raw.max(0.0), /* alt: */ false, zoom);
    session_drop::drop_clips(app, ui, &p, pointed, at);
}

/// アレンジの高さ `y` にある行 (`Some(None)` = 一番下の行より下の余白)。画面の外の行も数える並びで見る — ゴースト
/// (`widgets::arrangement::xfer_ghost`) と同じ。
#[allow(clippy::option_option)]
fn arrangement_row_at(app: &AppData, resp: &ArrangementResponse, y: f32) -> Option<Option<LauncherRow>> {
    let y = y - resp.lanes_rect.y + app.cur.view.look.arrange_track_top;
    let hit = resp.rows.iter().find(|r| y >= r.content_top && y < r.content_top + r.height);
    let below = resp.rows.last().is_none_or(|r| y >= r.content_top + r.height);
    match hit {
        Some(r) => Some(Some(row_of(r.key))),
        None => below.then_some(None),
    }
}

/// §5.6: ランチャー帯 (セッション) へ落とす。クリップとセルは指した行 × 列のセルに、トラックはその行の直上に貼る
/// (規則は [`session_drop`])。格子の外 (停止列 / 見出し / つかみ代) はファイル drop と同じく何も置かない。
fn take_project_transfer_drop_on_launcher(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    resp: &ArrangementResponse,
    pos: (f32, f32),
) {
    let Some(at) = crate::view::launcher_bridge::cell_point(app, resp, pos) else {
        tracing::info!(?pos, "project transfer released on the launcher band outside the grid; dropped");
        ui.cancel_drag();
        return;
    };
    let Some(p) = ui.take_drag_payload::<ProjectTransferPayload>(PROJECT_XFER_DRAG_KIND) else {
        return;
    };
    tracing::info!(?pos, ?at, project = app.pk().0, "project transfer dropped on launcher");
    // レーン行はその親トラックの上。
    session_drop::drop_tracks(app, ui, &p, at.row.map(|r| r.track_id()));
    let rows = app.launcher_rows_in(LauncherPane::Band);
    session_drop::drop_cells(app, ui, &p, &rows, at);
}
