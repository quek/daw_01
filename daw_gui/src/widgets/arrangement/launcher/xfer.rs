//! `docs/plan_project_tabs.md` §5.6: **別のタブから運んできている** クリップ / セル /
//! トラックの、**帯 (セッションビュー) の中での**着地プレビュー。
//!
//! アレンジ側 (`widgets::arrangement::xfer_ghost`) は帯に描けない — 帯は `run.rs` で
//! アレンジの heavy 描画の **後** に描かれる (ランチャー主導の行の減光がクリップの上に
//! 乗るため) ので、アレンジのパスで積んだゴーストは帯の背景とセルに上書きされる。
//! だから帯の分はこのモジュールが帯自身の描画パスから描く。
//!
//! 着地先の解き方は落とす側と同じ 1 本 (`view::session_drop`)。

use super::build::arrangement_row_key;
use super::carry::ghost_style;
use super::draw::push_slot_ghosts;
use super::parts::push_rounded;
use super::*;
use crate::app_types::ProjectTransferPayload;
use crate::clipboard::{ClipboardPayload, LauncherCellCopy};
use crate::event_launcher::LauncherRow;
use crate::view::launcher_bridge::row_of;
use crate::view::session_drop;

/// 帯の描画パスから毎フレーム呼ぶ (payload が無ければ何もしない)。
pub(super) fn overlays(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    song: &common::model::Song,
    p: &ProjectTransferPayload,
) {
    let Some(pos) = f.pointer.pos else { return };
    if !f.launcher.pane.contains(pos.0, pos.1) {
        return;
    }
    // トラックは帯の行そのものを増やす (セルのスロットが無い) ので、行の挿入線だけ出す。
    if matches!(p.envelope.payload, ClipboardPayload::Tracks(_)) {
        track_insert_line(hctx, f, pos);
        return;
    }
    let Some(cells) = session_drop::transfer_cells(p) else { return };
    let style = ghost_style(f.style, ClipCopyMode::CloneIndependent);
    // 格子の上なら着地スロット、外なら (停止列 / 見出し / つかみ代) カーソル追従ゴースト。
    let slots = target_slots(f, song, pos, &cells);
    if slots.is_empty() {
        cursor_ghost(hctx, f, pos, style);
    } else {
        push_slot_ghosts(hctx, f, &slots, style);
    }
}

/// ポインタの (行, 列) を原点に、各セルの相対位置を足した着地スロット群。
fn target_slots(
    f: &ArrangementFrame<'_>,
    song: &common::model::Song,
    pos: (f32, f32),
    cells: &[LauncherCellCopy],
) -> Vec<(ArrangementRowKey, u32)> {
    let Some((row, scene)) = super::xfer_slot_at(f, pos) else {
        return Vec::new();
    };
    let rows: Vec<LauncherRow> = f.rows.iter().map(|r| row_of(r.key)).collect();
    let slots = session_drop::transfer_slots(song, &rows, (row_of(row), scene), cells);
    slots.into_iter().map(|(row, scene)| (arrangement_row_key(row), scene)).collect()
}

/// 落ちる先が無い (格子の外) ときにカーソルへ付くゴースト。
fn cursor_ghost(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    pos: (f32, f32),
    (fill, border): (Color, Color),
) {
    let w = (f.launcher.col_w - 2.0).max(8.0);
    let h = f.view.track_row_h.max(8.0) - 4.0;
    let ghost = Rect { x: pos.0 - w * 0.5, y: pos.1 - h * 0.5, w, h };
    let pane = f.launcher.pane;
    hctx.with_clip_rect(pane, |hctx| {
        push_rounded(hctx, ghost, fill, border, CELL_RADIUS);
    });
}

/// トラックを運んでいるときの行の挿入線 (その行の直上に入る)。
fn track_insert_line(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    pos: (f32, f32),
) {
    let Some(row) = layout::row_at_y(f, pos.1) else { return };
    let top = layout::row_screen_top(f, &row);
    let pane = f.launcher.pane;
    let h = f.style.reorder_drop_indicator_h;
    hctx.with_clip_rect(pane, |hctx| {
        push_filled_rect(
            hctx,
            Rect { x: pane.x, y: top - h * 0.5, w: pane.w, h },
            f.style.reorder_drop_indicator,
        );
    });
}
