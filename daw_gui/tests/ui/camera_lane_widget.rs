//! カメラのレーンの帯の interaction (窓を出さない、`docs/plan_daw_screen_mv.md` §5.9)。
//!
//! 幾何: ruler=20px / Arranger 帯=18px / コードの帯=20px / **カメラの帯 y∈[58,78)**。横は `chord_band_widget.rs` と同じ
//! (1 拍 = 64px、snap 無効)。

#![allow(clippy::field_reassign_with_default)]

use std::sync::Arc;

use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_gui::event_camera::CameraEvent;
use daw_gui::state::RenameTarget;
use daw_gui::state::camera::CameraMode;
use daw_gui::widgets::arrangement::arrangement;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Rect, Scene};

const LAUNCHER_GRAB_W: f32 = 12.0;
const WIDGET_RECT: Rect = Rect { x: -LAUNCHER_GRAB_W, y: 0.0, w: 800.0 + LAUNCHER_GRAB_W, h: 600.0 };
const ZOOM: f32 = 64.0;
const Y: f32 = 68.0;

fn build_app() -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let mut app =
        AppData::new(audio_tx, plugin_tx, None, None, event_dispatcher, job_dispatcher, None, None, 48_000);
    app.cur.view.look.arrange_header_w = 0.0;
    app.cur.view.look.arrange_zoom_x = ZOOM;
    app.cur.view.look.arrange_scroll_beat = 0.0;
    app.cur.view.look.arrange_track_row_h = 50.0;
    app.cur.view.look.arrange_track_top = 0.0;
    app.cur.view.arrange_snap_enabled = false;
    app.cur.view.look.launcher_layout = common::model::LauncherLayout::ArrangerOnly;
    (app, audio_rx, plugin_rx)
}

fn m(ctrl: bool, shift: bool, alt: bool) -> Modifiers {
    Modifiers { ctrl, shift, alt, ..Modifiers::empty() }
}

fn none() -> Modifiers {
    m(false, false, false)
}

fn press(x: f32, y: f32, mods: Modifiers) -> PointerFrame {
    PointerFrame {
        pos: Some((x, y)),
        primary_just_pressed: true,
        primary_pressed: true,
        modifiers: mods,
        ..PointerFrame::default()
    }
}

fn hold(x: f32, y: f32, mods: Modifiers) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), primary_pressed: true, modifiers: mods, ..PointerFrame::default() }
}

fn release(x: f32, y: f32, mods: Modifiers) -> PointerFrame {
    PointerFrame { pos: Some((x, y)), primary_just_released: true, modifiers: mods, ..PointerFrame::default() }
}

fn drive(host: &mut UiHost<AppData>, app: &mut AppData, p: PointerFrame) {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: WIDGET_RECT.w as u32, height: WIDGET_RECT.h as u32 };
    let mut input = FrameInput::default();
    input.pointer = p;
    host.frame(app, &mut scene, screen, input, |app, ui| {
        let _ = arrangement(app, ui, WIDGET_RECT);
    });
}

fn drag(app: &mut AppData, from: (f32, f32), to: (f32, f32), mods: Modifiers) {
    let mut host = UiHost::no_redraw();
    drive(&mut host, app, press(from.0, from.1, mods));
    drive(&mut host, app, hold((from.0 + to.0) * 0.5, to.1, mods));
    drive(&mut host, app, hold(to.0, to.1, mods));
    drive(&mut host, app, release(to.0, to.1, mods));
}

/// 1 フレーム描いて寸法を入れてから、`beats` にショットを置く。
fn app_with_shots(beats: &[f64]) -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (mut app, a, p) = build_app();
    drive(&mut UiHost::no_redraw(), &mut app, PointerFrame::default());
    for &beat in beats {
        app.handle_event(AppEvent::Camera(CameraEvent::PutShot { beat: Some(beat) }));
    }
    assert_eq!(starts(&app), beats);
    (app, a, p)
}

fn starts(app: &AppData) -> Vec<f64> {
    app.cur.song_doc.song().camera.shots.iter().map(|s| s.start_beat).collect()
}

#[test]
fn dragging_a_shot_moves_its_cut_in_one_undo_step() {
    let (mut app, _a, _p) = app_with_shots(&[1.0, 4.0]);
    let depth = app.cur.song_doc.undo_depth();
    let left = app.cur.song_doc.song().camera.shots[1].look.left_beats + 4.0;
    // 箱の途中を掴んでも、動くのは頭。
    drag(&mut app, (5.0 * ZOOM, Y), (7.0 * ZOOM, Y), none());
    assert_eq!(starts(&app), [1.0, 6.0]);
    assert_eq!(app.cur.song_doc.undo_depth(), depth + 1);
    let shot = &app.cur.song_doc.song().camera.shots[1];
    assert!((shot.look.left_beats + 6.0 - left).abs() < 1e-9, "見せる場所は変わらない");
    // 前のショットを追い越せる。
    drag(&mut app, (6.5 * ZOOM, Y), (1.0 * ZOOM, Y), none());
    assert_eq!(starts(&app), [0.5, 1.0]);
}

