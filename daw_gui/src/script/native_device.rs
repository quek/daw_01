//! r.md #129: 内蔵 device (`Device::Native`) と master Limiter の script API
//! (`docs/plan_rack_native_devices.md` §10.19)。
//!
//! 編集は GUI と同じ `DeviceEvent` を `AppData::handle_event` に通す (自動 ON / 値 IPC / undo は
//! handler の唯一の口が持つ)。LoadSong は `daw.*` の呼び出しを抜けたところで送られる
//! (`script::register_daw_globals` の frame 境界)。GR と master の出力は engine が publish する
//! テレメトリ面 (GUI のポーラと同じ面) を直接読む。

use std::time::{Duration, Instant};

use boa_engine::value::TryFromJs;
use boa_engine::{Context, JsArgs, JsResult, JsString, JsValue};
use common::model::{CompMode, EqBand, NativeParamId, for_each_native};
use serde_json::Value;

use super::{arg_to_string, js_native, with_app, with_host};
use crate::app::AppEvent;
use crate::event_device::DeviceEvent;
use crate::event_native::NativeEdit;

/// `daw.nativeDevices(trackId)` → `[{id, kind, builtin, ordinal, bypassed, index}]` の JSON 文字列
/// (`trackId == MASTER_TRACK_ID` は master_fx_chain)。並びは信号順。
///
/// `index` はその device を含む **最上位の** device の位置 (Parallel の中の native は、それを包む
/// Parallel の位置)。`kind` は `"Comp" | "Eq" | "BusComp" | "ToneEq"`。
pub(super) fn daw_native_devices(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let track_id = u32::try_from_js(args.get_or_undefined(0), ctx)?;
    let json = with_app(move |app, _side, _io| {
        let devices = app.cur.song_doc.song().fx_chain_by_track_id(track_id).unwrap_or(&[]);
        let mut rows: Vec<Value> = Vec::new();
        for (index, top) in devices.iter().enumerate() {
            for_each_native(std::slice::from_ref(top), &mut |n| {
                rows.push(serde_json::json!({
                    "id": n.id,
                    "kind": n.kind(),
                    "builtin": n.builtin,
                    "ordinal": n.ordinal,
                    "bypassed": n.bypassed,
                    "index": index,
                }));
            });
        }
        serde_json::to_string(&rows)
    })
    .map_err(|e| js_native(format!("nativeDevices: serialize: {e}")))?;
    Ok(JsString::from(json.as_str()).into())
}

/// `daw.nativeEdit(deviceId, editJson)` → `DeviceEvent::NativeEdit`。`editJson` は `NativeEdit` の
/// externally tagged 形:
///
/// - `{"Params": [[{"Comp": "Threshold"}, -30], [{"Eq": {"band": "Hmf", "param": "Gain"}}, 6]]}`
/// - `{"EqBandOn": {"band": "Hp", "on": true}}` / `{"EqBell": {"band": "Lf", "bell": true}}`
/// - `{"CompMode": "Leveler"}`
///
/// 住所 (`NativeParamId`) / バンド / モードの綴りは保存形 (serde) と同じ。
pub(super) fn daw_native_edit(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let device_id = u64::try_from_js(args.get_or_undefined(0), ctx)?;
    let json = arg_to_string(args, 1, ctx)?;
    let value: Value = serde_json::from_str(&json).map_err(|e| js_native(format!("nativeEdit: parse: {e}")))?;
    let edit = parse_native_edit(&value).map_err(|e| js_native(format!("nativeEdit: {e}")))?;
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Device(DeviceEvent::NativeEdit { device_id, edit }));
    });
    Ok(JsValue::undefined())
}

fn parse_native_edit(value: &Value) -> Result<NativeEdit, String> {
    let Some((tag, body)) = value.as_object().filter(|m| m.len() == 1).and_then(|m| m.iter().next()) else {
        return Err(format!("1 キーのオブジェクトを渡す (got {value})"));
    };
    let field = |name: &str| body.get(name).cloned().ok_or_else(|| format!("{tag}: `{name}` が無い"));
    let flag = |name: &str| field(name)?.as_bool().ok_or_else(|| format!("{tag}: `{name}` は bool"));
    match tag.as_str() {
        "Params" => Ok(NativeEdit::Params(decode::<Vec<(NativeParamId, f32)>>(tag, body.clone())?)),
        "EqBandOn" => Ok(NativeEdit::EqBandOn { band: decode::<EqBand>(tag, field("band")?)?, on: flag("on")? }),
        "EqBell" => Ok(NativeEdit::EqBell { band: decode::<EqBand>(tag, field("band")?)?, bell: flag("bell")? }),
        "CompMode" => Ok(NativeEdit::CompMode(decode::<CompMode>(tag, body.clone())?)),
        other => Err(format!("未知の編集 `{other}`")),
    }
}

fn decode<T: serde::de::DeserializeOwned>(tag: &str, v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("{tag}: {e}"))
}

/// `daw.nativeGainReduction(deviceId)` → いま engine が publish している GR の **減衰量** (dB, ≥ 0)。
/// 面に居ない (処理されていない / まだ publish されていない) device は 0。
pub(super) fn daw_native_gain_reduction(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let device_id = u64::try_from_js(args.get_or_undefined(0), ctx)?;
    let amount = with_app(move |app, _side, io| {
        let bridge = &io.bridge;
        let Some(slot) = bridge.find_project(app.pk()) else {
            return 0.0;
        };
        // GR は伸びる telemetry 面にある (`docs/plan_unbounded_tracks.md` §3)。今の面を開いて読む。
        let Ok(plane) = common::audio_bridge::TelemetryPlane::open(bridge.os_id(), slot.plane_id()) else {
            return 0.0;
        };
        let mut meters = Vec::new();
        if !plane.read_native_meters(&mut meters) {
            return 0.0;
        }
        meters.iter().find(|(id, _)| *id == device_id).map_or(0.0, |&(_, v)| (-v.gr_db()).max(0.0))
    });
    Ok(JsValue::from(f64::from(amount)))
}

