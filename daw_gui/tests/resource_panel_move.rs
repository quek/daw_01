//! リソースモニターの詳細パネルを **実ポインタ**で動かす: タイトルバーを掴んで離すと位置が残り、動かした先でも
//! ボタンが効く。常駐の窓なので、パネルの外を押しても閉じない。

use std::sync::Arc;

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{NoopJobDispatcher, RecordingDispatcher};
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::Scene;
use tokio::sync::mpsc;

const SCREEN: PhysicalSize = PhysicalSize { width: 1400, height: 900 };

fn frame(host: &mut UiHost<AppData>, app: &mut AppData, pos: (f32, f32), pressed: bool, was: bool) {
    let pointer = PointerFrame {
        pos: Some(pos),
        primary_pressed: pressed,
        primary_just_pressed: pressed && !was,
        primary_just_released: !pressed && was,
        ..PointerFrame::default()
    };
    let input = FrameInput { pointer, ..FrameInput::default() };
    host.frame(app, &mut Scene::new(), SCREEN, input, |app, ui| {
        daw_gui::view::root::build_root(app, ui, SCREEN);
    });
}

/// `from` で押し、`to` へ動かして離す。
fn drag(host: &mut UiHost<AppData>, app: &mut AppData, from: (f32, f32), to: (f32, f32)) {
    frame(host, app, from, false, false);
    frame(host, app, from, true, false);
    frame(host, app, to, true, true);
    frame(host, app, to, false, true);
    frame(host, app, to, false, false);
}

#[test]
fn タイトルバーで動かせて_外を押しても閉じない() {
    let (audio_tx, _audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, _plugin_rx) = mpsc::unbounded_channel();
    let events = RecordingDispatcher::new();
    let mut app =
        AppData::new(audio_tx, plugin_tx, None, None, events, Arc::new(NoopJobDispatcher), None, None, 48_000);
    let host = &mut UiHost::no_redraw();
    app.ui_prefs.resource_panel_pos = Some([600.0, 200.0]);
    app.handle_event(AppEvent::ToggleResourcePanel);

    drag(host, &mut app, (640.0, 210.0), (440.0, 310.0));
    assert_eq!(app.ui_prefs.resource_panel_pos, Some([400.0, 300.0]));

    // パネルの外 (画面の左下) を押す。
    drag(host, &mut app, (20.0, 850.0), (20.0, 850.0));
    assert!(app.ui_ephemeral.resource_panel_open);

    // 動かした先の ✕ (右端から 17px)。
    drag(host, &mut app, (743.0, 313.0), (743.0, 313.0));
    assert!(!app.ui_ephemeral.resource_panel_open);
}
