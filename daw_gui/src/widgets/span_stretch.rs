//! 複数の区間 (ノート / コードの箱) をまとめて比例伸縮する計算。選択の反対側の端を軸に、開始と長さを同じ倍率で動かす。

/// 軸 `pivot` からの距離を `factor` 倍する写像。
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpanStretch {
    pivot: f64,
    factor: f64,
}

impl SpanStretch {
    /// `spans` = 対象の `(開始, 長さ, 開始を置ける (下限, 上限))`。`right` = 右端を掴んだ (軸は集合の先頭、左端なら集合の末尾)。
    /// 掴んだ端 `edge` を `delta` 動かす。倍率は全区間の開始が限りを守れる範囲に収める (1 つずつ clamp すると比率が
    /// 崩れる)。既に `min_len` より短い区間は縮小を妨げない。対象が無い / 端が軸と重なるなら `None`。
    pub(crate) fn new(
        spans: impl Iterator<Item = (f64, f64, (f64, f64))> + Clone,
        right: bool,
        edge: f64,
        delta: f64,
        min_len: f64,
    ) -> Option<Self> {
        let pivot = if right {
            spans.clone().map(|(start, ..)| start).fold(f64::INFINITY, f64::min)
        } else {
            spans.clone().map(|(start, len, _)| start + len).fold(f64::NEG_INFINITY, f64::max)
        };
        let extent = edge - pivot;
        if !extent.is_finite() || extent.abs() <= f64::EPSILON {
            return None;
        }
        let shortest = spans.clone().map(|(_, len, _)| len).filter(|&len| len >= min_len).fold(f64::INFINITY, f64::min);
        let mut lo = if shortest.is_finite() { min_len / shortest } else { 1.0 };
        let mut hi = f64::INFINITY;
        for (start, _, (min_start, max_start)) in spans {
            // 開始が限りに着く倍率。軸より右の区間は縮めると下限へ、伸ばすと上限へ近づき、左の区間はその逆。
            let limit = |bound: f64| (bound - pivot) / (start - pivot);
            if start > pivot {
                lo = lo.max(limit(min_start).min(1.0));
                hi = hi.min(limit(max_start).max(1.0));
            } else if start < pivot {
                hi = hi.min(limit(min_start).max(1.0));
                lo = lo.max(limit(max_start).min(1.0));
            }
        }
        Some(Self { pivot, factor: (1.0 + delta / extent).clamp(lo, hi) })
    }

    pub(crate) fn apply(self, start: f64, len: f64) -> (f64, f64) {
        if self.factor == 1.0 {
            // 計算を通すと丸めで値が動き、触っただけで曲が変わる。
            return (start, len);
        }
        (self.pivot + (start - self.pivot) * self.factor, len * self.factor)
    }
}
