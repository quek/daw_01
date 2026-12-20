//! 拍の区間 → 画面の `(x, w)`。画面から遠い端を f64 のうちに切り詰める (サンプル単位まで拡大したときの f32 丸め対策)。

use daw_ui_renderer::Rect;

/// 拍の区間を画面の `(x, w)` (最小幅 2px) にする。`origin_x` は `view_start` の拍の画面 x、
/// `rel_start` は区間の頭の `view_start` からの拍。
///
/// **画面外へはみ出す端は `bounds` の左右 ± [`SPAN_CLAMP_MARGIN_PX`] へ f64 のうちに切り詰める**。
/// サンプル単位まで拡大すると長いクリップの端は画面から ±1e8 px 離れ、`(x, w)` を f32 で持つと
/// 8 px 刻みに丸まって、画面に見えている側の端 (`x + w`) まで数 px ずれる。切り詰める位置は
/// 画面外なので、枠線・角丸・端の掴み (± 数 px) は見え方も当たりも変わらない。
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub(super) fn beat_span_x(origin_x: f32, rel_start: f64, len_beats: f64, beat_to_px: f64, bounds: Rect) -> (f32, f32) {
    let x0 = f64::from(origin_x) + rel_start * beat_to_px;
    let x1 = x0 + len_beats * beat_to_px;
    let lo = f64::from(bounds.x) - SPAN_CLAMP_MARGIN_PX;
    let hi = f64::from(bounds.x + bounds.w) + SPAN_CLAMP_MARGIN_PX;
    let (x0, x1) = (x0.clamp(lo, hi), x1.clamp(lo, hi));
    (x0 as f32, ((x1 - x0) as f32).max(2.0))
}

/// [`beat_span_x`] が端を切り詰める、`bounds` の外側の余白 (px)。端の掴み (± 数 px) や枠線より十分広く、
/// f32 で画面座標を 1/16 px 以下の精度で持てる大きさ。
pub(super) const SPAN_CLAMP_MARGIN_PX: f64 = 4096.0;
