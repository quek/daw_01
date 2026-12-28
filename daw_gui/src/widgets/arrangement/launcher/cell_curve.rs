//! セルの中身の写像と、オートメーションレーン行のセルの曲線。
//!
//! ランチャー帯 (`draw`) と Mixer の格子 (`view::mixer_launcher`) が **同じ 1 本**で描く
//! (面ごとに写像を書くと、同じセルの曲線が面によって違う位置に出る)。

use super::*;

/// セルの中身 (波形 / MIDI / 曲線 / サムネイル) の写像。
///
/// セルの窓 (`[content_offset, content_offset + len)`) を `area` の内側幅いっぱいに
/// 引き伸ばした写像。アレンジと違いビューのズームには依存しない — セルは
/// 「撃った瞬間を原点とするループ 1 周」で、時間軸上の位置を持たないため。
/// 長さ 0 のセルは写像が定義できない (`None`)。
#[must_use]
pub(super) fn cell_content_map(area: Rect, cell: &LauncherCellView) -> Option<ContentMap> {
    if cell.len_beats <= 0.0 {
        return None;
    }
    let inner_x = area.x + 2.0;
    let inner_w = f64::from((area.w - 4.0).max(1.0));
    let px_per_beat = inner_w / cell.len_beats;
    #[allow(clippy::cast_possible_truncation)]
    Some(ContentMap {
        origin_x: f64::from(inner_x) - cell.content_offset_beats * px_per_beat,
        px_per_beat,
    })
}

/// レーン行のセルの線。横は `area` の写像 ([`cell_content_map`])、縦は `top` から高さ `h` (値の上端が上)。
/// 線の無いセルと、長さ 0 のセルは `None`。
#[must_use]
pub(crate) fn cell_line(
    cell: &LauncherCellView,
    area: Rect,
    (top, h): (f32, f32),
    ink: Color,
    line_width_px: f32,
) -> Option<daw_ui_renderer::LineBatch> {
    let map = cell_content_map(area, cell)?;
    let CellLine { range, points } = cell.line.as_ref()?;
    let plot = curve::LinePlot { range: *range, x0: map.origin_x, px_per_beat: map.px_per_beat, top, h };
    let from = cell.content_offset_beats;
    let line = plot.line(points, (from, from + cell.len_beats));
    (line.len() >= 2).then(|| curve::line_batch(&line, ink, line_width_px, area))
}
