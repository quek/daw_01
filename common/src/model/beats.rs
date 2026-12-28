//! 拍の位置の比べ方。
//!
//! 3 連符のような割り切れない位置は、同じ位置でも足し引きの順が違うだけで 1 ulp ずれる
//! (`4.0 + 1.0 / 3.0 - 1.0 / 3.0 = 3.9999999999999996`)。境目を厳密に比べると、同じ位置にいるものが境目の両側に
//! 割れて、片方だけ消える / 動かない / 鳴らない。時間を割る・詰める・窓の内外を決める判定はここを通す。

/// これより近い 2 つの位置は同じ位置とみなす (拍)。これ以下の長さの断片は作らない。
pub const BEAT_EPS: f64 = 1e-9;

/// `a` と `b` が同じ位置か。
#[must_use]
#[inline]
pub fn same_beat(a: f64, b: f64) -> bool {
    (a - b).abs() <= BEAT_EPS
}

/// `beat` が境目 `edge` 以降にあるか (境目ちょうどを含む)。
#[must_use]
#[inline]
pub fn at_or_after(beat: f64, edge: f64) -> bool {
    beat >= edge - BEAT_EPS
}

/// `beat` が区間 `[start, end)` にあるか。境目ちょうどのものは、そこから始まる区間だけに入る。
#[must_use]
#[inline]
pub fn beat_in_span(beat: f64, start: f64, end: f64) -> bool {
    at_or_after(beat, start) && !at_or_after(beat, end)
}

/// `at` が区間 `(start, end)` を 2 つに割るか (端ちょうどは割らない)。
#[must_use]
#[inline]
pub fn cuts_span(at: f64, start: f64, end: f64) -> bool {
    !at_or_after(start, at) && !at_or_after(at, end)
}

/// 区間 `a` と `b` が重なるか (端で接しているだけなら重ならない)。
#[must_use]
#[inline]
pub fn spans_overlap(a: (f64, f64), b: (f64, f64)) -> bool {
    !at_or_after(a.0, b.1) && !at_or_after(b.0, a.1)
}

/// 区間 `a` と `b` が同じか。
#[must_use]
#[inline]
pub fn same_span(a: (f64, f64), b: (f64, f64)) -> bool {
    same_beat(a.0, b.0) && same_beat(a.1, b.1)
}

/// 区間 `inner` が `outer` に丸ごと入るか (端が揃っていてもよい)。
#[must_use]
#[inline]
pub fn span_within(inner: (f64, f64), outer: (f64, f64)) -> bool {
    at_or_after(inner.0, outer.0) && at_or_after(outer.1, inner.1)
}

/// 端が `from` から `to` へ動いた量 (拍)。同じ位置とみなす差は 0 にする — 浮動小数の往復で端を 1 ulp も動かさない。
#[must_use]
#[inline]
pub fn moved_by(from: f64, to: f64) -> f64 {
    if same_beat(from, to) { 0.0 } else { to - from }
}
