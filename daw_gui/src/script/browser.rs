//! ブラウザ (`docs/plan_browser.md`) の script API。操作はパネルと同じ `BrowserEvent` を通す。

use std::path::PathBuf;

use boa_engine::{Context, JsArgs, JsResult, JsString, JsValue};

use super::{arg_to_string, js_native, with_app};
use crate::app::AppEvent;
use crate::event_browser::{BrowserDest, BrowserEvent as Ev};
use crate::state::browser::{ItemId, Label, PreviewState, RowId};
use crate::widgets::select_modifier::SelectModifier;

/// `daw.browserEvent(name, arg)` — パネルの操作を 1 つ。
/// `"toggle"` / `"addPlace"` (フォルダ) / `"showPlace"` (フォルダ) / `"click"` (ファイル。フォルダなら開閉) /
/// `"showPresets"` / `"clickRow"` (出ている行の名前) / `"activate"` (選んでいる行を、選んでいるトラックへ) / `"activateOnNewTrack"` / `"seek"` (秒) / `"togglePreview"`。
pub(super) fn daw_browser_event(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = arg_to_string(args, 0, ctx)?;
    let arg = args.get_or_undefined(1);
    let path = PathBuf::from(arg.to_string(ctx)?.to_std_string_escaped());
    let row = || if path.is_dir() { RowId::Folder(path.clone()) } else { RowId::Item(ItemId::File(path.clone())) };
    let ev = match name.as_str() {
        "toggle" => Ev::Toggle,
        "addPlace" => Ev::AddPlaces(vec![path]),
        "showPlace" => Ev::Show(Label::Place(path)),
        "click" => Ev::Click { row: row(), at: 0, modifier: SelectModifier::Single },
        "clickRow" => {
            let name = path.to_string_lossy().into_owned();
            let found = with_app(move |app, _side, _io| {
                app.ui_ephemeral.browser.rows.iter().find(|r| r.name == name).map(|r| r.id.clone())
            });
            let row = found.ok_or_else(|| js_native("browserEvent: no such row".to_string()))?;
            Ev::Click { row, at: 0, modifier: SelectModifier::Single }
        }
        "showPresets" => Ev::Show(Label::Presets),
        "activate" => Ev::Activate,
        "activateOnNewTrack" => Ev::AddSelected(BrowserDest::NewTrack),
        "seek" => Ev::SeekPreview(arg.to_number(ctx)?),
        "togglePreview" => Ev::TogglePreview,
        other => return Err(js_native(format!("browserEvent: unknown event '{other}'"))),
    };
    with_app(move |app, _side, _io| app.handle_event(AppEvent::Browser(ev)));
    Ok(JsValue::undefined())
}

/// `daw.browserJson()` → `{ scanning, rows: [名前], preview: { state, error } | null }`。
pub(super) fn daw_browser_json(_this: &JsValue, _args: &[JsValue], _ctx: &mut Context) -> JsResult<JsValue> {
    let json = with_app(|app, _side, _io| {
        // 画面があれば、毎フレーム見て作り直す。
        app.refresh_browser_rows();
        let b = &app.ui_ephemeral.browser;
        let preview = b.preview.as_ref().map(|p| {
            let state = match p.state {
                PreviewState::Stopped => "stopped",
                PreviewState::Starting { .. } => "starting",
                PreviewState::Playing { .. } => "playing",
            };
            serde_json::json!({ "state": state, "error": p.error })
        });
        let rows: Vec<&str> = b.rows.iter().map(|r| r.name.as_str()).collect();
        serde_json::json!({ "scanning": b.is_scanning(), "collecting": b.collecting_presets, "rows": rows, "preview": preview }).to_string()
    });
    Ok(JsString::from(json.as_str()).into())
}
