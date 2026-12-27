//! 溝を持つつまみ (縦 fader / 横 slider) の変調の重ね描き: 源ごとの色帯・編集中の深さ・base の印・今の値の印。
//!
//! 値は動くので、つまみ本体のキャッシュの **外** で毎フレーム呼ぶ。中身が空なら何も描かない。

use daw_ui_renderer::{Color, Rect, RectCommand};

use crate::ui::Ui;
use crate::widgets::scrubable_number::ModEntry;
use crate::widgets::value_drag::DragAxis;

/// 値 0..=1 が占める溝。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Groove {
    pub track: Rect,
    pub axis: DragAxis,
    pub clip: Option<Rect>,
}

impl Groove {
    /// 値 `v` の、溝に沿った座標 (範囲外は端、非有限は 0 の端)。
    fn along(&self, v: f32) -> f32 {
        let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        match self.axis {
            DragAxis::Up => self.track.y + self.track.h * (1.0 - v),
            DragAxis::Right => self.track.x + self.track.w * v,
        }
    }

    /// 溝に沿って `from` から長さ `len`、溝の幅方向に `offset` から `width` を占める矩形。
    fn cell(&self, from: f32, len: f32, offset: f32, width: f32) -> Rect {
        match self.axis {
            DragAxis::Up => Rect { x: self.track.x + offset, y: from, w: width, h: len },
            DragAxis::Right => Rect { x: from, y: self.track.y + offset, w: len, h: width },
        }
    }

    /// 値 `a`..`b` (順不同) の帯。幅がゼロでも 1px は出す。
    fn band(&self, a: f32, b: f32, offset: f32, width: f32) -> Rect {
        let (pa, pb) = (self.along(a), self.along(b));
        self.cell(pa.min(pb), (pa - pb).abs().max(1.0), offset, width)
    }

    fn width(&self) -> f32 {
        match self.axis {
            DragAxis::Up => self.track.w,
            DragAxis::Right => self.track.h,
        }
    }
}

/// `edit_color` = 変調の割り当て待ちの源の色 (溝を囲い、編集中の深さを帯で見せる)。
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn draw_groove_modulation<M: ?Sized + 'static>(
    ui: &mut Ui<'_, M>,
    groove: &Groove,
    base: f32,
    edit_depth: f64,
    entries: &[ModEntry],
    live_value: Option<f64>,
    edit_color: Option<Color>,
) {
    let p = ui.palette();
    let (base_marker, live_color) = (p.modulation_base_marker, p.modulation_live);
    let (track, width, clip_rect) = (groove.track, groove.width(), groove.clip);
    if let Some(border) = edit_color {
        ui.push_rect(RectCommand {
            rect: Rect { x: track.x - 1.5, y: track.y - 1.5, w: track.w + 3.0, h: track.h + 3.0 },
            fill: Color::TRANSPARENT,
            border,
            border_width: 1.5,
            radius: [2.0; 4],
            clip_rect,
        });
    }
    let mut fill = |rect: Rect, fill: Color| {
        ui.push_rect(RectCommand {
            rect,
            fill,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [0.0; 4],
            clip_rect,
        });
    };
    // 複数の源は溝の幅を等分する。
    let band_w = (width / entries.len().max(1) as f32).max(1.0);
    for (i, e) in entries.iter().enumerate() {
        fill(groove.band(base, base + e.depth as f32, band_w * i as f32, band_w), e.color.with_alpha(0.92));
    }
    if let Some(c) = edit_color {
        fill(groove.band(base, base + edit_depth as f32, 0.0, width), c.with_alpha(0.88));
    }
    if !entries.is_empty() || live_value.is_some() || edit_color.is_some() {
        fill(groove.cell(groove.along(base) - 0.5, 1.0, -2.0, width + 4.0), base_marker);
    }
    if let Some(v) = live_value {
        fill(groove.cell(groove.along(v as f32) - 1.0, 2.0, -3.0, width + 6.0), live_color);
    }
}
