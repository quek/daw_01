//! `docs/plan_project_tabs.md` §5.4: プロジェクトタブの script API (`daw.newTab` / `closeTab` /
//! `switchTab(index)` / `tabsJson`) と engine の負荷 (`metricsJson`)。既存の API はすべて
//! アクティブなタブに効く。

use boa_engine::value::TryFromJs;
use boa_engine::{Context, JsArgs, JsResult, JsString, JsValue};

use super::{js_native, with_app, with_host};

/// `daw.newTab()` — 空の Untitled を新しいタブに開いてアクティブにする。
pub(super) fn daw_new_tab(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let ok = with_app(move |app, _side, _io| app.new_tab().is_some());
    if !ok {
        return Err(js_native("newTab: tab limit reached"));
    }
    Ok(JsValue::undefined())
}

/// `daw.closeTab()` — アクティブなタブを閉じる (未保存でも確認せず捨てる = headless)。
pub(super) fn daw_close_tab(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    with_app(move |app, _side, _io| {
        let key = app.pk();
        app.close_tab_now(key);
    });
    Ok(JsValue::undefined())
}

/// `daw.switchTab(index)` — 表示順 `index` のタブをアクティブにする。
pub(super) fn daw_switch_tab(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let index = usize::try_from_js(args.get_or_undefined(0), ctx)?;
    let ok = with_app(move |app, _side, _io| {
        let Some(key) = app.tabs.order.get(index).copied() else {
            return false;
        };
        app.switch_tab(key);
        true
    });
    if !ok {
        return Err(js_native(format!("switchTab: no tab at index {index}")));
    }
    Ok(JsValue::undefined())
}

/// `daw.tabsJson()` — `[{index, key, path, dirty, playing, active}]`。
pub(super) fn daw_tabs_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(move |app, _side, io| {
        let rows: Vec<serde_json::Value> = app
            .tabs
            .order
            .iter()
            .enumerate()
            .filter_map(|(index, key)| {
                let ps = app.tab(*key)?;
                // 走行状態は engine の telemetry (GUI の Tick と同じ面) から読む。
                let playing = io.bridge
                    .find_project(*key)
                    .is_some_and(|b| b.playing());
                Some(serde_json::json!({
                    "index": index,
                    "key": key.0,
                    "path": ps.song_doc.file_path.as_ref().map(|p| p.display().to_string()),
                    "dirty": ps.song_doc.is_dirty(),
                    "playing": playing,
                    "active": *key == app.pk(),
                }))
            })
            .collect();
        serde_json::to_string(&rows)
    })
    .map_err(|e| js_native(format!("tabsJson: serialize: {e}")))?;
    Ok(JsString::from(json.as_str()).into())
}

/// `daw.appCloseTab()` — アクティブなタブを **GUI の ✕ と同じ経路** (`TabEvent::Close`) で閉じる。未保存なら
/// 確認モーダルが開き、plugin があれば閉じる前に state を取り直して比べる (r.md #160)。結果は
/// [`daw_app_close_guard_json`] と `tabsJson` で見る。確認を飛ばして捨てるのは `closeTab`。
pub(super) fn daw_app_close_tab(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    with_app(|app, _side, _io| {
        let key = app.pk();
        app.handle_event(crate::app::AppEvent::Tab(crate::event_tabs::TabEvent::Close(key)));
    });
    Ok(JsValue::undefined())
}

/// `daw.appRevert()` — File メニューの「保存した時点に戻す」を選び、確認で「戻す」と答える。
pub(super) fn daw_app_revert(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    with_app(|app, _side, _io| {
        app.handle_event(crate::app::AppEvent::Tab(crate::event_tabs::TabEvent::Revert));
        app.handle_event(crate::app::AppEvent::DirtyGuardDiscard);
    });
    Ok(JsValue::undefined())
}

