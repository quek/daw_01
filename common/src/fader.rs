//! フェーダーの目盛: 音量 (dB / 線形振幅) と、つまみの位置 (0 = 下端、1 = 上端) の対応。
//!
//! ミキサーのフェーダーとメーター、音量系のつまみ、レーンの縦、変調の深さが全部これで動く
//! ([`crate::model::ParamRange::Fader`])。どこで同じ音量を見ても同じ高さになり、レーンに引いた直線は、フェーダーを
//! 一定の速さで動かしたのと同じに聞こえる。

/// 目盛の下端 (dB)。ここは無音で、数値では `-inf` と書く。
pub const SILENCE_DB: f64 = -60.0;

/// (dB, 位置)。間は直線でつなぐ。上ほど広く取り、よく使う 0 dB の近くを細かく動かせるようにする。
/// 画面は位置を f32 で持ち運ぶので、f32 の値で書く (0 dB へ戻したつまみが、往復でちょうど 0 dB になる)。
const CURVE: [(f64, f32); 12] = [
    (6.0, 1.00),
    (0.0, 0.89),
    (-6.0, 0.79),
    (-12.0, 0.68),
    (-18.0, 0.59),
    (-24.0, 0.49),
    (-30.0, 0.40),
    (-36.0, 0.31),
    (-42.0, 0.23),
    (-48.0, 0.15),
    (-54.0, 0.07),
    (SILENCE_DB, 0.00),
];

/// 振幅が 2 倍になる dB (`20·log10(2)`)。
const DB_PER_OCTAVE: f64 = 6.020_599_913_279_624;

/// dB → 位置。範囲の外は端に留まる。
#[must_use]
pub fn db_to_frac(db: f64) -> f64 {
    along(db, |p| p.0, |p| f64::from(p.1))
}

/// 位置 → dB。範囲の外は端に留まる (下端は [`SILENCE_DB`]。無音として扱うのは [`frac_to_amp`])。
#[must_use]
pub fn frac_to_db(frac: f64) -> f64 {
    along(frac, |p| f64::from(p.1), |p| p.0)
}

/// 線形振幅 (`1.0` = 0 dB) → 位置。無音は下端。
#[must_use]
pub fn amp_to_frac(amp: f64) -> f64 {
    if amp <= 0.0 { 0.0 } else { db_to_frac(amp.log2() * DB_PER_OCTAVE) }
}

/// 位置 → 線形振幅。下端は無音。
#[must_use]
pub fn frac_to_amp(frac: f64) -> f64 {
    if frac <= 0.0 { 0.0 } else { (frac_to_db(frac) / DB_PER_OCTAVE).exp2() }
}

/// 表の `from` の列で `x` にある所の、`to` の列の値。
#[inline]
fn along(x: f64, from: impl Fn((f64, f32)) -> f64, to: impl Fn((f64, f32)) -> f64) -> f64 {
    let (top, bottom) = (CURVE[0], CURVE[CURVE.len() - 1]);
    if x >= from(top) {
        return to(top);
    }
    for w in CURVE.windows(2) {
        let (hi, lo) = (w[0], w[1]);
        if x >= from(lo) {
            return to(lo) + (to(hi) - to(lo)) * (x - from(lo)) / (from(hi) - from(lo));
        }
    }
    to(bottom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_round_trips_and_stays_inside() {
        for (db, frac) in [(6.0, 1.0), (0.0, 0.89), (-3.0, 0.84), (-30.0, 0.40), (-57.0, 0.035), (-60.0, 0.0)] {
            assert!((db_to_frac(db) - frac).abs() < 1e-7, "{db} dB");
            assert!((frac_to_db(frac) - db).abs() < 1e-5, "位置 {frac}");
        }
        #[allow(clippy::cast_possible_truncation)]
        let unity = amp_to_frac(1.0) as f32;
        assert_eq!(frac_to_amp(f64::from(unity)), 1.0, "0 dB は、画面の f32 の位置を往復してもちょうど 0 dB");
        assert_eq!((db_to_frac(20.0), db_to_frac(f64::NEG_INFINITY)), (1.0, 0.0));
        assert_eq!((frac_to_db(2.0), frac_to_db(-1.0)), (6.0, -60.0));
        for amp in [2.0_f64.sqrt(), 1.0, 0.5, 0.01] {
            assert!((frac_to_amp(amp_to_frac(amp)) - amp).abs() < 1e-9, "{amp}");
        }
        assert_eq!((amp_to_frac(0.0), frac_to_amp(0.0)), (0.0, 0.0), "下端は無音");
    }
}
