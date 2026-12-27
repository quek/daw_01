//! カメラのレーンの script API (`docs/plan_daw_screen_mv.md` §5): 画面を組む (`daw.appSetScreenLayout`) / 今の画面を
//! ショットに置く (`daw.appPutShot`) / 中身を見る (`daw.cameraJson`)。どれも人の操作と同じ `AppEvent` を通す。
//! ショットはレーンの実寸を使うので、置くのは `--gui` のときだけ。

use boa_engine::value::TryFromJs;
use boa_engine::{Context, JsArgs, JsResult, JsValue, js_string};
use common::model::FollowMode;

use super::{arg_to_string, js_native, with_app};
use crate::app::AppEvent;
use crate::event_camera::CameraEvent;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScreenLayout {
    inspector: Option<bool>,
    master_panel: Option<bool>,
    mixer: Option<bool>,
    editor: Option<bool>,
    row_h: Option<f32>,
    track_top: Option<f32>,
    /// インスペクタに出すトラック。
    track: Option<u32>,
    /// 選んでいるトラックの内蔵 device と FM4 の Par を全部開く / 閉じる。
    pars: Option<bool>,
}

/// `daw.appSetScreenLayout(json)` — 段とパネルの開閉・行の高さ・縦の位置・選ぶトラックを置く (書いた項目だけ)。
pub(super) fn daw_app_set_screen_layout(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let l: ScreenLayout = serde_json::from_str(&arg_to_string(args, 0, ctx)?)
        .map_err(|e| js_native(format!("appSetScreenLayout: {e}")))?;
    with_app(move |app, _side, _io| {
        let toggle = |app: &mut crate::app::AppData, want: Option<bool>, now: bool, ev: AppEvent| {
            if want.is_some_and(|w| w != now) {
                app.handle_event(ev);
            }
        };
        let now = app.ui_prefs.side.inspector_open;
        toggle(app, l.inspector, now, AppEvent::Inspector(crate::event_inspector::InspectorEvent::ToggleVisible));
        let now = app.ui_prefs.side.master_panel_open;
        toggle(app, l.master_panel, now, AppEvent::ToggleMasterPanel);
        let now = app.cur.view.look.panels.mixer_open;
        toggle(app, l.mixer, now, AppEvent::ToggleMixerPanel);
        let now = app.cur.view.look.panels.editor_open;
        toggle(app, l.editor, now, AppEvent::ToggleEditorPanel);
        if let Some(h) = l.row_h {
            app.handle_event(AppEvent::SetArrangeTrackRowH(h));
        }
        if let Some(top) = l.track_top {
            app.cur.view.look.arrange_track_top = top.max(0.0);
        }
        if let Some(id) = l.track {
            app.handle_event(AppEvent::VideoView(crate::event_video_view::VideoViewEvent::SelectTrack(id)));
        }
        if let (Some(open), Some(track)) = (l.pars, app.cursor_track_id()) {
            let mut ids = Vec::new();
            let devices = app.cur.song_doc.song().chain_devices(common::model::ChainRef::Track(track));
            let devices = devices.map_or(&[][..], Vec::as_slice);
            common::model::for_each_native(devices, &mut |n| ids.push(n.id));
            ids.extend(common::model::plugins(devices).filter(|p| p.plugin_id == common::plugin_db::BUILTIN_ID_FM4).map(|p| p.id));
            let keys = ids.into_iter().map(common::model::RackPanelKey::Device);
            app.cur.view.look.open_rack_panels = if open { keys.collect() } else { Default::default() };
        }
    });
    Ok(JsValue::undefined())
}

/// `daw.appPutShot(beat, follow?)` — 今の画面をショットに置く。`follow` は `"scroll"` / `"page"` / `"off"`
/// (省くと直前のショットから継ぐ)。
pub(super) fn daw_app_put_shot(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let beat = args.get_or_undefined(0).to_number(ctx)?;
    let follow = match args.get_or_undefined(1) {
        v if v.is_undefined() => None,
        v => Some(match String::try_from_js(v, ctx)?.as_str() {
            "scroll" => FollowMode::Scroll,
            "page" => FollowMode::Page,
            "off" => FollowMode::Off,
            other => return Err(js_native(format!("appPutShot: unknown follow {other:?}"))),
        }),
    };
    let placed = with_app(move |app, _side, _io| {
        let Some(id) = app.put_shot(Some(beat)) else {
            return Err(app.ui_ephemeral.status_message.clone());
        };
        if let Some(follow) = follow {
            app.handle_event(AppEvent::Camera(CameraEvent::SetShotFollow { id, follow }));
        }
        Ok(id)
    });
    placed.map(JsValue::from).map_err(|e| js_native(format!("appPutShot: {e}")))
}

/// `daw.appSeek(beat)` — ルーラーを押したのと同じシーク。
pub(super) fn daw_app_seek(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let beat = args.get_or_undefined(0).to_number(ctx)?;
    with_app(move |app, _side, _io| app.seek_playhead_to(beat));
    Ok(JsValue::undefined())
}

/// `daw.appToggleCamera()` — カメラの ON / OFF (`Shift+C` と同じ)。
pub(super) fn daw_app_toggle_camera(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    with_app(|app, _side, _io| app.handle_event(AppEvent::Camera(CameraEvent::ToggleCamera)));
    Ok(JsValue::undefined())
}

/// `daw.cameraJson()` — `{ shots: [...], view: {...} }`: 曲のショットと、今の画面の見方 (書き出しの前後で比べる)。
pub(super) fn daw_camera_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(|app, _side, _io| {
        let (view, side) = (&app.cur.view.look, app.ui_prefs.side);
        serde_json::json!({
            "mode": format!("{:?}", app.cur.camera.mode),
            "applied": app.cur.camera.applied.as_ref().filter(|a| a.settle.is_none()).map(|a| a.shot.id),
            "shots": app.cur.song_doc.song().camera.shots,
            "view": {
                "zoom": view.arrange_zoom_x,
                "scroll": view.arrange_scroll_beat,
                "follow": view.arrange_follow,
                "trackTop": view.arrange_track_top,
                "rowH": view.arrange_track_row_h,
                "panels": view.panels,
                "inspector": side.inspector_open,
                "masterPanel": side.master_panel_open,
                "tracks": app.cur.selection.selected_track_ids,
            },
        })
        .to_string()
    });
    Ok(JsValue::from(js_string!(json)))
}

/// `daw.editorsJson()` — `{ open: [device_id…], panels: [device_id…] }`: 開いているプラグインのエディタと、本体の中に
/// 絵が来ているもの。
pub(super) fn daw_editors_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(|app, _side, _io| {
        let panels: Vec<u64> = app.ui_ephemeral.editor_panels.keys().map(|d| d.device_id).collect();
        let open: Vec<u64> = app.cur.pipc.open_plugin_guis.keys().copied().collect();
        serde_json::json!({ "open": open, "panels": panels }).to_string()
    });
    Ok(JsValue::from(js_string!(json)))
}

/// `daw.appCancelExport()` — 書き出しの進捗のキャンセル。
pub(super) fn daw_app_cancel_export(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    with_app(|app, _side, _io| app.handle_event(AppEvent::CancelExport));
    Ok(JsValue::undefined())
}
