//! ルーラーの帯がランチャーのセルのループ ([`LoopOwner::Cell`]) のときの見せ方。操作そのものは [`RulerDrag`]。

use super::*;
use crate::app::AppData;
use crate::event_launcher::LauncherCellKey;
use daw_ui_core::widgets::heavy::HeavyCtx;

/// セルの帯の上 / ドラッグ中のカーソル。曲のループの帯は従来どおり (Shift が要るので素の hover では示さない)。
pub(super) fn cursor(
    view: &PianoRollView,
    axis: &RulerAxis,
    drag: RulerDrag,
    pos: Option<(f32, f32)>,
) -> Option<CursorIcon> {
    if view.loop_owner == LoopOwner::Song {
        return None;
    }
    let hovered = || {
        let (x, _) = pos.filter(|&(x, y)| axis.rect.contains(x, y))?;
        axis.band_at(view.loop_range?, x)
    };
    let kind = if drag.is_live() { drag.loop_kind() } else { hovered() }?;
    Some(if kind == LoopDragKind::Middle { CursorIcon::Move } else { CursorIcon::EwResize })
}

/// 引いている途中のセルのホーム。
pub(super) fn mark(view: &PianoRollView, axis: &RulerAxis, drag: RulerDrag) -> Option<f64> {
    drag.mark(axis, view.loop_range?)
}

/// セルのホームを `beat` (この view の拍) に置く。
pub(super) fn place_home(ui: &mut Ui<'_, AppData>, view: &PianoRollView, beat: f64) {
    let (LoopOwner::Cell(cell), Some((head, _))) = (view.loop_owner, view.loop_range) else { return };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.place_cell_home(LauncherCellKey::Track(cell), beat - head)));
}

/// ループの外 (鳴らない区間) を沈める。ノートは見えるが、編集できるのは直接クリックして選んだ 1 つだけ。
pub(super) fn draw_outside_loop(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    view: &PianoRollView,
    preview: Option<(f64, f64)>,
    grid: Rect,
    fill: Color,
) {
    let Some((start, end)) = preview.or(view.loop_range).filter(|_| view.dim_outside_loop) else {
        return;
    };
    #[allow(clippy::cast_possible_truncation)]
    let x_of = |beat: f64| {
        (grid.x + ((beat - view.start_beat) * f64::from(grid.w) / view.len_beats.max(1e-6)) as f32)
            .clamp(grid.x, grid.x + grid.w)
    };
    for (x0, x1) in [(grid.x, x_of(start)), (x_of(end), grid.x + grid.w)] {
        if x1 > x0 {
            hctx.push_rect(draw::note_rect_command(Rect { x: x0, y: grid.y, w: x1 - x0, h: grid.h }, fill, 0.0));
        }
    }
}
