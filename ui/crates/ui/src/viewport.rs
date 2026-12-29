//! `ViewportState1D` — 1 次元 (時間軸 / pitch / track index 等) の表示範囲。
//!
//! 単位 (`unit`) は呼び出し側のドメインに依存:
//! - 波形: 1 unit = 1 sample (frame)
//! - piano_roll: 1 unit = 1 beat (X 軸) / 1 semitone (Y 軸)
//! - arrangement: 1 unit = 1 sample (X 軸) / 1 track (Y 軸)
//!
//! `f64` を採用するのは、大規模 DAW project の sample 数 (= 24h @ 48 kHz ≈ 4.1G) が `u32` を
//! 超えるため。fractional zoom (e.g. 0.5 sample / px のサブサンプル表示) も自然に扱える。

/// 1 次元の view 範囲。`view_start` / `view_len` は呼び出し側のドメイン単位。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportState1D {
    /// 表示範囲の先頭 unit (≥ 0)。
    pub view_start: f64,
    /// 表示範囲の長さ unit (> 0)。
    pub view_len: f64,
}

impl ViewportState1D {
    pub const fn new(start: f64, len: f64) -> Self {
        Self { view_start: start, view_len: len }
    }

    /// `unit` を `viewport_px` 内のピクセル座標に変換 (左端 = view_start、右端 = view_start+view_len)。
    pub fn unit_to_px(&self, u: f64, viewport_px: f32) -> f32 {
        if self.view_len <= 0.0 {
            return 0.0;
        }
        ((u - self.view_start) / self.view_len * f64::from(viewport_px)) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_to_px_spans_the_viewport() {
        let v = ViewportState1D::new(1000.0, 4800.0);
        assert!(v.unit_to_px(1000.0, 1920.0).abs() < 1e-3);
        assert!((v.unit_to_px(2500.0, 1920.0) - 600.0).abs() < 1e-3);
        assert!((v.unit_to_px(5800.0, 1920.0) - 1920.0).abs() < 1e-3);
    }
}
