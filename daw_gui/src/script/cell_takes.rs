//! セルへの録音 (`docs/plan_session_cell_recording.md`) の script API。

use boa_engine::value::TryFromJs;
use boa_engine::{Context, JsArgs, JsResult, JsString, JsValue};

use super::with_app;
use crate::app::AppEvent;
use crate::event_launcher::{LauncherEvent, LauncherRow};

/// `daw.pressSlot(trackId, sceneIndex)` — セルの場所の記号 (▶ / ■ / ●) を押したのと同じ。
pub(super) fn daw_press_slot(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let row = LauncherRow::Track(u32::try_from_js(args.get_or_undefined(0), ctx)?);
    let scene_index = u32::try_from_js(args.get_or_undefined(1), ctx)? as usize;
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Launcher(LauncherEvent::PressSlot { row, scene_index, immediate: false }));
    });
    Ok(JsValue::undefined())
}

/// `daw.cellTakesJson()` → `[{ track, clip, phase, bars }]`。
pub(super) fn daw_cell_takes_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(|app, _side, _io| {
        let takes = app.cur.recording.cell_takes.iter().map(|t| {
            let view = app.view_of_take(t);
            serde_json::json!({
                "track": t.clip.track_id,
                "clip": t.clip.clip_id,
                "phase": format!("{:?}", view.phase),
                "bars": view.bars,
            })
        });
        serde_json::Value::Array(takes.collect())
    });
    Ok(JsValue::from(JsString::from(json.to_string().as_str())))
}
