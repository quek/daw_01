//! ドラッグ中の現値をカーソルのそばに出すチップ。オートメーションの点 (アレンジのレーン / Automation Editor) と
//! ピアノロールの下段レーンが使う。

use daw_ui_core::Ui;
use daw_ui_renderer::{Rect, RectCommand};

use crate::app::AppData;

const FONT: f32 = 11.0;
const PAD: f32 = 4.0;
const H: f32 = 16.0;
/// カーソルとの横の間隔 (px)。
const GAP: f32 = 10.0;

/// `cursor` の右上に `text` を出す。`area` の右に収まらなければ左上に出し、上へもはみ出さない。
pub(crate) fn draw(ui: &mut Ui<'_, AppData>, id: &'static str, text: &str, cursor: (f32, f32), area: Rect) {
    let (cx, cy) = cursor;
    let w = ui.measure_text(text, FONT) + PAD * 2.0;
    let right = cx + GAP;
    let x = if right + w > area.x + area.w { cx - GAP - w } else { right };
    let chip = Rect { x, y: (cy - 20.0).max(area.y), w, h: H };
    // 読み値は不透明に近いクローム面 (`panel`) のチップに載せる = 背景は
    // パレット自身の面なので、 文字は極性固定インクでなく `text` でよい。
    let p = ui.palette();
    ui.push_rect(RectCommand {
        rect: chip,
        fill: p.panel.with_alpha(0.92),
        border: p.border,
        border_width: 1.0,
        radius: [3.0; 4],
        clip_rect: None,
    });
    ui.label_at(id, text, chip.x + PAD, chip.y + 2.0, FONT, p.text);
}
