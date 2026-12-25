//! 1 行テキストの「カーソルを置ける場所」と x の対応。
//!
//! 文を **1 回だけ** shape して全部の境目を出す ([`crate::text_metrics::TextMetrics::caret_stops`])。頭からの部分文字列を境目の数だけ
//! 測ると文字数の 2 乗の手間になり、長い文ではクリックや打鍵のたびに固まる。描画も同じ文を 1 回で並べるので、
//! 測った x と描かれる字の位置も一致する。

/// 文と文字サイズごとの境目の表。文が変わるまで使い回す。
#[derive(Debug, Default)]
pub(crate) struct CaretStops {
    pub(crate) text: String,
    pub(crate) font_size: f32,
    /// `(byte 位置, x)`。byte 順で、先頭 (0) と末尾 (`text.len()`) を必ず含む (作る前だけ空)。
    pub(crate) stops: Vec<(usize, f32)>,
}

impl CaretStops {
    /// この表が `text` / `font_size` のものか。
    pub(crate) fn is_for(&self, text: &str, font_size: f32) -> bool {
        !self.stops.is_empty() && self.font_size.to_bits() == font_size.to_bits() && self.text == text
    }

    /// byte 位置 `at` の x (境目でなければ、その手前の境目)。
    pub(crate) fn x_of(&self, at: usize) -> f32 {
        let after = self.stops.partition_point(|&(b, _)| b <= at);
        after.checked_sub(1).map_or(0.0, |i| self.stops[i].1)
    }

    /// 文の幅 (改行を含む文では一番長い行)。
    pub(crate) fn width(&self) -> f32 {
        self.stops.iter().fold(0.0, |w, s| w.max(s.1))
    }

    /// `x` に一番近い境目 (クリックでカーソルを置く場所)。
    pub(crate) fn nearest(&self, x: f32) -> usize {
        self.stops.iter().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(0, |s| s.0)
    }

    /// `x` を含む文字の始まり (どの文字の上でもなければ、一番近い文字)。右から左へ書く字では境目の x が減っていく。
    pub(crate) fn char_at(&self, x: f32) -> usize {
        let gap = |w: &[(usize, f32)]| {
            let (left, right) = (w[0].1.min(w[1].1), w[0].1.max(w[1].1));
            if (left..right).contains(&x) { -1.0 } else { (left - x).max(x - right).max(0.0) }
        };
        self.stops.windows(2).min_by(|a, b| gap(a).total_cmp(&gap(b))).map_or(0, |w| w[0].0)
    }
}
