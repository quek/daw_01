//! r.md #161: クリップランチャーの script API。フォローアクションの全体 on/off と、engine が publish している
//! 行の走行状態 (フォローアクションで移った先はここにしか出ない — `Song` には書かれない)、シーンのアレンジへの
//! ドロップとアレンジ主導への復帰。

use boa_engine::value::TryFromJs;
use boa_engine::{Context, JsArgs, JsResult, JsString, JsValue};

use super::{js_native, with_app};
use crate::app::AppEvent;
use crate::event_launcher::{LauncherDropMode, LauncherEvent};

/// `daw.appSetFollowActionsEnabled(on)` — トランスポートの `Follow` ボタンと同じ
/// `LauncherEvent::SetFollowActionsEnabled`。`on` は真偽値だけ受ける。
pub(super) fn daw_app_set_follow_actions_enabled(
    _this: &JsValue,
    args: &[JsValue],
    _ctx: &mut Context,
) -> JsResult<JsValue> {
    let on = args
        .get_or_undefined(0)
        .as_boolean()
        .ok_or_else(|| js_native("appSetFollowActionsEnabled: 引数は true / false で渡してください"))?;
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Launcher(LauncherEvent::SetFollowActionsEnabled(on)));
    });
    Ok(JsValue::undefined())
}

/// `daw.appDropSceneToArranger(sceneId, startBeat)` — 列の見出しを修飾キーなしでアレンジへ落とすのと同じ
/// `LauncherEvent::DropSceneToArranger`。
pub(super) fn daw_app_drop_scene_to_arranger(
    _this: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let scene_id = u32::try_from_js(args.get_or_undefined(0), ctx)?;
    let to_start_beat = f64::try_from_js(args.get_or_undefined(1), ctx)?;
    with_app(move |app, _side, _io| {
        let mode = LauncherDropMode::Move;
        app.handle_event(AppEvent::Launcher(LauncherEvent::DropSceneToArranger {
            scene_id,
            group: None,
            to_start_beat,
            mode,
        }));
    });
    Ok(JsValue::undefined())
}

/// `daw.appAllToArranger()` — 帯の返す列の上端 (全行をアレンジへ返す) と同じ `LauncherEvent::AllToArranger`。
pub(super) fn daw_app_all_to_arranger(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    with_app(|app, _side, _io| app.handle_event(AppEvent::Launcher(LauncherEvent::AllToArranger)));
    Ok(JsValue::undefined())
}

/// engine が出しているランチャーの行の状態。
pub(super) fn published_rows(io: &super::ScriptIo, project: common::protocol::ProjectKey) -> Vec<(u64, common::audio_bridge::LauncherRowSnapshot)> {
    let mut rows = Vec::new();
    if let Some(slot) = io.bridge.find_project(project)
        && let Ok(plane) = common::audio_bridge::TelemetryPlane::open(io.bridge.os_id(), slot.plane_id())
    {
        plane.launcher_row_snapshots(&mut rows);
    }
    rows
}

/// `daw.launcherStateJson()` → `{ followActionsEnabled, hasFollowActions, rows: [{ trackId, laneId, state,
/// playingClipId, launchBeat }] }`。`followActionsEnabled` は GUI の表示値、`rows` は engine の telemetry 面
/// (GUI の poller と同じ面。`state` は `common::audio_bridge::LAUNCHER_STATE_*`)。
pub(super) fn daw_launcher_state_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(|app, _side, io| {
        let rows: Vec<serde_json::Value> = published_rows(io, app.pk())
            .iter()
            .map(|(key, snap)| {
                serde_json::json!({
                    "trackId": key >> 32,
                    "laneId": key & 0xFFFF_FFFF,
                    "state": snap.state,
                    "playingClipId": snap.playing_clip_id,
                    "launchBeat": snap.launch_beat,
                })
            })
            .collect();
        serde_json::json!({
            "followActionsEnabled": app.follow_actions_enabled(),
            "hasFollowActions": app.cur.song_doc.song().has_follow_actions(),
            "rows": rows,
        })
    });
    Ok(JsValue::from(JsString::from(json.to_string().as_str())))
}