/// `daw.appCloseGuardJson()` — `{modal, stateRequests}`: 保存確認モーダルが開いているか (`"close"` / `"quit"` / `"revert"` /
/// `null`) と、応答待ちの plugin state の取り寄せの数 (アクティブなタブ)。
pub(super) fn daw_app_close_guard_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    use crate::app::DirtyGuardAction;
    let json = with_app(|app, _side, _io| {
        let modal = app.ui_ephemeral.dirty_guard.as_ref().map(|a| match a {
            DirtyGuardAction::CloseTabs(_) => "close",
            DirtyGuardAction::Quit(_) => "quit",
            DirtyGuardAction::Revert => "revert",
        });
        serde_json::json!({ "modal": modal, "stateRequests": app.cur.pipc.pending_state_queue.len() }).to_string()
    });
    Ok(JsString::from(json.as_str()).into())
}

/// `daw.pluginParamsJson(trackId, deviceIndex)` — plugin が申告した param 表
/// `[{id, name, min, max, default, readonly, hidden, automatable}]` (読み込みの後に届く。まだなら `[]`)。
pub(super) fn daw_plugin_params_json(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let track = u32::try_from_js(args.get_or_undefined(0), ctx)?;
    let index = u32::try_from_js(args.get_or_undefined(1), ctx)?;
    let json = with_app(move |app, _side, _io| {
        let infos = super::device_id_at_app(app, track, index).and_then(|id| app.cur.pipc.plugin_params.get(&id));
        let rows: Vec<serde_json::Value> = infos
            .unwrap_or(&[])
            .iter()
            .map(|p| {
                use common::protocol::plugin_param_flags as flags;
                serde_json::json!({
                    "id": p.id, "name": p.name, "min": p.min_value, "max": p.max_value,
                    "default": p.default_value,
                    "readonly": p.flags & flags::READONLY != 0,
                    "hidden": p.flags & flags::HIDDEN != 0,
                    "automatable": p.flags & flags::AUTOMATABLE != 0,
                })
            })
            .collect();
        serde_json::Value::Array(rows).to_string()
    });
    Ok(JsString::from(json.as_str()).into())
}

/// `daw.appSetPluginParam(trackId, deviceIndex, paramId, value)` — インスペクタの plugin param のツマミと同じ
/// `DeviceEvent::SetPluginParam` (Song の編集。値は param の実値)。
pub(super) fn daw_app_set_plugin_param(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let track = u32::try_from_js(args.get_or_undefined(0), ctx)?;
    let index = u32::try_from_js(args.get_or_undefined(1), ctx)?;
    let param_id = u32::try_from_js(args.get_or_undefined(2), ctx)?;
    let value_real = args.get_or_undefined(3).to_number(ctx)?;
    let ok = with_app(move |app, _side, _io| {
        let Some(device_id) = super::device_id_at_app(app, track, index) else {
            return false;
        };
        let event = crate::event_device::DeviceEvent::SetPluginParam { device_id, param_id, value_real };
        app.handle_event(crate::app::AppEvent::Device(event));
        true
    });
    if !ok {
        return Err(js_native(format!("appSetPluginParam: no device at (track {track}, index {index})")));
    }
    Ok(JsValue::undefined())
}

/// `daw.appStepFm4Preset(trackId, deviceIndex, by)` — 内蔵 FM シンセの音色を前後へ送る (画面の ◀ ▶ と同じ)。
pub(super) fn daw_app_step_fm4_preset(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let track = u32::try_from_js(args.get_or_undefined(0), ctx)?;
    let index = u32::try_from_js(args.get_or_undefined(1), ctx)?;
    let by = i32::try_from_js(args.get_or_undefined(2), ctx)?;
    let ok = with_app(move |app, _side, _io| {
        let Some(device_id) = super::device_id_at_app(app, track, index) else {
            return false;
        };
        let step = crate::event_fm4_preset::Fm4PresetEvent::Step { device_id, by };
        app.handle_event(crate::app::AppEvent::Device(crate::event_device::DeviceEvent::Fm4Preset(step)));
        true
    });
    if !ok {
        return Err(js_native(format!("appStepFm4Preset: no device at (track {track}, index {index})")));
    }
    Ok(JsValue::undefined())
}

