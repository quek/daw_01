//! `slider` ウィジェット — 横スライダー (左 = 0、右 = 1)。
//!
//! 欄 (「ラベル左・値右」) の 1 行に収まる高さで使う、縦の [`fader`](crate::widgets::fader) の横版。
//!
//! - 値範囲: `0.0..=1.0`。dB などの目盛りは caller が写像して渡す
//! - つかめるのは rect 全体。つかんだ所からの **相対移動** で、押しただけ (3px までの手ぶれを含む) では値は変わらない
//! - ダブルクリックで既定値、Ctrl で 1/10、Esc で取り消し、変調の深さの編集は knob / fader と同じ
//!   ([`value_drag`](crate::widgets::value_drag))

use std::hash::Hash;

use daw_ui_renderer::{Color, Rect, RectCommand};

use crate::edit::Edit;
use crate::id::WidgetId;
use crate::scenegraph::hash_inputs;
use crate::ui::Ui;
use crate::widgets::groove_modulation::{Groove, draw_groove_modulation};
use crate::widgets::scrubable_number::Modulation;
use crate::widgets::value_drag::{DragAxis, ValueDrag, ValueDragSpec};

const TRACK_H: f32 = 6.0;
const THUMB_W: f32 = 8.0;
const THUMB_H: f32 = 16.0;
/// 動き出すまでの遊び (px)。rect 全体をつかめて短い溝では 1px が大きいので、クリックの手ぶれで動かさない。
const DRAG_SLOP_PX: f32 = 3.0;
/// 目印が溝の上下にはみ出す長さ (px)。
const MARK_OVERHANG: f32 = 3.0;
/// 起点と現在値の差がこれ未満なら塗らない (丸め誤差で中央の片側に欠片を出さない)。
const FILL_DEAD_BAND: f32 = 1e-3;

/// slider の見た目と吸着。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderStyle {
    /// 塗りが伸び始める値 (0..=1)。`0.0` = 左端から、`0.5` = 中央から左右へ。
    pub origin: f32,
    /// 溝に刻む目印の位置 (0..=1)。
    pub mark: Option<f32>,
    /// 既定値に張り付く総移動量 (px、0 = 吸着なし)。
    pub detent_px: f32,
}

