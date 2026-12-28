//! 曲線を、本物と見分けのつかない折れ線にする。

use daw_ui_renderer::{Color, LineSegment};

/// 折れ線が本当の曲線から縦に外れてよい量 (px)。
const TOLERANCE_PX: f32 = 0.25;
/// これより狭い幅は割らない (px)。縦に切り立った所はここで止まる。
const MIN_WIDTH_PX: f32 = 0.5;
/// 真ん中だけ見ると直線でも、この幅 (px) までは割る。曲がり目や段が 2 つ以上入っていることがある。
const COARSE_PX: f32 = 4.0;

/// `from` から `to` まで進む間、進み (0..=1) での y が `y_at` の曲線を折れ線にして、`from` より後の点を `out` に足す
/// (`from` は呼び出し側が積んでおく)。
pub fn flatten(y_at: impl Fn(f64) -> f32, from: (f32, f32), to: (f32, f32), out: &mut Vec<(f32, f32)>) {
    subdivide(&y_at, (from.0, to.0), (0.0, from.1), (1.0, to.1), out);
    out.push(to);
}

/// `l`..`r` (進み, y) の間の点を足す。真ん中が両端を結ぶ線から見えるほど離れていれば半分に割る。
fn subdivide(
    y_at: &impl Fn(f64) -> f32,
    (x0, x1): (f32, f32),
    l: (f64, f32),
    r: (f64, f32),
    out: &mut Vec<(f32, f32)>,
) {
    #[allow(clippy::cast_possible_truncation)]
    let width = (x1 - x0).abs() * (r.0 - l.0) as f32;
    if width <= MIN_WIDTH_PX {
        return;
    }
    let u = f64::midpoint(l.0, r.0);
    let y = y_at(u);
    if width <= COARSE_PX && (y - f32::midpoint(l.1, r.1)).abs() <= TOLERANCE_PX {
        return;
    }
    subdivide(y_at, (x0, x1), l, (u, y), out);
    #[allow(clippy::cast_possible_truncation)]
    out.push((x0 + (x1 - x0) * u as f32, y));
    subdivide(y_at, (x0, x1), (u, y), r, out);
}

/// 折れ線を、1 色の線分に。
pub fn segments(points: &[(f32, f32)], color: Color) -> impl Iterator<Item = LineSegment> {
    points.windows(2).map(move |w| LineSegment { a: w[0].into(), b: w[1].into(), color })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真ん中がたまたま両端を結ぶ線の上にあっても、途中の段を飛ばさない。
    #[test]
    fn steps_are_not_joined_by_a_slope() {
        let stairs = |u: f64| ((u * 4.0).floor() as f32 / 3.0).min(1.0) * 100.0;
        let mut line = vec![(0.0, stairs(0.0))];
        flatten(stairs, (0.0, stairs(0.0)), (200.0, stairs(1.0)), &mut line);
        for w in line.windows(2).filter(|w| (w[0].1 - w[1].1).abs() > 1.0) {
            assert!(w[1].0 - w[0].0 <= MIN_WIDTH_PX, "{w:?} が坂になっている");
        }
        assert_eq!(line.last(), Some(&(200.0, 100.0)));
    }
}
