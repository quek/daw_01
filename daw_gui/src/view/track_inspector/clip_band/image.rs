//! 画像クリップの帯の欄 (旧「Image Event」、`docs/plan_image_overlay.md` §4 P4 / `docs/plan_image_automation.md`)。
//!
//! 位置 / 大きさ / 不透明度 / 回転 (自動化の「A」つき)、フェード、反転。値は選んでいる画像クリップ全部の、
//! 窓に見えている最初のひと続きを畳んだもの (割れていれば「—」/ 空 / 消灯)。編集は選んでいるクリップ全部へ
//! 送る。ミュートは帯の先頭の「再生」の行 (`mod.rs`)。

use daw_ui_core::{Edit, ScrubableNumberFormat, ScrubableNumberStyle, Ui};

use common::model::{AutomationTarget, EventFade, ImageBuiltinParam, ImageEvent};

use super::super::form;
use super::super::layout::FORM_ROW_PITCH;
use super::super::{scrub_style, toggle_audio_style, vocab};
use super::ClipFields;
use crate::event::ImageAxis;
use crate::app::{AppData, AppEvent, ClipKey, DiscreteClipEdit, InspectorScrubField};
use crate::handler::inspector_selection::{ShownRun, fold_eq, fold_num};
use crate::state::inspector_view::ClipBandKind;

/// 位置・大きさ・不透明度・回転の 6 欄 (上から この順)。
const PIP_FIELDS: [ImageBuiltinParam; 6] = [
    ImageBuiltinParam::X,
    ImageBuiltinParam::Y,
    ImageBuiltinParam::W,
    ImageBuiltinParam::H,
    ImageBuiltinParam::Opacity,
    ImageBuiltinParam::Rotation,
];

fn pip_label(p: ImageBuiltinParam) -> &'static str {
    match p {
        ImageBuiltinParam::X => vocab::FIELD_X,
        ImageBuiltinParam::Y => vocab::FIELD_Y,
        ImageBuiltinParam::W => vocab::FIELD_W,
        ImageBuiltinParam::H => vocab::FIELD_H,
        ImageBuiltinParam::Opacity => vocab::FIELD_OPACITY,
        ImageBuiltinParam::Rotation => vocab::FIELD_ROTATION,
    }
}

/// 表示の値 (回転は度、model は radians)。
fn pip_value(e: &ImageEvent, p: ImageBuiltinParam) -> f64 {
    f64::from(match p {
        ImageBuiltinParam::X => e.x,
        ImageBuiltinParam::Y => e.y,
        ImageBuiltinParam::W => e.w,
        ImageBuiltinParam::H => e.h,
        ImageBuiltinParam::Opacity => e.opacity,
        ImageBuiltinParam::Rotation => e.rotation_radians.to_degrees(),
    })
}

/// 編集 (回転は度 → radians、handler が -π..π に wrap)。`locked` なら幅と高さは縦横比を保って一緒に変わる。
fn pip_event(p: ImageBuiltinParam, target: ClipKey, v: f64, locked: bool) -> AppEvent {
    let value = v as f32;
    match p {
        ImageBuiltinParam::W if locked => AppEvent::ScaleClipImage { target, axis: ImageAxis::Width, value },
        ImageBuiltinParam::H if locked => AppEvent::ScaleClipImage { target, axis: ImageAxis::Height, value },
        ImageBuiltinParam::X => AppEvent::SetClipImageX { target, value },
        ImageBuiltinParam::Y => AppEvent::SetClipImageY { target, value },
        ImageBuiltinParam::W => AppEvent::SetClipImageW { target, value },
        ImageBuiltinParam::H => AppEvent::SetClipImageH { target, value },
        ImageBuiltinParam::Opacity => AppEvent::SetClipImageOpacity { target, value },
        ImageBuiltinParam::Rotation => AppEvent::SetClipImageRotation { target, value: value.to_radians() },
    }
}