/// `daw.fm4ViewJson(deviceId)` → FM4 の画面を描いたことにして、host が返した鳴っている中身を読む:
/// `{voices: [{env, released}], amp, ratio, cutoff}`。鳴っていない / まだ届いていなければ `voices` が空。
pub(super) fn daw_fm4_view_json(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let device_id = u64::try_from_js(args.get_or_undefined(0), ctx)?;
    let json = with_app(move |app, _side, io| {
        io.fm4_view.request(app.pk(), device_id);
        let views = common::fm4_view::Fm4ViewReader::default().read(&io.fm4_view, app.pk()).unwrap_or_default();
        let view = views.into_iter().find(|(id, _)| *id == device_id).map(|(_, v)| v).unwrap_or_default();
        let voices: Vec<_> =
            view.voices().iter().map(|v| serde_json::json!({ "env": v.env, "released": v.released })).collect();
        serde_json::json!({ "voices": voices, "amp": view.sound.amp, "ratio": view.sound.ratio, "cutoff": view.sound.cutoff })
            .to_string()
    });
    Ok(JsString::from(json.as_str()).into())
}

/// `daw.masterLimiterGainReduction()` → master Limiter の GR の減衰量 (dB, ≥ 0)。
pub(super) fn daw_master_limiter_gain_reduction(
    _this: &JsValue,
    _args: &[JsValue],
    _ctx: &mut Context,
) -> JsResult<JsValue> {
    let amount = with_app(move |app, _side, io| {
        io.bridge.find_project(app.pk()).map_or(0.0, |slot| (-slot.master_limiter_gr_db()).max(0.0))
    });
    Ok(JsValue::from(f64::from(amount)))
}

/// `daw.setDevicesBypassed(idsJson, bypassed)` → `DeviceEvent::SetDevicesBypassed` (Q / 右クリックと同じ口)。
pub(super) fn daw_set_devices_bypassed(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let ids_json = arg_to_string(args, 0, ctx)?;
    let device_ids: Vec<u64> =
        serde_json::from_str(&ids_json).map_err(|e| js_native(format!("setDevicesBypassed: parse ids: {e}")))?;
    let bypassed = args.get_or_undefined(1).to_boolean();
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Device(DeviceEvent::SetDevicesBypassed { device_ids, bypassed }));
    });
    Ok(JsValue::undefined())
}

/// `daw.setScListen(deviceId | null)` → `DeviceEvent::SetScListen` (Listen ▶ と同じ口。bypass 中の
/// Comp を指すと有効化してから聴く)。
pub(super) fn daw_set_sc_listen(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let arg = args.get_or_undefined(0);
    let device_id = if arg.is_null() || arg.is_undefined() { None } else { Some(u64::try_from_js(arg, ctx)?) };
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Device(DeviceEvent::SetScListen { device_id }));
    });
    Ok(JsValue::undefined())
}

/// `daw.setDeviceMix(deviceId, mix)` → `DeviceEvent::SetDeviceMix` (Rack の行の Mix ノブと同じ口、r.md #151)。
pub(super) fn daw_set_device_mix(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let device_id = u64::try_from_js(args.get_or_undefined(0), ctx)?;
    let mix = f64::try_from_js(args.get_or_undefined(1), ctx)? as f32;
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Device(DeviceEvent::SetDeviceMix { device_id, mix }));
    });
    Ok(JsValue::undefined())
}

/// `daw.toggleDeviceDelta(deviceId)` → `DeviceEvent::ToggleDeviceDelta` (Mix ノブの Alt+クリックと同じ口)。
pub(super) fn daw_toggle_device_delta(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let device_id = u64::try_from_js(args.get_or_undefined(0), ctx)?;
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Device(DeviceEvent::ToggleDeviceDelta { device_id }));
    });
    Ok(JsValue::undefined())
}

/// `daw.masterPeakDbfs(ms)` → これから `ms` ミリ秒の間に master が出したサンプルピーク (dBFS)。
/// 無音なら `null`。GUI のマスターメーターと同じリング (`ScopeBridge`) を読み、待つ間も IPC を
/// 捌く (`sleepMs` と同じ)。書き出しではなく **再生中の音** を測る口 (SC Listen は書き出しに乗らない)。
pub(super) fn daw_master_peak_dbfs(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let ms = u64::try_from_js(args.get_or_undefined(0), ctx).unwrap_or(500);
    let peak = with_host(|h| {
        let scope = std::sync::Arc::clone(&h.io.scope);
        let mut reader = scope.reader();
        let mut frames: Vec<[f32; 2]> = Vec::new();
        let mut peak = 0.0_f32;
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            h.drain_pending_for(Duration::from_millis(20));
            frames.clear();
            reader.read(&scope, &mut frames);
            peak = frames.iter().flatten().fold(peak, |p, s| p.max(s.abs()));
        }
        peak
    });
    Ok(if peak > 0.0 { JsValue::from(f64::from(common::dsp::amp_to_dbfs(peak))) } else { JsValue::null() })
}