/// `daw.metricsJson()` — engine の負荷 (`MetricsBridge`、resource monitor と同じ面):
/// `{dspLoadAvg, xrunCount, bufferFrames, sampleRate}`。`docs/plan_project_tabs.md` §7 の
/// 「1 タブのコストは変更前と同等」を headless で実測するための口。
pub(super) fn daw_metrics_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_host(|h| {
        let m = &h.io.metrics;
        let (buffer_frames, sample_rate) = m.buffer_info();
        serde_json::to_string(&serde_json::json!({
            "dspLoadAvg": m.dsp_load_avg(),
            "xrunCount": m.xrun_count(),
            "bufferFrames": buffer_frames,
            "sampleRate": sample_rate,
        }))
    })
    .map_err(|e| js_native(format!("metricsJson: serialize: {e}")))?;
    Ok(JsString::from(json.as_str()).into())
}

/// `daw.perfJson()` — 負荷の計測一式を **同じ時刻で** 返す:
/// `{dspLoadAvg, xrunCount, starveCount, renderAhead, bufferFrames, sampleRate, loadHist, graph, pluginUs}`。
/// `starveCount` はデバイスが飢えた回 (`MetricsBridge::starve_count`)。
/// `renderAhead` は先のブロックを描き溜めているか (`MetricsBridge::render_ahead`。設定ではなく実際に替わったか)。
///
/// - `loadHist`: buffer ごとの DSP load の分布 (累積、5% 刻み 41 bucket。差分を取って使う)。
/// - `graph`: 直近の窓のグラフ内訳 (`wallNs` / `busyNs` / `dispatchNs` / `dispatches` / `steps` /
///   `buffers`)。`busy - dispatch` がエンジン自身の仕事、`dispatch / dispatches` が plugin 1 回の
///   完了待ち (audio 側)。
/// - `pluginUs`: plugin_host が測った各 instance の直近 `process()` 時間 (μs、同じ 1 回の host 側)。
///   `dispatch / dispatches` との差が IPC の受け渡しにかかった分。
///
/// 計測を「鳴っているとき」に取っているかは呼び手が `masterPeakDbfs` で確かめること
/// (鳴っていないプラグインは軽いので、無音の比較は結論を誤らせる)。
pub(super) fn daw_perf_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let graph = with_host(super::ScriptHost::graph_window);
    let json = with_host(|h| {
        let m = &h.io.metrics;
        let (buffer_frames, sample_rate) = m.buffer_info();
        let mut plugin: Vec<(common::protocol::InstanceToken, u32)> = Vec::new();
        let plane_id = m.plugin_plane_id();
        if plane_id != 0
            && let Ok(plane) = common::metrics_bridge::PluginMetricsPlane::open(m.os_id(), plane_id)
        {
            plane.read(&mut plugin);
        }
        let plugin_us: Vec<u32> = plugin.iter().map(|&(_, us)| us).collect();
        serde_json::to_string(&serde_json::json!({
            "dspLoadAvg": m.dsp_load_avg(),
            "xrunCount": m.xrun_count(),
            "starveCount": m.starve_count(),
            "renderAhead": m.render_ahead(),
            "bufferFrames": buffer_frames,
            "sampleRate": sample_rate,
            "loadHist": m.load_hist().to_vec(),
            "graph": {
                "wallNs": graph.wall_ns,
                "busyNs": graph.busy_ns,
                "dispatchNs": graph.dispatch_ns,
                "dispatches": graph.dispatches,
                "steps": graph.steps,
                "buffers": graph.buffers,
            },
            "pluginUs": plugin_us,
        }))
    })
    .map_err(|e| js_native(format!("perfJson: serialize: {e}")))?;
    Ok(JsString::from(json.as_str()).into())
}

