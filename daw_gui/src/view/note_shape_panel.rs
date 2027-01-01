//! ストラム / ヒューマナイズの小さなパネル (ピアノロールの Strum / Humanize ボタンの真下)。動かすとノートがその場で動き、
//! 外のクリックか Esc で閉じる (閉じれば確定)。`open_overlay` なので、開いたまま再生して聴ける。

use daw_ui_core::SliderStyle;
use daw_ui_core::popup::popup_rect_below_or_above;
use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::handler::note_shape::NoteShapeEvent;
use crate::note_shape::NoteShape;
use crate::widgets::piano_roll::snap_toggle_style;

const OVERLAY_ID: &str = "note_shape_panel";
const W: f32 = 300.0;
const PAD: f32 = 10.0;
const ROW_H: f32 = 22.0;
const ROW_GAP: f32 = 6.0;
const LABEL_W: f32 = 74.0;
const VALUE_W: f32 = 52.0;
const FONT: f32 = 12.0;

fn send(ev: NoteShapeEvent) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::NoteShape(ev)))
}

/// root が毎フレーム呼ぶ (ピアノロールを隠しても、開いたままの overlay を残さない)。
pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let Some(session) = app.note_shape_session() else {
        if ui.is_overlay_open(OVERLAY_ID) {
            ui.close_overlay(OVERLAY_ID);
        }
        if app.cur.peph.note_shape.is_some() {
            ui.push_edit(send(NoteShapeEvent::Close));
        }
        return;
    };
    let (shape, rows) = match session.shape {
        s @ NoteShape::Strum { .. } => (s, 2.0),
        s @ NoteShape::Humanize { .. } => (s, 3.0),
    };
    let rect = popup_rect_below_or_above(session.anchor, W, PAD * 2.0 + rows * (ROW_H + ROW_GAP) - ROW_GAP, ui.screen());
    if !ui.is_overlay_open(OVERLAY_ID) {
        ui.open_overlay(OVERLAY_ID);
    }
    ui.update_popup_anchor(("overlay", OVERLAY_ID), rect);
    ui.popup_layer(("overlay", OVERLAY_ID), |ui| {
        let p = &app.theme.core;
        ui.panel_with_border("note_shape_bg", rect, p.panel_raised, p.border, 1.0, 6.0);
        let row = |i: f32| Rect { x: rect.x + PAD, y: rect.y + PAD + i * (ROW_H + ROW_GAP), w: W - PAD * 2.0, h: ROW_H };
        match shape {
            NoteShape::Strum { step_ms, from_top } => {
                let set = move |step_ms| NoteShape::Strum { step_ms, from_top };
                amount(app, ui, row(0.0), "1 音ごと", (step_ms, NoteShape::MAX_STRUM_MS), &format!("{step_ms} ms"), set);
                let at = row(1.0);
                label(app, ui, at, "向き");
                let w = (at.w - LABEL_W - ROW_GAP) * 0.5;
                let style = snap_toggle_style(p);
                for (i, (text, top)) in [("下の音から", false), ("上の音から", true)].into_iter().enumerate() {
                    #[allow(clippy::cast_precision_loss)]
                    let b = Rect { x: at.x + LABEL_W + i as f32 * (w + ROW_GAP), w, ..at };
                    ui.toggle_button_at(("note_shape_dir", top), text, b, from_top == top, &style, move |_| {
                        send(NoteShapeEvent::Set(NoteShape::Strum { step_ms, from_top: top }))
                    });
                }
            }
            NoteShape::Humanize { timing_ms, velocity, seed } => {
                let set = move |timing_ms| NoteShape::Humanize { timing_ms, velocity, seed };
                amount(app, ui, row(0.0), "タイミング", (timing_ms, NoteShape::MAX_TIMING_MS), &format!("±{timing_ms} ms"), set);
                #[allow(clippy::cast_possible_truncation)]
                let set = move |v: u32| NoteShape::Humanize { timing_ms, velocity: v as u8, seed };
                let range = (u32::from(velocity), u32::from(NoteShape::MAX_VELOCITY));
                amount(app, ui, row(1.0), "強さ", range, &format!("±{velocity}"), set);
                let at = row(2.0);
                let again = Rect { x: at.x + LABEL_W, w: 90.0, ..at };
                ui.button_at("note_shape_again", "振り直す", again, || {
                    let seed = common::model::fresh_nonzero_id();
                    send(NoteShapeEvent::Set(NoteShape::Humanize { timing_ms, velocity, seed }))
                });
            }
        }
    });
    // Esc は root の Esc の連鎖が譲ってくれる (`chord_popup` と同じ)。
    if ui.take_shortcut("escape") {
        ui.close_overlay(OVERLAY_ID);
    }
    if !ui.is_overlay_open(OVERLAY_ID) {
        ui.push_edit(send(NoteShapeEvent::Close));
    }
}

fn label(app: &AppData, ui: &mut Ui<'_, AppData>, row: Rect, text: &str) {
    ui.label_at(("note_shape_label", text), text, row.x, row.y + (ROW_H - FONT) * 0.5 - 1.0, FONT, app.theme.core.text);
}

/// 名前・横スライダー・値の 1 行。`range` = `(いまの値, 最大)`、`set` = 値 → 掛け方。
fn amount(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    row: Rect,
    name: &'static str,
    range: (u32, u32),
    value: &str,
    set: impl Fn(u32) -> NoteShape,
) {
    label(app, ui, row, name);
    #[allow(clippy::cast_precision_loss)]
    let (now, max) = (range.0 as f32, range.1 as f32);
    let slider = Rect { x: row.x + LABEL_W, w: row.w - LABEL_W - VALUE_W - ROW_GAP, ..row };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let change = |v: f32| send(NoteShapeEvent::Set(set((v * max).round() as u32)));
    ui.slider_at(("note_shape", name), slider, now / max, 0.0, &SliderStyle::UNIPOLAR, change, None);
    let y = row.y + (ROW_H - FONT) * 0.5 - 1.0;
    ui.label_at(("note_shape_value", name), value, row.x + row.w - VALUE_W, y, FONT, app.theme.core.text);
}
