//! ruler 上の press — loop range の編集と、素の click / drag の playhead seek。
//!
//! 帯が曲のループなら Shift + drag で編集。ランチャーのセルのループ ([`LoopOwner::Cell`]) なら帯の端 / 中央を
//! そのまま掴める (Shift + drag は範囲の引き直しにも使える)。セルの拍は曲の拍ではないので seek はしない。
//!
//! `run.rs::piano_roll` から切り出した単位 (arrangement の `press.rs` の ruler 分岐と同 idiom)。
//! grid / vel_area とは y 軸で完全分離されているので note_drag / lane_drag と競合しない。

use super::*;
use crate::app::{AppData, AppEvent};
use daw_ui_core::widgets::heavy::HeavyCtx;

/// ruler 内で primary press が起きたフレームに呼ぶ。 戻り値は **press 即発行する seek 拍**
/// (playhead seek session を開いたときだけ `Some`)。
#[allow(clippy::too_many_arguments)]
pub(super) fn press(
    ui: &mut Ui<'_, AppData>,
    wid: WidgetId,
    app: &AppData,
    view: &PianoRollView,
    ruler: Rect,
    beat_per_px: f64,
    zoom_x_px_per_beat: f32,
    px: f32,
    alt: bool,
    shift: bool,
) -> Option<f64> {
    let press_beat = view.start_beat + f64::from(px - ruler.x) * beat_per_px;
    let kind = match (shift, view.loop_owner) {
        (false, LoopOwner::Song) => None,
        (true, LoopOwner::Song) => Some(band_kind(view, ruler, px).unwrap_or(LoopDragKind::NewRange)),
        (true, LoopOwner::Cell(_)) => Some(LoopDragKind::NewRange),
        (false, LoopOwner::Cell(_)) => Some(band_kind(view, ruler, px)?),
    };
    if let Some(kind) = kind {
        // NewRange の anchor 端点は press 時 snap で grid に着地 (release 端点も
        // `compute_loop_drag_endpoints` で snap される、 arrangement #024 と同 idiom)。
        let anchor_press_beat_for_session = match kind {
            LoopDragKind::NewRange => view.snap.snap_beat(press_beat, alt, zoom_x_px_per_beat),
            _ => press_beat,
        };
        let anchor_loop = view
            .loop_range
            .unwrap_or((anchor_press_beat_for_session, anchor_press_beat_for_session));
        let state: &mut PianoRollState = ui.widget_state(wid);
        state.loop_drag = Some(LoopDragSession {
            kind,
            anchor_loop,
            anchor_press_beat: anchor_press_beat_for_session,
            anchor_mouse_x: px,
            last_mouse_x: px,
            last_alt: alt,
        });
        None
    } else {
        // plain (Shift 非保持) ruler click/drag → playhead seek session。
        let snapped = view.snap.snap_beat(press_beat, alt, zoom_x_px_per_beat).max(0.0);
        let state: &mut PianoRollState = ui.widget_state(wid);
        state.playhead_drag = Some(PlayheadDragSession {
            last_mouse_x: px,
            last_emitted_beat: snapped,
            anchor_beat: app.cur.transport.playhead_beat,
        });
        Some(snapped)
    }
}

/// `px` が帯のどこを掴むか (帯の外は `None`)。
fn band_kind(view: &PianoRollView, ruler: Rect, px: f32) -> Option<LoopDragKind> {
    Some(match loop_band_hit_kind(view.loop_range?, view.start_beat, view.len_beats, ruler, px, 4.0)? {
        LoopBandHit::Start => LoopDragKind::Start,
        LoopBandHit::End => LoopDragKind::End,
        LoopBandHit::Middle => LoopDragKind::Middle,
    })
}

/// ドラッグ中の loop 範囲。プレビューと確定が同じこれを引く。
pub(super) fn drag_range(ld: &LoopDragSession, view: &PianoRollView, ruler: Rect, zoom_x: f32) -> (f64, f64) {
    // 掴んで動かさずに離しただけでは、格子に乗っていない端を動かさない。
    #[allow(clippy::float_cmp)]
    if ld.kind != LoopDragKind::NewRange && ld.last_mouse_x == ld.anchor_mouse_x {
        return ld.anchor_loop;
    }
    let cur = view.start_beat + f64::from(ld.last_mouse_x - ruler.x) * view.len_beats / f64::from(ruler.w.max(1.0));
    let (start, end) = compute_loop_drag_endpoints(ld, cur, &view.snap, zoom_x);
    if view.loop_owner == LoopOwner::Song {
        return (start, end);
    }
    // セルは content の頭 (0) より前へ出さない (元から前に出ているループはその位置まで)。平行移動は長さを保つ。
    let floor = if ld.kind == LoopDragKind::NewRange { 0.0 } else { ld.anchor_loop.0.min(0.0) };
    let push = (floor - start).max(0.0);
    (start + push, if ld.kind == LoopDragKind::Middle { end + push } else { end.max(floor) })
}

/// 確定した範囲の書き戻し先 (セルのピアノロールの拍は content の拍そのもの)。
pub(super) fn commit_event(owner: LoopOwner, (start, end): (f64, f64)) -> AppEvent {
    match owner {
        LoopOwner::Song => AppEvent::SetLoopRange { start, end },
        LoopOwner::Cell(cell) => {
            AppEvent::Launcher(crate::event_launcher::LauncherEvent::SetCellLoop { cell, start, end })
        }
    }
}

/// セルの帯の上 / ドラッグ中のカーソル。曲のループの帯は従来どおり (Shift が要るので素の hover では示さない)。
pub(super) fn cursor(
    view: &PianoRollView,
    ruler: Rect,
    drag: Option<LoopDragSession>,
    pos: Option<(f32, f32)>,
) -> Option<CursorIcon> {
    if view.loop_owner == LoopOwner::Song {
        return None;
    }
    let kind = match drag {
        Some(ld) => ld.kind,
        None => pos.filter(|&(x, y)| ruler.contains(x, y)).and_then(|(x, _)| band_kind(view, ruler, x))?,
    };
    Some(if kind == LoopDragKind::Middle { CursorIcon::Move } else { CursorIcon::EwResize })
}

/// ループの外 (鳴らない区間) を沈める。ノートは見えて編集もできる。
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
