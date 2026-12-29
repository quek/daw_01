//! `docs/plan_project_tabs.md` §5.6: **別のタブから運んできている** クリップ / セル /
//! トラックの着地プレビュー (落とし先タブのアレンジに描く)。
//!
//! 昇格 (`xfer.rs`) した payload は daw-ui の drag payload に居て、元タブの session は
//! もう無いので、内部ドラッグのゴースト (`draw::draw_drag_preview`) では描けない。
//! ここは payload の写し (`ClipCopy` / `LauncherCellCopy` / `TracksCopy`) から、落とす側
//! (`view::capture_drop`) と同じ規則で着地位置を求めて描く: レーンならクリップの矩形
//! (独立コピーの枠色)、帯ならセルのスロット、トラックなら挿入線。

use std::sync::Arc;

use super::*;
use crate::app_types::ProjectTransferPayload;
use crate::clipboard::{ClipCopy, ClipboardPayload};
use crate::view::launcher_bridge::row_of;
use crate::view::session_drop::{CellSlot, transfer_clips};

/// heavy 描画の中 (内部ドラッグのゴーストの直後) から呼ぶ。
pub(super) fn draw(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    app: &AppData,
    f: &ArrangementFrame<'_>,
    p: &ProjectTransferPayload,
) {
    let Some(pos) = f.pointer.pos else { return };
    // **帯 (セッション) の上は描かない。** ランチャー帯は `run.rs` でアレンジの heavy 描画の
    // **後** に描かれる (行の減光がクリップの上に乗るため) ので、ここで積んだゴーストは
    // 帯の背景とセルに上書きされて見えない。帯側の着地プレビューは
    // `launcher::draw::xfer_overlays` が帯自身の描画パスで描く。
    if f.launcher.pane.w > 0.0 && f.launcher.pane.contains(pos.0, pos.1) {
        return;
    }
    // ---- レーン / ヘッダ列の上 ----
    if !f.content_below_ruler.contains(pos.0, pos.1) {
        return;
    }
    match &p.envelope.payload {
        ClipboardPayload::Clips(_) | ClipboardPayload::LauncherCells(_) => draw_clip_ghosts(hctx, app, f, pos, p),
        ClipboardPayload::Tracks(_) => {
            // 落とした行の直上に入る (マスターの行と余白なら末尾) — その位置に挿入線。
            let y = track_index_from_y(pos.1, f.lanes.y, &f.tops)
                .filter(|&i| f.visible_tracks.get(i).is_some_and(|t| t.id != MASTER_TRACK_ID))
                .and_then(|i| f.tops.get(i).copied())
                .or_else(|| f.tops.last().copied())
                .unwrap_or(f.lanes.y);
            let area = f.content_below_ruler;
            hctx.with_clip_rect(area, |hctx| {
                push_filled_rect(
                    hctx,
                    Rect {
                        x: area.x,
                        y: y - f.style.reorder_drop_indicator_h * 0.5,
                        w: area.w,
                        h: f.style.reorder_drop_indicator_h,
                    },
                    f.style.reorder_drop_indicator,
                );
            });
        }
        _ => {}
    }
}

/// 運んできた写し 1 個の描画用ビュー (レーンでも新トラックでも同じ見た目)。
fn ghost_clip_view(cc: &ClipCopy, fill: Color) -> ClipView {
    ClipView {
        id: 0,
        start_beat: cc.start_beat,
        len_beats: cc.length_beats,
        content_offset_beats: cc.content_offset_beats,
        name: Arc::from(cc.name.as_deref().unwrap_or("")),
        color: Some(cc.color.map_or(fill, |c| {
            crate::view::track_color::to_renderer(c).with_alpha(DRAG_PREVIEW_FILL_ALPHA)
        })),
        share_group_color: None,
        fades: Vec::new(),
        thumbnail: None,
        in_active_group: false,
        muted: false,
    }
}

/// クリップ / セルのゴースト。行き先は落とす側と同じ [`transfer_clips`]、拍 = snap(ポインタの拍 − 掴んだ拍差) + 相対拍。最後の
/// 行の先に作るトラックの分は、その行の下敷きも描く (落とすと行が増えることが分かる)。
fn draw_clip_ghosts(hctx: &mut HeavyCtx<'_, '_, AppData>, app: &AppData, f: &ArrangementFrame<'_>, pos: (f32, f32), p: &ProjectTransferPayload) {
    let (lanes, style) = (f.lanes, f.style);
    let y = pos.1 - lanes.y + f.view.track_top;
    let row = f.rows.iter().find(|r| y >= r.content_top && y < r.content_top + r.height);
    // 一番下の行の下端 (= `tops` の末尾) から下は、行の無い余白。
    let bottom = f.tops.last().copied().unwrap_or(lanes.y);
    if row.is_none() && pos.1 < bottom {
        return;
    }
    let raw = px_to_beat(pos.0, lanes.x, lanes.w, f.view) - p.grab_beat_offset;
    let at = f.view.snap.snap_beat(raw.max(0.0), false, f.zoom_x_px_per_beat);
    let fill = style.clip_clone_indep_fill.with_alpha(DRAG_PREVIEW_FILL_ALPHA);
    hctx.with_clip_rect(lanes, |hctx| {
        for (slot, cc) in transfer_clips(app, row.map(|r| row_of(r.key)), p) {
            #[allow(clippy::cast_precision_loss)]
            let (row_top, row_h, kind) = match slot {
                CellSlot::Row(row) => {
                    let Some(i) = f.visible_tracks.iter().position(|t| t.id == row.track_id()) else { continue };
                    let track = &f.visible_tracks[i];
                    (f.tops[i], effective_track_row_h(track, f.view.track_row_h), track.kind)
                }
                CellSlot::NewTrack(n) => (bottom + n as f32 * f.view.track_row_h, f.view.track_row_h, TrackKind::default()),
            };
            let mut preview = ghost_clip_view(&cc, fill);
            preview.start_beat = at + cc.start_beat;
            let r = clip_to_rect(row_top, row_h, &preview, f.view, lanes);
            if row_top > lanes.y + lanes.h || r.x + r.w < lanes.x || r.x > lanes.x + lanes.w {
                continue;
            }
            if matches!(slot, CellSlot::NewTrack(_)) {
                push_filled_rect(
                    hctx,
                    Rect { x: lanes.x, y: row_top, w: lanes.w, h: row_h - 1.0 },
                    style.clip_clone_indep_fill.with_alpha(draw::NEW_TRACK_ROW_ALPHA),
                );
            }
            draw_clip(hctx, r, &preview, style, lanes, kind, f.view);
            // 独立コピーの枠 (内部ドラッグの Ctrl+Shift と同じ色)。
            hctx.push_rect(RectCommand {
                rect: r,
                fill: Color::TRANSPARENT,
                border: style.clip_clone_indep_border,
                border_width: style.clip_selected_border_w,
                radius: [style.clip_radius; 4],
                clip_rect: Some(lanes),
            });
        }
    });
}
