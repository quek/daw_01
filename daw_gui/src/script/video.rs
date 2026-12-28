//! 映像の見え方 / 書き出しの script API (`docs/plan_daw_screen_mv.md`): 本体の画面に重ねる
//! (`daw.appSetScreenOverlayVisible`) / 配置編集 (`daw.appSetPlacementEdit`) / 画面の映像効果 (`daw.appSetScreenFxView`) / 映像の書き出し
//! (`daw.appExportVideo` / `daw.appExportStateJson`)。どれも人の操作と同じ入口を通す。

use boa_engine::{js_string, Context, JsArgs, JsResult, JsValue};

use super::with_app;
use crate::app::{AppData, AppEvent};
use crate::event_video_view::VideoViewEvent;

/// 第 1 引数の望みの状態と違うときだけ `toggle` を送る。
fn set_toggle(args: &[JsValue], current: fn(&AppData) -> bool, toggle: VideoViewEvent) -> JsResult<JsValue> {
    let on = args.get_or_undefined(0).to_boolean();
    with_app(move |app, _side, _io| {
        if current(app) != on {
            app.handle_event(AppEvent::VideoView(toggle));
        }
    });
    Ok(JsValue::undefined())
}

/// `daw.appSetScreenOverlayVisible(on)` — 映像トラックを本体の画面に重ねる / 重ねない (Shift+F12 と同じ
/// `VideoViewEvent::ToggleScreenOverlay`。もう望みの状態なら何もしない)。`docs/plan_daw_screen_mv.md` P1。
pub(super) fn daw_app_set_screen_overlay_visible(_this: &JsValue, args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    set_toggle(args, |app| app.ui_prefs.screen_overlay_visible, VideoViewEvent::ToggleScreenOverlay)
}

/// `daw.appSetPlacementEdit(on)` — 配置編集モードに入る / 出る (Alt+F12 と同じ
/// `VideoViewEvent::TogglePlacementEdit`。もう望みの状態なら何もしない)。`docs/plan_daw_screen_mv.md` P2。
pub(super) fn daw_app_set_placement_edit(_this: &JsValue, args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    set_toggle(args, |app| app.ui_ephemeral.placement_edit, VideoViewEvent::TogglePlacementEdit)
}

/// `daw.appSetScreenFxView(on)` — マスターの映像効果を手元の画面にもかける / かけない (Ctrl+Shift+F12 と同じ
/// `VideoViewEvent::ToggleScreenFxView`。もう望みの状態なら何もしない)。`docs/plan_daw_screen_mv.md` §6。
pub(super) fn daw_app_set_screen_fx_view(_this: &JsValue, args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    set_toggle(args, |app| app.ui_ephemeral.screen_fx_view, VideoViewEvent::ToggleScreenFxView)
}

/// `daw.appExportVideo(path, startBeat, endBeat, width, height, fps, screen)` — 保存先を選んだ後の映像の書き出し
/// (`action_begin_export_mp4`、音声の前段から)。`screen` = DAW の画面ごと (`docs/plan_daw_screen_mv.md` P3)。
/// 終わりは `ExportFinished` が status に出す (`appStatusMessage` で待つ)。
pub(super) fn daw_app_export_video(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let path = std::path::PathBuf::from(args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped());
    let start = args.get_or_undefined(1).to_number(ctx)?;
    let end = args.get_or_undefined(2).to_number(ctx)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let resolution = (args.get_or_undefined(3).to_number(ctx)? as u32, args.get_or_undefined(4).to_number(ctx)? as u32);
    #[allow(clippy::cast_possible_truncation)]
    let framerate = args.get_or_undefined(5).to_number(ctx)? as f32;
    let screen = args.get_or_undefined(6).to_boolean();
    if !super::host::is_gui() {
        // 画面の書き出しは runner の event loop が進める。映像だけの書き出しも、口パクの作り直しを待つ所と終わりの知らせが、
        // 窓なしには届かない event に乗っている。
        return Err(boa_engine::JsNativeError::error().with_message("appExportVideo は --gui のときだけ").into());
    }
    with_app(move |app, _side, _io| {
        let opts = crate::state::transport::VideoExportOpts { resolution, framerate, screen };
        app.action_begin_export_mp4(path, Some((start, end)), opts);
    });
    Ok(JsValue::undefined())
}

/// `daw.appExportStateJson()` — `{ running, status }`: 書き出し (始まるのを待っている間・音声の前段・映像) が走っているかと
/// status の文言。
pub(super) fn daw_app_export_state_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(|app, _side, _io| {
        let t = &app.cur.transport;
        let waiting = t.pending_render.as_ref().is_some_and(crate::state::PendingRender::is_export);
        let running =
            waiting || t.export_stage.is_some() || t.pending_video_export.is_some() || t.screen_export_request.is_some();
        serde_json::json!({ "running": running, "status": app.ui_ephemeral.status_message }).to_string()
    });
    Ok(JsValue::from(js_string!(json)))
}
