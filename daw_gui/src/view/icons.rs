//! 線で描くアイコン。フォントに意味の伝わる字形が無いボタンに使う (色はテーマとボタンの on / off に追従する)。

use std::hash::Hash;

use daw_ui_core::{Edit, Palette, ToggleButtonStyle, Ui};
use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect};

use crate::app::AppData;

/// 1 枠の大きさ (px)。座標はこの正方形の中で書く。横線と縦線は .5 に置くとにじまない。
const SIZE: f32 = 18.0;
const THIN: f32 = 1.5;
const THICK: f32 = 3.0;

/// クローム面 `bg` に置く ■ ▶ ▶| の色。ノブの指針などと同じハンドル色を、`bg` の上で立つ明度に寄せる。
/// クリップの塗りの上の ▶ には使わない (任意の色の上では `Palette::ink_for` の白黒 2 択が最も読める)。
pub(crate) fn symbol_ink(p: &Palette, bg: Color) -> Color {
    p.adapt_on(bg, p.handle_active)
}

type Line = [[f32; 2]; 2];

/// 太さごとの線の集まり。
pub(crate) type Icon = &'static [(f32, &'static [Line])];

/// 台形の胴と、右へ振れた振り子。おもりは胴の辺と重なると潰れて見えるので、胴の外に置く。
pub(crate) const METRONOME: Icon = &[
    (
        THIN,
        &[
            [[5.5, 1.5], [10.5, 1.5]],
            [[10.0, 1.5], [14.0, 16.5]],
            [[15.0, 16.5], [1.0, 16.5]],
            [[2.0, 16.5], [6.0, 1.5]],
            [[3.0, 12.5], [13.0, 12.5]],
            [[8.0, 12.5], [16.5, 1.5]],
        ],
    ),
    (THICK, &[[[12.9, 3.2], [16.1, 5.6]]]),
];

/// 上を右へ、下を左へ回る 2 本の矢印。
pub(crate) const LOOP: Icon = &[(
    THIN,
    &[
        [[2.5, 9.0], [2.5, 6.5]],
        [[2.5, 6.5], [4.5, 4.5]],
        [[4.5, 4.5], [15.5, 4.5]],
        [[12.5, 1.5], [15.5, 4.5]],
        [[15.5, 4.5], [12.5, 7.5]],
        [[15.5, 9.0], [15.5, 11.5]],
        [[15.5, 11.5], [13.5, 13.5]],
        [[13.5, 13.5], [2.5, 13.5]],
        [[5.5, 10.5], [2.5, 13.5]],
        [[2.5, 13.5], [5.5, 16.5]],
    ],
)];

/// 追従なし: 再生位置の線と、×。
pub(crate) const FOLLOW_OFF: Icon = &[(
    THIN,
    &[
        [[1.0, 2.5], [8.0, 2.5]],
        [[1.0, 2.5], [4.5, 6.0]],
        [[8.0, 2.5], [4.5, 6.0]],
        [[4.5, 6.0], [4.5, 16.0]],
        [[9.5, 7.5], [15.5, 13.5]],
        [[15.5, 7.5], [9.5, 13.5]],
    ],
)];

/// 連続スクロール: 再生位置の線と、右への矢印。
pub(crate) const FOLLOW_SCROLL: Icon = &[(
    THIN,
    &[
        [[1.0, 2.5], [8.0, 2.5]],
        [[1.0, 2.5], [4.5, 6.0]],
        [[8.0, 2.5], [4.5, 6.0]],
        [[4.5, 6.0], [4.5, 16.0]],
        [[7.5, 10.5], [16.5, 10.5]],
        [[13.0, 7.0], [16.5, 10.5]],
        [[16.5, 10.5], [13.0, 14.0]],
    ],
)];

/// ページめくり: 連続の矢印が、右端の壁に当たる。
pub(crate) const FOLLOW_PAGE: Icon = &[(
    THIN,
    &[
        [[1.0, 2.5], [8.0, 2.5]],
        [[1.0, 2.5], [4.5, 6.0]],
        [[8.0, 2.5], [4.5, 6.0]],
        [[4.5, 6.0], [4.5, 16.0]],
        [[7.0, 10.5], [14.0, 10.5]],
        [[10.5, 7.0], [14.0, 10.5]],
        [[14.0, 10.5], [10.5, 14.0]],
        [[16.5, 4.5], [16.5, 16.0]],
    ],
)];

/// 塗りつぶした ▶。`btn` の中央に、同じ `btn` の [`stop_square`] と釣り合う大きさで置く。
/// 文字の ▶ は字形の余白のぶん小さく、左に寄って見えるので使わない。
pub(crate) fn play_triangle(btn: Rect, color: Color, clip_rect: Option<Rect>) -> LineBatch {
    let h = (btn.w.min(btn.h) * 0.66).max(4.0);
    let w = h * 0.87;
    // 三角形の重心は左寄りなので、枠の中央より少し右に置くと中央に見える。
    let (left, cy) = (btn.x + (btn.w - w) * 0.5 + w * 0.08, btn.y + btn.h * 0.5);
    let apex = [left + w, cy];
    // 左の辺から頂点へ 1px 以下の間隔で線を引いて塗る (斜めの辺が線の縁になるので、なめらかに出る)。
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = h.ceil() as u16;
    let segments: Vec<LineSegment> = (0..=n)
        .map(|i| [left, cy + h * (f32::from(i) / f32::from(n) - 0.5)])
        .map(|a| LineSegment { a, b: apex, color })
        .collect();
    LineBatch { segments: segments.into(), line_width_px: 1.0, clip_rect }
}

/// 塗りつぶした ■ の矩形 (`btn` の中央)。
pub(crate) fn stop_square(btn: Rect) -> Rect {
    let s = (btn.w.min(btn.h) * 0.55).max(3.0);
    Rect { x: btn.x + (btn.w - s) * 0.5, y: btn.y + (btn.h - s) * 0.5, w: s, h: s }
}

/// ラベルの代わりに `icon` を中央に描く `toggle_button_at`。
pub(crate) fn toggle_button(
    ui: &mut Ui<'_, AppData>,
    id: impl Hash,
    icon: Icon,
    rect: Rect,
    value: bool,
    style: &ToggleButtonStyle,
    on_toggle: impl FnOnce(bool) -> Edit<AppData>,
) {
    ui.toggle_button_at(id, "", rect, value, style, on_toggle);
    // 文字のラベルと同じ色の決め方 (daw-ui の `draw_toggle_button`)。
    let color = if value {
        style.on_text_color.unwrap_or_else(|| ui.palette().ink_for(style.on_color))
    } else {
        style.text_color
    };
    let origin = [(rect.x + (rect.w - SIZE) * 0.5).round(), (rect.y + (rect.h - SIZE) * 0.5).round()];
    let at = |[x, y]: [f32; 2]| [origin[0] + x, origin[1] + y];
    for &(line_width_px, lines) in icon {
        let segments: Vec<LineSegment> =
            lines.iter().map(|&[a, b]| LineSegment { a: at(a), b: at(b), color }).collect();
        ui.push_lines(LineBatch { segments: segments.into(), line_width_px, clip_rect: None });
    }
}
