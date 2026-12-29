//! MIDI 機器の script API (`docs/plan_midi_devices_launchpad.md`): 機器の一覧と ON / OFF、Launchpad の状態
//! (受け持ち範囲 / 本体が知らせた画面 / LED)、Launchpad から届いたものの注入。
//!
//! 窓の無い起動は実機の MIDI 機器を開かない (hub が無い) ので、`midiAttachVirtualController` で
//! 「つないだ」ことにして、`midiControllerInput` でパッド / ボタンを押す。LED は送る代わりに
//! `midiJson().launchpads[].leds` に残る (送るはずだったもの)。

use boa_engine::{Context, JsArgs, JsResult, JsString, JsValue};

use super::{js_native, with_app};
use crate::app::AppEvent;
use crate::event_midi::MidiEvent;
use crate::surface::launchpad::protocol::{Led, host_controlled};

/// `daw.midiJson()` → `{ hub, inputs: [{name, open, on, error}], controllers: [{id, kind, open, on}],
/// launchpads: [{id, ring: {track, scene}, mode, layout, wantLayout, faders,
/// leds: {"<番号>": "rgb r g b" | "flash r g b/<色>" | "pulse <色>"}}] }`。
/// `leds` は光っているものだけ (消えているものは載せない)。`layout` は本体が知らせた画面、`wantLayout` はこちらが
/// 出してほしい画面。
pub(super) fn daw_midi_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(|app, _side, _io| {
        let m = &app.midi;
        let inputs: Vec<serde_json::Value> = m
            .devices
            .inputs
            .iter()
            .map(|i| {
                serde_json::json!({
                    "name": i.name, "open": i.open, "error": i.error,
                    "on": !m.disabled.inputs.contains(&i.name),
                })
            })
            .collect();
        let controllers: Vec<serde_json::Value> = m
            .devices
            .controllers
            .iter()
            .map(|c| {
                serde_json::json!({
                    "id": &*c.id, "kind": c.kind.label(), "open": c.open,
                    "on": !m.disabled.controllers.contains(&*c.id),
                })
            })
            .collect();
        let launchpads: Vec<serde_json::Value> = m.launchpads.iter().map(launchpad_json).collect();
        serde_json::json!({
            "hub": m.hub.is_some(),
            "inputs": inputs,
            "controllers": controllers,
            "launchpads": launchpads,
        })
    });
    Ok(JsValue::from(JsString::from(json.to_string().as_str())))
}

/// Launchpad 1 台ぶん。
fn launchpad_json(lp: &crate::surface::launchpad::Launchpad) -> serde_json::Value {
    let out = lp.sent.as_deref();
    serde_json::json!({
        "id": &*lp.id,
        "ring": { "track": lp.ring.track, "scene": lp.ring.scene },
        "mode": format!("{:?}", lp.mode),
        "layout": lp.layout,
        "leds": out.map(|o| leds_json(&o.leds)),
        // 本体に出してほしい画面 (`"Session"` / `"Fader(0)"` …) と、フェーダーの位置 (bank × 列、出さない列は null)。
        "wantLayout": out.map(|o| format!("{:?}", o.layout)),
        "faders": out.map(|o| o.faders),
    })
}

/// 光っている LED だけ (番号 → 見え方)。
fn leds_json(leds: &crate::surface::launchpad::protocol::Frame) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    for (i, led) in leds.iter().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        let n = i as u8;
        let text = match *led {
            Led::Off => continue,
            Led::Rgb([r, g, b]) => format!("rgb {r} {g} {b}"),
            Led::Flash { base: [r, g, b], color } => format!("flash {r} {g} {b}/{color}"),
            Led::Pulse(color) => format!("pulse {color}"),
        };
        if host_controlled(n) {
            map.insert(i.to_string(), serde_json::Value::String(text));
        }
    }
    map
}

/// `daw.midiAttachVirtualController(id)` — コントローラー `id` を開いたことにする (hub が開いたときと同じ
/// `MidiEvent::ControllerConnected`)。
pub(super) fn daw_midi_attach_virtual_controller(
    _this: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Midi(MidiEvent::ControllerConnected(std::sync::Arc::from(id.as_str()))));
    });
    Ok(JsValue::undefined())
}

/// `daw.midiControllerInput(id, [b0, b1, …])` — コントローラー `id` から 1 メッセージ届いた (hub の受信と同じ
/// `MidiEvent::ControllerInput`)。
pub(super) fn daw_midi_controller_input(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let bytes = bytes_arg(args.get_or_undefined(1), ctx)?;
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Midi(MidiEvent::ControllerInput { controller: std::sync::Arc::from(id.as_str()), bytes }));
    });
    Ok(JsValue::undefined())
}

/// `daw.midiSetInputEnabled(name, on)` / `daw.midiSetControllerEnabled(id, on)` — 設定画面のチェックと同じ。
pub(super) fn daw_midi_set_input_enabled(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let enabled = args.get_or_undefined(1).to_boolean();
    with_app(move |app, _side, _io| app.handle_event(AppEvent::Midi(MidiEvent::SetInputEnabled { name, enabled })));
    Ok(JsValue::undefined())
}

pub(super) fn daw_midi_set_controller_enabled(
    _this: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
    let enabled = args.get_or_undefined(1).to_boolean();
    with_app(move |app, _side, _io| app.handle_event(AppEvent::Midi(MidiEvent::SetControllerEnabled { id, enabled })));
    Ok(JsValue::undefined())
}

fn bytes_arg(v: &JsValue, ctx: &mut Context) -> JsResult<Vec<u8>> {
    let obj = v.as_object().ok_or_else(|| js_native("midiControllerInput: 2 つ目の引数はバイトの配列です"))?;
    let len = obj.get(boa_engine::js_string!("length"), ctx)?.to_length(ctx)?;
    let mut out = Vec::new();
    for i in 0..len {
        let b = obj.get(i, ctx)?.to_number(ctx)?;
        if !(0.0..=255.0).contains(&b) {
            return Err(js_native(format!("midiControllerInput: {b} はバイトではありません")));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        out.push(b as u8);
    }
    Ok(out)
}

/// `daw.midiNote(pitch, on)` — MIDI 機器の鍵を今 (`true`) 押した / 離した。
pub(super) fn daw_midi_note(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let pitch = <u8 as boa_engine::value::TryFromJs>::try_from_js(args.get_or_undefined(0), ctx)?;
    let on = args.get_or_undefined(1).to_boolean();
    let at_ns = common::mono_time::now_ns();
    let event = match on {
        true => AppEvent::MidiNoteOn { at_ns, channel: 0, pitch, velocity: 100 },
        false => AppEvent::MidiNoteOff { at_ns, channel: 0, pitch },
    };
    with_app(move |app, _side, _io| app.handle_event(event));
    Ok(JsValue::undefined())
}
