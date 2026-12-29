//! 固まった・外れたプラグインの script API (`daw.appReloadDevice` / `pluginTroubleJson`)。

use boa_engine::value::TryFromJs;
use boa_engine::{Context, JsArgs, JsResult, JsString, JsValue};

use super::host::device_id_at_app;
use super::{js_native, with_app};
use crate::event::AppEvent;
use crate::event_device::DeviceEvent;

/// `daw.appReloadDevice(trackId, deviceIndex)` — インスペクタの行の「再読込」。
pub(super) fn daw_app_reload_device(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let track_id = u32::try_from_js(args.get_or_undefined(0), ctx)?;
    let index = u32::try_from_js(args.get_or_undefined(1), ctx)?;
    let found = with_app(move |app, _side, _io| {
        let device_id = device_id_at_app(app, track_id, index)?;
        app.handle_event(AppEvent::Device(DeviceEvent::ReloadDevice { device_id }));
        Some(())
    });
    found.ok_or_else(|| js_native(format!("appReloadDevice: no device {index} on track {track_id}")))?;
    Ok(JsValue::undefined())
}

/// `daw.pluginTroubleJson()` → `{ status, plugins: [{ id, trouble, loaded }] }` (信号順。`trouble` = 行に出す理由か `null`)。
pub(super) fn daw_plugin_trouble_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(|app, _side, _io| {
        let plugins: Vec<_> = app.cur.song_doc.song().all_plugins().map(|p| {
            serde_json::json!({ "id": p.plugin_id, "trouble": app.plugin_trouble(p), "loaded": app.cur.pipc.loaded_devices.contains_key(&p.id) })
        }).collect();
        serde_json::json!({ "status": app.ui_ephemeral.status_message, "plugins": plugins }).to_string()
    });
    Ok(JsString::from(json.as_str()).into())
}
