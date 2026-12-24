//! daw_gui 固有の library widget。
//!
//! daw-ui-core は Model 非依存の汎用 immediate-mode プリミティブ (button / fader /
//! waveform / heavy キャッシュ …) を提供する。 arrangement のように **`common::model`
//! (Song / Track / Clip) と `AppData` を直接読み、 `edit_song` 経由で `Edit<AppData>` を
//! 直発行する** DAW 固有の複合 widget は daw-ui-core には置けない (Model 非依存の不変条件を
//! 破る)。 それらをここに置く (S4b で `ui/crates` から移設)。
//!
//! 汎用プリミティブ (heavy / push_rect / take_drag_rect_in_rect …) は引き続き
//! daw-ui-core の `pub` API を呼ぶ。

pub mod arrangement;
pub(crate) mod chord_colors;
pub mod piano_roll;
pub mod ruler_ops;
pub mod select_modifier;
pub(crate) mod span_stretch;
pub mod time_grid;

/// r.md #142: 無効トラックの面 (アレンジの行 / ヘッダ / ランチャーのセル / ミキサーの strip) に重ねる斜線。
/// `row_dim_ink` で沈めた上に重ね、「暗いだけ」で読み違えないようにする。色は `text_dim` を薄めたもの
/// (テーマの極性に従う = 暗いテーマでは明るい線、明るいテーマでは暗い線)。斜線の位相は画面座標に揃うので、
/// 行の帯をヘッダ / レーン / セルに分けて描いても線が途切れずにつながる。
#[must_use]
pub fn disabled_hatch(rect: daw_ui_renderer::Rect, p: &daw_ui_core::theme::Palette) -> daw_ui_renderer::LineBatch {
    const SPACING_PX: f32 = 8.0;
    let color = p.text_dim.with_alpha(0.22);
    let bottom = rect.y + rect.h;
    // x + y = k の平行線。k を SPACING_PX の倍数に揃える (画面座標で位相を固定)。
    let mut k = ((rect.x + rect.y) / SPACING_PX).floor() * SPACING_PX;
    let hi = rect.x + rect.w + bottom;
    let mut segments = Vec::new();
    while rect.w > 1.0 && rect.h > 1.0 && k <= hi {
        segments.push(daw_ui_renderer::LineSegment { a: [k - rect.y, rect.y], b: [k - bottom, bottom], color });
        k += SPACING_PX;
    }
    daw_ui_renderer::LineBatch { segments: segments.into(), line_width_px: 1.5, clip_rect: Some(rect) }
}

/// 1 軸のスクロールで、範囲 `lo..hi` が窓 `off..off + view` に入るように動かした後の `off` (入っていれば
/// そのまま)。範囲が窓より広ければ `lo` (先頭) を見せる。ランチャー帯 / Mixer の格子が Launchpad の枠・
/// キーボードの焦点・改名を始めたストリップを追うときの 1 本 (単位は px でも列数でもよい)。
#[must_use]
pub fn reveal_offset(off: f32, view: f32, lo: f32, hi: f32) -> f32 {
    if lo < off {
        lo
    } else if hi > off + view {
        (hi - view).min(lo)
    } else {
        off
    }
}

/// slice 境界の縦線を出す最小間隔 (px)。 これより密なスライスは線だけで領域が
/// 埋まって波形もスライス配置も読めなくなるので間引く。
///
/// アレンジビュー ([`arrangement`]) とオーディオエディタ
/// (`crate::view::audio_editor`) の **両方**が同じ規約で描くための SSoT
/// (r.md #41: 片方だけガードが無く、 長尺素材を Slice にすると
/// オーディオエディタが縦線で埋まっていた)。
pub const SLICE_DIVIDER_MIN_PX: f32 = 3.0;

/// 昇順の x 列から、 直前に採用した線と `SLICE_DIVIDER_MIN_PX` 以上離れたものだけを残す。
///
/// 「スライス幅」 ではなく「隣接する線の間隔」 で間引くので、 gap で離れた細い
/// スライス (伸ばした Slice clip) の頭にはちゃんと線が出る。
pub fn thin_slice_dividers(xs: impl IntoIterator<Item = f32>) -> Vec<f32> {
    let mut kept: Vec<f32> = Vec::new();
    for x in xs {
        if kept.last().is_none_or(|&p| x - p >= SLICE_DIVIDER_MIN_PX) {
            kept.push(x);
        }
    }
    kept
}
