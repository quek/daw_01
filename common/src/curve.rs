//! 2 点の間を結ぶ線の形 (横の進み `u` 0..=1 → 高さ 0..=1)。オートメーションと MSEG が同じ式を使う。
//!
//! 弧は指数関数 `(e^{ku} - 1) / (e^k - 1)`。`k` (`bend`) が曲がりの量で、正なら前半が緩く後半が急、負ならその逆。
//!
//! - 符号を変えると、直線をはさんで裏返した形になる (上と下へ同じだけ曲がる)。
//! - 中点の高さは `1 / (e^{k/2} + 1)`。`k` を大きくすれば角まで届く。
//! - 一部を切り出しても同じ式のまま、`k` が幅に比例する (曲がった線の途中に点を足しても形が変わらない)。

/// 曲がりの量の上限。これより曲げても、画面では直角と見分けが付かない。
pub const MAX_BEND: f32 = 100.0;

/// 弧の高さ。
#[inline]
#[must_use]
pub(crate) fn arc(u: f64, bend: f32) -> f64 {
    // 上限より先は、指数が桁あふれして値にならない。
    let k = f64::from(bend.clamp(-MAX_BEND, MAX_BEND));
    // 直線との差は最大でも `|k| / 8`。0 / 0 になる手前で直線にする (数でない曲がりも直線)。
    if k.abs() >= 1e-6 { (k * u).exp_m1() / k.exp_m1() } else { u }
}

/// S 字の高さ。弧を半分の大きさにして、中点で点対称に 2 つつないだ形 (正なら両端が緩く、負なら中ほどが緩い)。
#[inline]
#[must_use]
pub(crate) fn s_curve(u: f64, bend: f32) -> f64 {
    if u < 0.5 { 0.5 * arc(2.0 * u, bend) } else { 1.0 - 0.5 * arc(2.0 * (1.0 - u), bend) }
}

/// 弧を横の `u` (0..=1) で 2 本に割ったときの、前と後の曲がり。形は変わらない。
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn split(bend: f32, u: f64) -> (f32, f32) {
    let bend = f64::from(bend);
    ((bend * u) as f32, (bend * (1.0 - u)) as f32)
}

/// 続いている 2 本の弧を 1 本につないだときの曲がり ([`split`] の逆)。
#[must_use]
pub fn join(a: f32, b: f32) -> f32 {
    (a + b).clamp(-MAX_BEND, MAX_BEND)
}

/// `(u, v)` を通る弧の曲がりの量 (`0 < u < 1`)。届かない高さなら上限で止まる。
#[must_use]
pub fn arc_through(u: f64, v: f64) -> f32 {
    // 高さは `bend` が増えると単調に下がる。
    let (mut lo, mut hi) = (-MAX_BEND, MAX_BEND);
    for _ in 0..32 {
        let mid = f32::midpoint(lo, hi);
        if arc(u, mid) > v { lo = mid } else { hi = mid }
    }
    f32::midpoint(lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: [f64; 9] = [0.0, 0.02, 0.1, 0.3, 0.5, 0.7, 0.9, 0.98, 1.0];

    /// 端を通り、符号を変えると直線をはさんで裏返しになり、上限を越えて曲げても値が壊れない。
    #[test]
    fn both_shapes_bend_equally_up_and_down() {
        for bend in [0.0, 1e-7, 0.5, 3.0, 20.0, MAX_BEND, 800.0] {
            for shape in [arc, s_curve] {
                assert_eq!((shape(0.0, bend), shape(1.0, bend)), (0.0, 1.0), "bend {bend}");
            }
            for u in US {
                assert!((arc(u, -bend) - (1.0 - arc(1.0 - u, bend))).abs() < 1e-12, "弧 bend {bend} u {u}");
                assert!((s_curve(u, bend) - (1.0 - s_curve(1.0 - u, bend))).abs() < 1e-12, "S bend {bend} u {u}");
            }
        }
        assert!(arc(0.5, 9.2) < 0.0101 && arc(0.5, -9.2) > 0.9899, "中点が上下の端の近くまで届く");
        assert_eq!(arc(0.3, f32::NAN), 0.3);
    }

    /// 割った弧は元の線の上に乗り、つなげば元の弧に戻る。
    #[test]
    fn a_piece_of_an_arc_is_an_arc() {
        for bend in [-12.0, -1.5, 0.75, 6.0] {
            for cut in [0.25, 0.5, 0.875] {
                let (before, after) = split(bend, cut);
                assert_eq!(join(before, after), bend);
                for u in US {
                    let left = arc(cut, bend) * arc(u, before);
                    assert!((left - arc(cut * u, bend)).abs() < 1e-12);
                    let right = arc(cut, bend) + (1.0 - arc(cut, bend)) * arc(u, after);
                    assert!((right - arc(cut + (1.0 - cut) * u, bend)).abs() < 1e-12);
                }
            }
        }
        assert_eq!(join(80.0, 60.0), MAX_BEND);
    }

    #[test]
    fn an_arc_goes_through_the_requested_point() {
        for u in [0.02, 0.3, 0.5, 0.9] {
            for v in [0.01, 0.2, 0.5, 0.95] {
                let bend = arc_through(u, v);
                assert!(bend.abs() > MAX_BEND * 0.99 || (arc(u, bend) - v).abs() < 1e-6, "({u}, {v}) → {bend}");
            }
        }
        assert!(arc_through(0.5, -1.0) > 99.0 && arc_through(0.5, 2.0) < -99.0, "範囲の外は上限で止まる");
    }
}
