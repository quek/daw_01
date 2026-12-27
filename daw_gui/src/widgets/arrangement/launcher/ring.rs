//! Launchpad の受け持ち範囲 (枠) をランチャー帯に描き、枠が動いたら見える位置までスクロールする
//! (`docs/plan_midi_devices_launchpad.md` Q7「枠で囲み、画面も追う」)。
//!
//! 帯は「トラック = 行 / シーン = 列」なので、Launchpad の 8 列 (トラック) は帯の 8 行、8 行 (シーン) は帯の
//! 8 列に当たる。枠は受け持ちトラックの行の上端から下端まで (間に開いたオートメーションレーンも含めて) を
//! 1 つの矩形で囲む。
//!
//! 追う向きは、枠が動いた回数 (`LauncherView::ring_reveal`) が前に見た値と違うフレームだけ —
//! いつも追わせると、枠の外を見ようとしてスクロールしても戻されてしまう (スクロールは `reveal` の 1 本)。

use super::*;

/// 枠の線の太さ (px)。
const RING_W: f32 = 2.0;

/// 前に見た「枠が動いた回数」。
#[derive(Default)]
struct RingFollow {
    seen_gen: u64,
}

/// 受け持ち範囲 1 つの、画面の矩形 (行が 1 本も見つからなければ `None`)。
fn ring_rect(f: &ArrangementFrame<'_>, ring: &LauncherRingView) -> Option<Rect> {
    let mut top = f32::INFINITY;
    let mut bottom = f32::NEG_INFINITY;
    for row in &f.rows {
        let ArrangementRowKey::Track(id) = row.key else {
            continue;
        };
        if ring.tracks.contains(&id) {
            let t = layout::row_screen_top(f, row);
            top = top.min(t);
            bottom = bottom.max(t + row.height);
        }
    }
    if !top.is_finite() || ring.scenes == 0 {
        return None;
    }
    let l = &f.launcher;
    let x0 = l.col_x(ring.first_scene);
    #[allow(clippy::cast_precision_loss)]
    let w = ring.scenes as f32 * l.col_w;
    Some(Rect { x: x0, y: top, w, h: bottom - top })
}

/// 枠を描く (帯を描いた後)。
pub(crate) fn draw(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    let l = &f.launcher;
    if l.collapsed || l.pane.w <= 0.0 || f.launcher_view.rings.is_empty() {
        return;
    }
    let color = app.theme.core.accent_line_on(app.theme.core.window_bg);
    let rects: Vec<Rect> = f.launcher_view.rings.iter().filter_map(|r| ring_rect(f, r)).collect();
    ui.heavy(("arrangement_launcher_ring", &f.id), |hctx| {
        hctx.with_clip_rect(l.grid, |hctx| {
            for r in &rects {
                hctx.push_rect(RectCommand {
                    rect: *r,
                    fill: Color::TRANSPARENT,
                    border: color,
                    border_width: RING_W,
                    radius: [CELL_RADIUS; 4],
                    clip_rect: None,
                });
            }
        });
    });
}

/// 枠が動いたフレームだけ、動いた枠が帯の中に見えるまで横 (シーン) と縦 (トラックの行) をスクロールする。
pub(crate) fn follow(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    let (generation, ring) = &f.launcher_view.ring_reveal;
    let state = ui.widget_state::<RingFollow>(f.wid.child(b"launchpad_ring_follow"));
    if state.seen_gen == *generation {
        return;
    }
    state.seen_gen = *generation;
    let Some(ring) = ring else {
        return;
    };
    let scenes = (ring.first_scene, ring.first_scene + ring.scenes);
    super::reveal::reveal(ui, app, f, scenes, ring_rect(f, ring));
}