#[test]
fn a_small_move_is_a_click_that_selects_and_delete_removes_it() {
    let (mut app, _a, _p) = app_with_shots(&[1.0, 4.0]);
    let depth = app.cur.song_doc.undo_depth();
    drag(&mut app, (2.0 * ZOOM, Y), (2.0 * ZOOM + 2.0, Y), none());
    assert_eq!(app.cur.song_doc.undo_depth(), depth, "動かない");
    let first = app.cur.song_doc.song().camera.shots[0].id;
    assert_eq!(app.cur.camera.selected, Some(first));
    app.delete_current_surface(false);
    assert_eq!(starts(&app), [4.0]);
    assert_eq!(app.cur.camera.selected, None);
}

#[test]
fn double_click_renames_a_shot_and_puts_one_before_the_first() {
    let (mut app, _a, _p) = app_with_shots(&[4.0]);
    let mut host = UiHost::no_redraw();
    let mut double = |app: &mut AppData, x: f32| {
        for p in [press(x, Y, none()), release(x, Y, none()), press(x, Y, none()), release(x, Y, none())] {
            drive(&mut host, app, p);
        }
    };
    double(&mut app, 2.0 * ZOOM);
    assert_eq!(starts(&app), [2.0, 4.0]);
    let id = app.cur.song_doc.song().camera.shots[1].id;
    double(&mut app, 5.0 * ZOOM);
    let target = RenameTarget::Shot(id);
    assert_eq!(app.cur.peph.inline_rename.as_ref().map(|r| r.target), Some(target));
    app.handle_event(AppEvent::RenameTextChanged { target, text: "サビ".into() });
    app.handle_event(AppEvent::CommitRename(target));
    assert_eq!(app.cur.song_doc.song().camera.shots[1].name, "サビ");
}

#[test]
fn a_hidden_lane_takes_no_clicks_and_keeps_the_shots() {
    let (mut app, _a, _p) = app_with_shots(&[1.0]);
    app.handle_event(AppEvent::Camera(CameraEvent::ToggleLane));
    drag(&mut app, (2.0 * ZOOM, Y), (4.0 * ZOOM, Y), none());
    assert_eq!(starts(&app), [1.0]);
}

/// 本体の画面全体に、キーを 1 つ押す。
fn key(host: &mut UiHost<AppData>, app: &mut AppData, physical_key: PhysicalKey, mods: Modifiers) {
    let screen = PhysicalSize { width: 1400, height: 900 };
    let down = KeyEvent { physical_key, state: ElementState::Pressed, repeat: false, text: None };
    let pointer = PointerFrame { modifiers: mods, ..PointerFrame::default() };
    for keyboard in [vec![down], vec![]] {
        let input = FrameInput { keyboard, pointer, ..FrameInput::default() };
        host.frame(app, &mut Scene::new(), screen, input, |app, ui| daw_gui::view::root::build_root(app, ui, screen));
    }
}

#[test]
fn shortcuts_put_shots_and_toggle_the_camera() {
    let (mut app, _a, _p) = build_app();
    let mut host = UiHost::no_redraw();
    *host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
    let c = PhysicalKey::Char('C');
    // 1 回目のフレームで寸法が入る。
    key(&mut host, &mut app, PhysicalKey::F(20), none());
    app.cur.transport.playhead_beat = Some(2.0);
    key(&mut host, &mut app, c, none());
    app.cur.transport.playhead_beat = Some(5.0);
    key(&mut host, &mut app, PhysicalKey::F(9), none());
    assert_eq!(starts(&app), [2.0, 5.0]);
    // 同じ時刻なら増えない。
    key(&mut host, &mut app, c, none());
    assert_eq!(starts(&app), [2.0, 5.0]);

    key(&mut host, &mut app, c, m(false, true, false));
    assert_eq!(app.cur.camera.mode, CameraMode::Following);
    key(&mut host, &mut app, PhysicalKey::F(10), none());
    assert_eq!(app.cur.camera.mode, CameraMode::Off);
    key(&mut host, &mut app, c, m(false, false, true));
    assert!(!app.cur.view.look.camera_lane);
}
