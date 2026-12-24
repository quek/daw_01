//! メトロノームのアイコン (台形の胴と、右へ振れた振り子)。フォントに読み取れる字形が無いので線で描く。

use daw_ui_core::Ui;
use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect};

use crate::app::AppData;

/// アイコンの大きさ (px)。下の座標はこの枠の中で書く。
const W: f32 = 16.0;
const H: f32 = 18.0;

/// 胴の輪郭と、振り子の支点の高さの横線。
const BODY: &[[[f32; 2]; 2]] = &[
    [[4.5, 1.5], [9.5, 1.5]],
    [[9.0, 1.5], [13.0, 16.5]],
    [[14.0, 16.5], [0.0, 16.5]],
    [[1.0, 16.5], [5.0, 1.5]],
    [[2.0, 12.5], [12.0, 12.5]],
];
/// 振り子の棒。
const ROD: &[[[f32; 2]; 2]] = &[[[7.0, 12.5], [15.5, 1.5]]];
/// 棒の先に近いおもり (棒に直交する短い太線)。胴の辺と重なると潰れて見えるので、胴の外に置く。
const WEIGHT: &[[[f32; 2]; 2]] = &[[[11.9, 3.2], [15.1, 5.6]]];

/// `rect` の中央に描く。
pub(crate) fn draw(ui: &mut Ui<'_, AppData>, rect: Rect, ink: Color) {
    let (ox, oy) = ((rect.x + (rect.w - W) * 0.5).round(), (rect.y + (rect.h - H) * 0.5).round());
    let at = |[x, y]: [f32; 2]| [ox + x, oy + y];
    for (lines, width) in [(BODY, 1.5), (ROD, 1.5), (WEIGHT, 3.0)] {
        let segments: Vec<LineSegment> =
            lines.iter().map(|&[a, b]| LineSegment { a: at(a), b: at(b), color: ink }).collect();
        ui.push_lines(LineBatch { segments: segments.into(), line_width_px: width, clip_rect: None });
    }
}
