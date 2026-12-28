//! 画像クリップの帯の欄 (旧「Image Event」、`docs/plan_image_overlay.md` §4 P4 / `docs/plan_image_automation.md`)。
//!
//! 位置 / 大きさ / 不透明度 / 回転 (自動化の「A」つき)、フェード、反転。値は選んでいる画像クリップ全部の、
//! 窓に見えている最初のひと続きを畳んだもの (割れていれば「—」/ 空 / 消灯)。編集は選んでいるクリップ全部へ
//! 送る。ミュートは帯の先頭の「再生」の行 (`mod.rs`)。

use daw_ui_core::{ScrubableNumberStyle, Ui};

use common::model::{AutomationTarget, EventFade, ImageBuiltinParam, ImageEvent};

use super::super::form;
use super::super::layout::FORM_ROW_PITCH;
use super::super::{scrub_style, toggle_audio_style, vocab};
use super::ClipFields;
use crate::automation_value::automation_value_display;
use crate::event::ImageAxis;
use crate::app::{AppData, AppEvent, ClipKey, DiscreteClipEdit, InspectorScrubField};
use crate::handler::inspector_selection::{ShownRun, fold_eq, fold_num};
use crate::state::inspector_view::ClipBandKind;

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

/// 編集 (`value` は model の単位)。`locked` なら幅と高さは縦横比を保って一緒に変わる。
fn pip_event(param: ImageBuiltinParam, target: ClipKey, value: f32, locked: bool) -> AppEvent {
    match param {
        ImageBuiltinParam::W if locked => AppEvent::ScaleClipImage { target, axis: ImageAxis::Width, value },
        ImageBuiltinParam::H if locked => AppEvent::ScaleClipImage { target, axis: ImageAxis::Height, value },
        _ => AppEvent::SetClipImageParam { target, param, value },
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
    let locked = app.ui_prefs.aspect_locked;
    for p in ImageBuiltinParam::ALL {
        let display = automation_value_display(&AutomationTarget::ImageBuiltin(p), None);
        let shown = |e: &ImageEvent| (display.to_display)(f64::from(e.param(p)));
        // 割合の欄は細かく送る。
        let sensitivity = if p == ImageBuiltinParam::Rotation { 1.0 } else { 0.004 };
        let style = ScrubableNumberStyle { sensitivity, range: Some(display.range), ..scrub_style(&app.theme) };
        let default = match p {
            // dblclick で戻す値: 大きさは今の値 (0 に潰さない、縦横比を保つ)、ほかは新しい画像と同じ既定値。
            ImageBuiltinParam::W | ImageBuiltinParam::H => shown(first),
            _ => shown(&ImageEvent::default()),
        };
        let row_y = y;
        y = form::scrub_row(
            ui,
            app,
            c,
            row_y,
            pip_id(p),
            pip_label(p),
            fold_num(runs.iter().map(|(e, _)| shown(e))),
            default,
            display.format,
            &style,
            InspectorScrubField::Image(p),
            f.mod_owner(),
            move |t, v| pip_event(p, t, (display.from_display)(v) as f32, locked),
        );
        // 「A」: この欄のレーンを足す / 外す (`docs/plan_image_automation.md` §4.1)。
        form::auto_toggle(ui, app, (pip_id(p), "automate"), c, row_y, f.mod_owner(), AutomationTarget::ImageBuiltin(p));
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
