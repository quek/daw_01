//! ウィジェット実装。
//! M1: label / button。
//! M2: waveform (波形表示、line strip パイプラインを使う)。
//! M3: fader / knob / checkbox / text_input。

pub mod automation;
pub mod button;
pub mod channel_fader_meter;
pub mod checkbox;
pub mod color_picker;
pub mod drag_in_rect;
pub mod drag_list;
pub mod drag_rect;
pub mod edge_scroll;
pub mod dropdown;
pub mod fader;
pub mod goniometer;
pub(crate) mod groove_modulation;
pub mod heavy;
pub mod knob;
pub mod label;
pub mod level_meter;
pub mod list_view;
pub mod loudness_graph;
pub mod loudness_meter;
pub mod menu;
pub mod needle_meter;
pub mod modal;
pub mod modulator_editor;
pub mod oscilloscope;
pub mod panel;
pub mod playhead;
pub mod reorderable_list;
pub mod resize_handle;
pub mod scroll_area;
pub mod scrubable_number;
pub mod slider;
pub mod spectrum;
pub mod split_view;
pub mod tab_view;
pub mod text_input;
pub mod toggle_button;
pub(crate) mod value_drag;
pub mod waveform;
pub mod xy_point;

use std::any::Any;

use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect, RectCommand};

use crate::ui::Ui;
use crate::widgets::heavy::HeavyCtx;

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// 計器 widget (oscilloscope / spectrum / 相関 / loudness) の共通の枠: 背景と 1px の枠を描き、
    /// 枠の内側の rect を返す。
    pub(crate) fn push_meter_frame(&mut self, rect: Rect, fill: Color, border: Color) -> Rect {
        self.push_rect(RectCommand { rect, fill, border, border_width: 1.0, radius: [2.0; 4], clip_rect: None });
        Rect { x: rect.x + 1.0, y: rect.y + 1.0, w: (rect.w - 2.0).max(1.0), h: (rect.h - 2.0).max(1.0) }
    }
}

/// `Some(range)` かつ `min <= max` のとき clamp、 それ以外 (`None` / 反転 bound / 非有限 bound) は
/// そのまま素通し。 `f64::clamp` は `min > max` や NaN bound で **panic** するため、 caller の
/// range 取り違えで widget を crash させないよう防御する (knob / fader / scrubable_number 共通)。
pub(crate) fn clamp_opt(v: f64, range: Option<(f64, f64)>) -> f64 {
    match range {
        Some((min, max)) if min <= max => v.clamp(min, max),
        _ => v,
    }
}

/// muted な clip / note の塗り色。fill の alpha を落として lane 背景を
/// 透過させ、暗く沈める (REAPER / Ableton 流)。clip rect / note rect 共通で使う。
#[must_use]
pub fn muted_dim_fill(c: Color) -> Color {
    Color { a: c.a * 0.42, ..c }
}

/// muted な矩形に 45°(`╱`) の斜線ハッチを重ねる。線は rect の上下端を
/// 結ぶ平行線群 (`x + y = const`) を `spacing_px` 間隔で生成し、`scissor` で rect 内だけに
/// clip する (x が rect 外に伸びても scissor が切る)。clip / note 共通。
pub fn push_muted_hatch<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    rect: Rect,
    scissor: Rect,
    color: Color,
    spacing_px: f32,
    width_px: f32,
) {
    if rect.w <= 1.0 || rect.h <= 1.0 || spacing_px <= 0.0 {
        return;
    }
    let bottom = rect.y + rect.h;
    let lo = rect.x + rect.y;
    let hi = (rect.x + rect.w) + bottom;
    let mut segments: Vec<LineSegment> = Vec::new();
    let mut k = lo;
    while k <= hi {
        segments.push(LineSegment {
            a: [k - rect.y, rect.y],
            b: [k - bottom, bottom],
            color,
        });
        k += spacing_px;
    }
    if segments.is_empty() {
        return;
    }
    hctx.push_lines(LineBatch {
        segments: segments.into(),
        line_width_px: width_px,
        clip_rect: Some(scissor),
    });
}

/// ウィジェット永続状態の共通インタフェース (`Box<dyn WidgetState>` で保持するため)。
pub trait WidgetState: Any + Send + Sync {
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<T: Any + Send + Sync> WidgetState for T {
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

// button / label はそれぞれ `Ui` への inherent impl を提供する形なので、ここでは re-export 不要。
