//! ホイールボタン (中ボタン) のドラッグで、囲んだ範囲を画面いっぱいにズームする操作。アレンジ / ピアノロール /
//! Audio Editor / Automation Editor が同じ 1 本を使う。
//!
//! **どの向きをズームするかは、囲みの形で決まる** ([`picked_axes`])。横へ引けば横だけ、斜めに引けば縦も。囲みの絵は
//! 実際にズームする範囲そのもの (縦は行の境目に吸着し、動かさない向きは端から端まで塗る) なので、離す前に結果が分かる。
//! 動かさずに離す / 押したまま Esc なら何も起きない。

use daw_ui_core::{DragKind, Ui};
use daw_ui_platform::CursorIcon;
use daw_ui_renderer::{Rect, RectCommand};

use crate::state::AppData;

/// これより動かしていない向きは、引いたとみなさない (px)。
const SLOP: f32 = 4.0;
/// もう片方の向きへ主に引いていても、これだけ動かしていれば囲んだとみなす (px)。横へ引く手のぶれは数えない。
const WIDE: f32 = 24.0;

/// 囲んだ範囲。`None` の向きはズームしない。
pub(crate) struct ZoomArea<R> {
    /// 画面の x の範囲 (左, 右)。
    pub x: Option<(f32, f32)>,
    /// 行の範囲 (何を行と呼ぶかは面が決める)。
    pub rows: Option<R>,
}

/// このフレームのドラッグ。
pub(crate) enum ZoomDrag<R> {
    Off,
    /// 引いている途中。囲みは画面の場所で覚えているので、この間は再生追従で画面を流さない。
    Held,
    /// 離した。
    Done(ZoomArea<R>),
}

/// 横 `dx` / 縦 `dy` (px) の囲みが、どの向きをズームするか。
fn picked_axes(dx: f32, dy: f32) -> (bool, bool) {
    (dx >= WIDE || (dx >= SLOP && dx >= dy), dy >= WIDE || (dy >= SLOP && dy > dx))
}

/// `press` の中で始めたホイールボタンのドラッグ。囲みを `area` に描く。
///
/// `rows_at((上, 下))` = 画面の y の範囲が触れている行と、その上端・下端の y。縦にズームしない面と、`area` の外
/// (ルーラーなど) で始めたドラッグは、縦を動かさない。
pub(crate) fn zoom_drag<R>(
    ui: &mut Ui<'_, AppData>,
    id: &'static str,
    press: Rect,
    area: Rect,
    rows_at: impl FnOnce((f32, f32)) -> Option<(R, (f32, f32))>,
) -> ZoomDrag<R> {
    let Some(drag) = ui.take_middle_drag_in_rect(("zoom_drag", id), press) else { return ZoomDrag::Off };
    let released = drag.kind == DragKind::Released;
    let span = |a: f32, b: f32, lo: f32, len: f32| {
        let [a, b] = [a, b].map(|v| v.clamp(lo, lo + len.max(0.0)));
        (a.min(b), a.max(b))
    };
    let x = span(drag.anchor.0, drag.current.0, area.x, area.w);
    let y = span(drag.anchor.1, drag.current.1, area.y, area.h);
    let in_rows = (area.y..area.y + area.h).contains(&drag.anchor.1);
    let rows = in_rows.then(|| rows_at(y)).flatten();
    let (zoom_x, zoom_y) = picked_axes(x.1 - x.0, if rows.is_some() { y.1 - y.0 } else { 0.0 });
    let (x, rows) = (zoom_x.then_some(x), rows.filter(|_| zoom_y));
    if x.is_none() && rows.is_none() {
        return if released { ZoomDrag::Off } else { ZoomDrag::Held };
    }
    ui.set_cursor(CursorIcon::Crosshair);
    let (x0, x1) = x.unwrap_or((area.x, area.x + area.w));
    let (y0, y1) = rows.as_ref().map_or((area.y, area.y + area.h), |(_, y)| *y);
    let (fill, border) = (ui.palette().marquee_fill, ui.palette().marquee_border);
    ui.push_rect(RectCommand {
        rect: Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 },
        fill,
        border,
        border_width: 1.0,
        radius: [0.0; 4],
        clip_rect: Some(area),
    });
    if released { ZoomDrag::Done(ZoomArea { x, rows: rows.map(|(r, _)| r) }) } else { ZoomDrag::Held }
}

#[cfg(test)]
mod tests {
    use super::picked_axes;

    #[test]
    fn 引いた形でズームする向きが決まる() {
        for ((dx, dy), want) in [
            ((3.0, 3.0), (false, false)),
            ((10.0, 2.0), (true, false)),
            ((300.0, 15.0), (true, false)),
            ((300.0, 60.0), (true, true)),
            ((2.0, 10.0), (false, true)),
            ((10.0, 200.0), (false, true)),
        ] {
            assert_eq!(picked_axes(dx, dy), want, "{dx} x {dy}");
        }
    }
}