impl SliderStyle {
    /// 左端から伸びる (音量など)。
    pub const UNIPOLAR: Self = Self { origin: 0.0, mark: None, detent_px: 0.0 };
    /// 中央から左右へ伸び、中央に目印と吸着がある (パンなど)。
    pub const BIPOLAR: Self = Self { origin: 0.5, mark: Some(0.5), detent_px: 8.0 };
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SliderResponse {
    /// 描画された値 (drag 中はその値、ダブルクリックしたフレームは既定値)。
    pub displayed_value: f32,
    pub hovered: bool,
    /// 値の drag 中 (変調の深さの編集とは排他)。
    pub dragging: bool,
    /// 変調の深さの drag 中。
    pub mod_dragging: bool,
}

/// `rect` に置いた slider の溝 = 値 0..=1 の範囲。同じ目盛りのメーターなどを揃えて並べる caller が引く。
#[must_use]
pub fn slider_track(rect: Rect) -> Rect {
    let inset = (THUMB_W * 0.5).min(rect.w * 0.5);
    let h = TRACK_H.min(rect.h);
    Rect { x: rect.x + inset, y: rect.y + (rect.h - h) * 0.5, w: rect.w - inset * 2.0, h }
}

/// 溝の上の値 `v` の x (範囲外は端、非有限は左端)。
fn x_of(track: Rect, v: f32) -> f32 {
    track.x + track.w * if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// 溝の `a`..`b` (順不同) を占める矩形。
fn span(track: Rect, a: f32, b: f32) -> Rect {
    let (xa, xb) = (x_of(track, a), x_of(track, b));
    Rect { x: xa.min(xb), w: (xa - xb).abs(), ..track }
}

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// 矩形指定で横スライダーを描画 + ドラッグ。値が変わると `on_change(new_value)` を積む。
    ///
    /// `modulation` の値の単位は slider と同じ 0..=1 (knob と同じ契約)。
    #[allow(clippy::too_many_arguments)]
    pub fn slider_at(
        &mut self,
        id: impl Hash,
        rect: Rect,
        value: f32,
        default_value: f32,
        style: &SliderStyle,
        on_change: impl Fn(f32) -> Edit<M>,
        modulation: Option<Modulation<'_, M>>,
    ) -> SliderResponse {
        let wid = WidgetId::ROOT.child((b"slider", &id));
        let track = slider_track(rect);
        let mod_edit = modulation.as_ref().and_then(|m| m.edit.as_ref());
        let spec = ValueDragSpec {
            grabs: self.pointer.pos.is_some_and(|(px, py)| rect.contains(px, py)),
            axis: DragAxis::Right,
            // つまみがポインタと同じだけ動く。
            units_per_px: 1.0 / track.w.max(1.0),
            value: value.clamp(0.0, 1.0),
            default_value: default_value.clamp(0.0, 1.0),
            detent_px: f64::from(style.detent_px),
            slop_px: DRAG_SLOP_PX,
        };
        let drag = self.value_drag(wid, &spec, mod_edit);
        let ValueDrag { displayed_value, displayed_depth, dragging, mod_dragging, .. } = drag;

        let hovered = self.hovers(rect);
        let style = *style;
        let input_hash = hash_inputs((
            b"slider",
            [rect.x, rect.y, rect.w, rect.h, displayed_value, style.origin].map(f32::to_bits),
            style.mark.map(f32::to_bits),
            dragging,
            hovered,
        ));
        self.with_widget_node(wid, input_hash, |ui| draw_slider(ui, rect, displayed_value, &style, dragging || hovered));

        // 変調は毎フレーム動くので、キャッシュする本体の外に重ねる。
        if let Some(m) = &modulation {
            let groove = Groove { track, axis: DragAxis::Right, clip: None };
            draw_groove_modulation(self, &groove, displayed_value, displayed_depth, m.entries, m.live_value, mod_edit.map(|e| e.source_color));
        }
        if let (Some(edit), Some(depth)) = (mod_edit, drag.emit_depth) {
            self.push_edit((edit.on_mod_change)(depth));
        }
        if let Some(v) = drag.emit_value {
            self.push_edit(on_change(v));
        }
        SliderResponse { displayed_value, hovered, dragging, mod_dragging }
    }

    fn push_slider_rect(&mut self, rect: Rect, fill: Color, radius: f32) {
        self.push_rect(RectCommand {
            rect,
            fill,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [radius; 4],
            clip_rect: None,
        });
    }
}

fn draw_slider<M: ?Sized + 'static>(ui: &mut Ui<'_, M>, rect: Rect, value: f32, style: &SliderStyle, active: bool) {
    let p = ui.palette();
    let (groove, border, accent, mark_color) = (p.inset_bg, p.border, p.accent, p.text_dim);
    let thumb_fill = if active { p.handle_active } else { p.handle };
    let track = slider_track(rect);
    ui.push_rect(RectCommand {
        rect: track,
        fill: groove,
        border,
        border_width: 1.0,
        radius: [TRACK_H * 0.5; 4],
        clip_rect: None,
    });
    if (value - style.origin).abs() >= FILL_DEAD_BAND {
        ui.push_slider_rect(span(track, style.origin, value), accent, TRACK_H * 0.5);
    }
    if let Some(m) = style.mark {
        let r = Rect {
            x: (x_of(track, m) - 0.5).round(),
            y: track.y - MARK_OVERHANG,
            w: 1.0,
            h: track.h + MARK_OVERHANG * 2.0,
        };
        ui.push_slider_rect(r, mark_color, 0.0);
    }
    let thumb_h = THUMB_H.min(rect.h);
    ui.push_rect(RectCommand {
        rect: Rect {
            x: x_of(track, value) - THUMB_W * 0.5,
            y: rect.y + (rect.h - thumb_h) * 0.5,
            w: THUMB_W,
            h: thumb_h,
        },
        fill: thumb_fill,
        border: groove,
        border_width: 1.0,
        radius: [2.0; 4],
        clip_rect: None,
    });
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey, PhysicalSize};
    use daw_ui_renderer::Scene;

    use super::*;
    use crate::FrameInput;
    use crate::input::PointerFrame;
    use crate::ui::UiHost;
    use crate::widgets::scrubable_number::ModEdit;

    struct Model {
        value: f32,
        depth: f64,
    }

    /// 溝がちょうど 100px (x = 4..104) になる欄。
    const RECT: Rect = Rect { x: 0.0, y: 0.0, w: 108.0, h: 22.0 };

    struct Bench {
        host: UiHost<Model>,
        model: Model,
        style: SliderStyle,
        armed: bool,
    }

    impl Bench {
        fn new(value: f32, style: SliderStyle) -> Self {
            Self { host: UiHost::no_redraw(), model: Model { value, depth: 0.0 }, style, armed: false }
        }

        fn frame(&mut self, input: FrameInput) -> (SliderResponse, Scene) {
            let mut scene = Scene::new();
            let mut resp = SliderResponse::default();
            let (style, armed) = (self.style, self.armed);
            self.host.frame(&mut self.model, &mut scene, PhysicalSize { width: 200, height: 50 }, input, |m, ui| {
                let on_mod_change = |d: f64| Edit::mutate(move |m: &mut Model| m.depth = d);
                let modulation = armed.then(|| Modulation {
                    entries: &[],
                    live_value: None,
                    edit: Some(ModEdit {
                        source_color: Color::rgb(1.0, 0.0, 0.0),
                        current_depth: m.depth,
                        depth_range: Some((-1.0, 1.0)),
                        depth_sensitivity: None,
                        on_mod_change: &on_mod_change,
                    }),
                });
                resp = ui.slider_at("s", RECT, m.value, 0.5, &style, |v| Edit::mutate(move |m: &mut Model| m.value = v), modulation);
            });
            (resp, scene)
        }

        fn pointer(&mut self, x: f32, pointer: PointerFrame) -> SliderResponse {
            let pointer = PointerFrame { pos: Some((x, 11.0)), ..pointer };
            self.frame(FrameInput { pointer, ..FrameInput::default() }).0
        }

        fn press(&mut self, x: f32) -> SliderResponse {
            self.pointer(x, PointerFrame { primary_just_pressed: true, primary_pressed: true, ..PointerFrame::default() })
        }

        fn hold(&mut self, x: f32) -> SliderResponse {
            self.pointer(x, PointerFrame { primary_pressed: true, ..PointerFrame::default() })
        }

        fn hold_ctrl(&mut self, x: f32) -> SliderResponse {
            let modifiers = Modifiers { ctrl: true, ..Modifiers::default() };
            self.pointer(x, PointerFrame { primary_pressed: true, modifiers, ..PointerFrame::default() })
        }

        fn release(&mut self, x: f32) -> SliderResponse {
            self.pointer(x, PointerFrame { primary_just_released: true, ..PointerFrame::default() })
        }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    /// つまみから離れた所を押しても値は飛ばず、手ぶれでは動かず、遊び (3px) を越えて右へ動かした分だけ増える。
    #[test]
    fn drag_is_relative_and_follows_the_pointer() {
        let mut b = Bench::new(0.2, SliderStyle::UNIPOLAR);
        assert!(b.press(80.0).dragging);
        assert_eq!(b.model.value, 0.2, "押しただけでは変わらない");
        b.hold(83.0);
        assert_eq!(b.model.value, 0.2, "手ぶれでは変わらない");
        b.hold(93.0);
        assert!(near(b.model.value, 0.3), "{}", b.model.value);
        b.hold(-500.0);
        assert_eq!(b.model.value, 0.0, "左端で止まる");
        b.hold(90.0);
        b.release(103.0);
        assert!(near(b.model.value, 0.4), "離したフレームの移動も効く: {}", b.model.value);
        assert!(!b.hold(20.0).dragging, "離した後は動かない");
        assert!(near(b.model.value, 0.4));
    }

    #[test]
    fn ctrl_is_ten_times_finer_and_toggling_it_does_not_jump() {
        let mut b = Bench::new(0.2, SliderStyle::UNIPOLAR);
        b.press(20.0);
        b.hold(43.0);
        assert!(near(b.model.value, 0.4));
        b.hold_ctrl(43.0);
        assert!(near(b.model.value, 0.4), "Ctrl を押した所で跳ねない");
        b.hold_ctrl(63.0);
        assert!(near(b.model.value, 0.42), "{}", b.model.value);
    }

    #[test]
    fn double_click_resets_and_escape_restores() {
        let mut b = Bench::new(0.2, SliderStyle::UNIPOLAR);
        b.press(20.0);
        b.release(20.0);
        b.press(20.0);
        b.release(20.0);
        assert_eq!(b.model.value, 0.5);

        let mut b = Bench::new(0.2, SliderStyle::UNIPOLAR);
        b.press(20.0);
        b.hold(73.0);
        assert!(near(b.model.value, 0.7));
        let esc =
            KeyEvent { state: ElementState::Pressed, text: None, physical_key: PhysicalKey::Escape, repeat: false };
        let pointer = PointerFrame { pos: Some((73.0, 11.0)), primary_pressed: true, ..PointerFrame::default() };
        b.frame(FrameInput { pointer, keyboard: vec![esc], ..FrameInput::default() });
        assert_eq!(b.model.value, 0.2, "Esc で押す前の値へ戻る");
        b.hold(90.0);
        assert_eq!(b.model.value, 0.2, "取り消した後の移動は効かない");
    }

    /// 中央起点は既定値で張り付き、塗りは中央から値の側へだけ伸びる。
    #[test]
    fn bipolar_sticks_to_the_center_and_fills_from_it() {
        let mut b = Bench::new(0.4, SliderStyle::BIPOLAR);
        b.press(50.0);
        b.hold(65.0);
        assert_eq!(b.model.value, 0.5, "中央で止まる");
        b.hold(81.0);
        assert!(near(b.model.value, 0.6), "{}", b.model.value);
        b.release(81.0);

        let accent = crate::theme::Palette::dark().accent;
        let fills = |b: &mut Bench| -> Vec<Rect> {
            b.frame(FrameInput::default()).1.iter_rects().filter(|r| r.fill == accent).map(|r| r.rect).collect()
        };
        let right = fills(&mut b);
        assert!(right.len() == 1 && near(right[0].x, 54.0) && (right[0].w - 10.0).abs() < 0.01, "{right:?}");
        b.model.value = 0.5;
        assert!(fills(&mut b).is_empty(), "中央では塗らない");
    }

    /// 変調の割り当て待ちの間は、値ではなく深さが動く。
    #[test]
    fn armed_drag_moves_the_depth_not_the_value() {
        let mut b = Bench::new(0.2, SliderStyle::UNIPOLAR);
        b.armed = true;
        b.press(20.0);
        let r = b.hold(50.0);
        assert!(r.mod_dragging && !r.dragging);
        b.release(50.0);
        assert!((b.model.depth - 0.3).abs() < 1e-4, "{}", b.model.depth);
        assert_eq!(b.model.value, 0.2);
    }

    /// 描かれていない間に離されたら、次に描かれたときポインタに付いてこない。
    #[test]
    fn a_release_missed_while_hidden_ends_the_drag() {
        let mut b = Bench::new(0.2, SliderStyle::UNIPOLAR);
        b.press(20.0);
        b.hold(43.0);
        assert!(near(b.model.value, 0.4));
        let idle = |x: f32| PointerFrame { pos: Some((x, 11.0)), ..PointerFrame::default() };
        assert!(!b.pointer(90.0, idle(90.0)).dragging);
        assert!(near(b.model.value, 0.4), "{}", b.model.value);
    }

    /// 入力値がレーンで動いていても、動かさずに離したら何も書かず、動かしたら離した位置の値を書く。
    #[test]
    fn a_moving_input_value_is_never_written_back() {
        let mut b = Bench::new(0.2, SliderStyle::UNIPOLAR);
        let edits = std::cell::RefCell::new(Vec::new());
        let mut frame = |value: f32, pointer: PointerFrame| {
            let input = FrameInput { pointer, ..FrameInput::default() };
            b.host.frame(&mut b.model, &mut Scene::new(), PhysicalSize { width: 200, height: 50 }, input, |_, ui| {
                ui.slider_at("s", RECT, value, 0.5, &SliderStyle::UNIPOLAR, |v| {
                    edits.borrow_mut().push(v);
                    Edit::mutate(|_: &mut Model| {})
                }, None);
            });
        };
        let press = |x: f32| PointerFrame { pos: Some((x, 11.0)), primary_just_pressed: true, primary_pressed: true, ..PointerFrame::default() };
        let hold = |x: f32| PointerFrame { pos: Some((x, 11.0)), primary_pressed: true, ..PointerFrame::default() };
        let release = |x: f32| PointerFrame { pos: Some((x, 11.0)), primary_just_released: true, ..PointerFrame::default() };
        frame(0.2, press(20.0));
        frame(0.6, hold(20.0));
        frame(0.7, release(20.0));
        assert!(edits.borrow().is_empty(), "{:?}", edits.borrow());
        frame(0.2, press(60.0));
        frame(0.6, hold(73.0));
        frame(0.7, release(73.0));
        assert!(near(*edits.borrow().last().expect("書く"), 0.3), "{:?}", edits.borrow());
    }

    /// 上に開いた popup の中の press は、下の slider がつかまない。
    #[test]
    fn a_press_inside_an_open_popup_does_not_grab() {
        let mut host = UiHost::<Model>::no_redraw();
        let mut model = Model { value: 0.2, depth: 0.0 };
        let (mut dragging, mut opened) = (true, false);
        for pointer in [
            PointerFrame::default(),
            PointerFrame { pos: Some((20.0, 11.0)), primary_just_pressed: true, primary_pressed: true, ..PointerFrame::default() },
        ] {
            let input = FrameInput { pointer, ..FrameInput::default() };
            host.frame(&mut model, &mut Scene::new(), PhysicalSize { width: 200, height: 50 }, input, |m, ui| {
                let slider = ui.slider_at("s", RECT, m.value, 0.5, &SliderStyle::UNIPOLAR, |_| Edit::mutate(|_: &mut Model| {}), None);
                dragging = slider.dragging;
                if !std::mem::replace(&mut opened, true) {
                    ui.open_popup("menu", RECT, true);
                }
                ui.popup_layer("menu", |_| {});
            });
        }
        assert!(!dragging);
    }
}