/// 位置 / 大きさ / 不透明度 / 回転、フェード、反転。`runs` = 選んでいる画像クリップ全部のひと続き
/// ([`AppData::selected_image_runs`]、空なら何も描かない)。
pub(super) fn draw_image_fields(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    f: &ClipFields<'_, '_>,
    runs: &[ShownRun<'_, ImageEvent>],
    mut y: f32,
) -> f32 {
    let Some((first, _)) = runs.first() else {
        return y;
    };
    let c = &f.c;
    // 0..1 の欄 (位置 / 大きさ / 不透明度) は細かい送り。回転は度 (range は modulation の色帯用、handler は wrap)。
    let unit = ScrubableNumberStyle { sensitivity: 0.004, range: Some((0.0, 1.0)), ..scrub_style(&app.theme) };
    let degrees = ScrubableNumberStyle { sensitivity: 1.0, range: Some((-180.0, 180.0)), ..scrub_style(&app.theme) };
    let locked = app.ui_prefs.aspect_locked;
    let opacity_default = f64::from(ImageEvent::default().opacity);
    for p in PIP_FIELDS {
        let (style, fmt, default) = match p {
            ImageBuiltinParam::Rotation => (&degrees, ScrubableNumberFormat::Decimal(1), 0.0),
            // dblclick で戻す値: 大きさは今の値 (0 に潰さない、縦横比を保つ)、不透明度は新しい画像と同じ既定値。
            ImageBuiltinParam::W => (&unit, ScrubableNumberFormat::Decimal(3), f64::from(first.w)),
            ImageBuiltinParam::H => (&unit, ScrubableNumberFormat::Decimal(3), f64::from(first.h)),
            ImageBuiltinParam::Opacity => (&unit, ScrubableNumberFormat::Decimal(3), opacity_default),
            _ => (&unit, ScrubableNumberFormat::Decimal(3), 0.0),
        };
        let row_y = y;
        y = form::scrub_row(
            ui,
            app,
            c,
            row_y,
            pip_id(p),
            pip_label(p),
            fold_num(runs.iter().map(|(e, _)| pip_value(e, p))),
            default,
            fmt,
            style,
            InspectorScrubField::Image(p),
            f.mod_owner(),
            move |t, v| pip_event(p, t, v, locked),
        );
        // 「A」: この欄のレーンを足す / 外す (`docs/plan_image_automation.md` §4.1)。
        let on = f.automated(&AutomationTarget::ImageBuiltin(p));
        form::auto_toggle(ui, app, (pip_id(p), "automate"), c, row_y, on, move |_| {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(if on {
                    AppEvent::RemoveImageAutomationLane { field: p }
                } else {
                    AppEvent::AddImageAutomationLane { field: p }
                });
            })
        });
        if p == ImageBuiltinParam::H {
            y = form::aspect_row(ui, app, "inspector_image", c, y, || form::broadcast(DiscreteClipEdit::ImageNativeAspect));
        }
    }

    let fades: Vec<EventFade> = runs.iter().map(|(_, fade)| *fade).collect();
    y = form::fade_rows(ui, app, c, y, ClipBandKind::Image, &fades, f.mod_owner());

    // ---- 反転 (r.md #98): [左右] [上下]。全部が反転なら点灯、割れていれば消灯で、押すと全部を点灯の反対に揃える ----
    form::label(ui, app, "inspector_image_flip_label", vocab::FIELD_FLIP, c, y);
    let style = toggle_audio_style(&app.theme);
    let flip_h = fold_eq(runs.iter().map(|(e, _)| e.flip_h)) == Some(true);
    let flip_v = fold_eq(runs.iter().map(|(e, _)| e.flip_v)) == Some(true);
    ui.toggle_button_at("inspector_image_flip_h", vocab::TOGGLE_FLIP_H, c.value_part(y, 2, 0), flip_h, &style, move |_| {
        form::broadcast(DiscreteClipEdit::ImageFlipH(!flip_h))
    });
    ui.toggle_button_at("inspector_image_flip_v", vocab::TOGGLE_FLIP_V, c.value_part(y, 2, 1), flip_v, &style, move |_| {
        form::broadcast(DiscreteClipEdit::ImageFlipV(!flip_v))
    });
    y + FORM_ROW_PITCH
}

fn pip_id(p: ImageBuiltinParam) -> &'static str {
    match p {
        ImageBuiltinParam::X => "inspector_image_x",
        ImageBuiltinParam::Y => "inspector_image_y",
        ImageBuiltinParam::W => "inspector_image_w",
        ImageBuiltinParam::H => "inspector_image_h",
        ImageBuiltinParam::Opacity => "inspector_image_opacity",
        ImageBuiltinParam::Rotation => "inspector_image_rotation",
    }
}
