//! 本体の中に出しているエディタの位置と倍率の数値欄。Par ではなく、出している間だけ行の直下に出る。

use super::super::*;
use super::PanelCtx;
use crate::handler::device_window::SCALE_RANGE;

const ROWS: f32 = 2.0;

/// この行の直下に出す高さ (出していなければ 0)。
pub(in crate::view::track_inspector) fn height(app: &AppData, device_id: u64) -> f32 {
    if app.device_window_open(device_id) && app.editor_panel(device_id).is_some() {
        ROWS * layout::FORM_ROW_PITCH + layout::PAR_PAD * 2.0
    } else {
        0.0
    }
}

pub(in crate::view::track_inspector) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, ctx: PanelCtx) {
    let device_id = ctx.device_id;
    let Some(window) = app.shown_device_windows().find(|w| w.device_id == device_id) else { return };
    let (screen_w, screen_h) = app.ui_ephemeral.screen_size;
    let screen = Rect { x: 0.0, y: 0.0, w: screen_w, h: screen_h };
    let at = crate::view::device_windows::window_rect(app, window, screen);
    let c = ctx.cols();
    let mut y = ctx.y + layout::PAR_PAD;
    let style = |sensitivity, range| ScrubableNumberStyle { sensitivity, range, ..scrub_style(&app.theme) };

    form::label(ui, app, (device_id, "editor_pos"), vocab::FIELD_EDITOR_POS, &c, y);
    for (i, value) in [at.x, at.y].into_iter().enumerate() {
        ui.scrubable_number_at(
            (device_id, i, "editor_pos_scrub"),
            c.value_part(y, 2, i),
            value.into(),
            value.into(),
            ScrubableNumberFormat::Decimal(0),
            &style(1.0, None),
            move |v| {
                let mut to = at;
                *(if i == 0 { &mut to.x } else { &mut to.y }) = v as f32;
                Edit::mutate(move |app: &mut AppData| app.move_device_window(device_id, to))
            },
            None,
            None,
        );
    }
    y += layout::FORM_ROW_PITCH;

    form::label(ui, app, (device_id, "editor_scale"), vocab::FIELD_EDITOR_SCALE, &c, y);
    ui.scrubable_number_at(
        (device_id, "editor_scale_scrub"),
        c.value(y),
        f64::from(window.scale) * 100.0,
        100.0,
        ScrubableNumberFormat::Decimal(0),
        &style(0.5, Some((f64::from(SCALE_RANGE.0) * 100.0, f64::from(SCALE_RANGE.1) * 100.0))),
        move |v| {
            Edit::mutate(move |app: &mut AppData| {
                app.move_device_window(device_id, at);
                app.scale_device_window(device_id, v as f32 / 100.0);
            })
        },
        None,
        None,
    );
}
