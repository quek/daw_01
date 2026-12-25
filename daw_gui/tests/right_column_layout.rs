//! 右カラムの段 (アレンジ / Mixer / エディタ、`view::right_column`) が `build_root` の 1 フレームで実際に並ぶか。
//! 段の高さの算術は `right_column` の単体テストが持つ。ここは root の配線 (どの段に何を描くか) を Scene で見る。
//! 描画結果は `target/theme_shots/right_column_*.png` に残る (配置を目で見るため。GPU adapter が無ければ書かない)。

use std::sync::Arc;

use common::model::{EditorTab, PanelLayout};
use common::protocol::PluginCommand;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher};
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::{OffscreenRenderer, Rect, Scene};

const W: u32 = 1400;
const H: u32 = 1000;
/// `mixer_strips.rs` の strip 幅。
const STRIP_WIDTH: f32 = 80.0;

fn build_app() -> AppData {
    let (audio_tx, _audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx): (_, UnboundedReceiver<PluginCommand>) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let mut app = AppData::new(audio_tx, plugin_tx, None, None, event_dispatcher, job_dispatcher, None, None, 48_000);
    std::mem::forget(plugin_rx);
    while app.track_mix().len() < 3 {
        app.handle_event(AppEvent::AddInstrumentTrack);
    }
    app
}

/// 1 フレーム描く (出た Edit は適用しない)。
fn frame(app: &AppData, name: &str) -> Scene {
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: W, height: H };
    host.frame_to_edits(app, &mut scene, screen, FrameInput::default(), |app, ui| {
        daw_gui::view::root::build_root(app, ui, screen);
    });
    save_png(&scene, name);
    scene
}

/// 1 フレーム描いて、出た Edit を適用する。
fn frame_applied(app: &mut AppData) {
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: W, height: H };
    let edits = host.frame_to_edits(app, &mut scene, screen, FrameInput::default(), |app, ui| {
        daw_gui::view::root::build_root(app, ui, screen);
    });
    for e in edits {
        e.apply(app);
    }
}

fn save_png(scene: &Scene, name: &str) {
    if let Ok(mut renderer) = OffscreenRenderer::new(W, H)
        && let Ok(rgba) = renderer.render_to_rgba(scene)
    {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/theme_shots");
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = image::save_buffer(dir.join(format!("right_column_{name}.png")), &rgba, W, H, image::ColorType::Rgba8);
        }
    }
}

/// Mixer のストリップの背景 (幅 80px、背の高い矩形)。同じ幅の矩形は右のマスターパネルにもあるので、`app` の
/// トラック数ぶんを左から取る。
fn strips(scene: &Scene, n: usize) -> Vec<Rect> {
    let mut v: Vec<Rect> = scene
        .iter_rects()
        .filter(|r| (r.rect.w - STRIP_WIDTH).abs() < 0.01 && r.rect.h > 100.0)
        .map(|r| r.rect)
        .collect();
    v.sort_by(|a, b| a.x.total_cmp(&b.x));
    v.dedup_by(|a, b| (a.x - b.x).abs() < 0.5);
    v.truncate(n);
    v
}

fn glyph_tops(scene: &Scene, text: &str) -> Vec<f32> {
    scene.iter_glyphs().filter(|g| g.text.as_ref() == text).map(|g| g.top).collect()
}

/// 1 フレーム描いて Edit を適用する (ポインタ付き、ホストは持ち越す)。
fn drive(host: &mut UiHost<AppData>, app: &mut AppData, pointer: PointerFrame) -> Scene {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: W, height: H };
    let input = FrameInput { pointer, ..FrameInput::default() };
    let edits = host.frame_to_edits(app, &mut scene, screen, input, |app, ui| {
        daw_gui::view::root::build_root(app, ui, screen);
    });
    for e in edits {
        e.apply(app);
    }
    scene
}

fn press(p: (f32, f32)) -> PointerFrame {
    PointerFrame { pos: Some(p), primary_just_pressed: true, primary_pressed: true, ..PointerFrame::default() }
}

fn hold(p: (f32, f32)) -> PointerFrame {
    PointerFrame { pos: Some(p), primary_pressed: true, ..PointerFrame::default() }
}

fn release(p: (f32, f32)) -> PointerFrame {
    PointerFrame { pos: Some(p), primary_just_released: true, ..PointerFrame::default() }
}

fn hover(p: (f32, f32)) -> PointerFrame {
    PointerFrame { pos: Some(p), ..PointerFrame::default() }
}

/// 段の境目 (高さ 6px、右カラムの幅、境目の地の色) の中央。上から順に。
fn handle_centers(scene: &Scene, app: &AppData) -> Vec<(f32, f32)> {
    let border = app.theme.core.border;
    let mut v: Vec<(f32, f32)> = scene
        .iter_rects()
        .filter(|r| (r.rect.h - 6.0).abs() < 0.01 && r.rect.w > 300.0 && r.fill == border)
        .map(|r| (r.rect.x + r.rect.w * 0.5, r.rect.y + 3.0))
        .collect();
    v.sort_by(|a, b| a.1.total_cmp(&b.1));
    v
}

fn both_open() -> PanelLayout {
    PanelLayout { mixer_open: true, editor_open: true, mixer_frac: 0.3, editor_frac: 0.3, ..PanelLayout::default() }
}

/// アレンジの下の境目を少しずつ上端まで引いて畳んでも、覚えている段の高さは掴んだときのまま (戻したとき元の
/// 高さで開く)。
#[test]
fn dragging_up_to_collapse_keeps_the_remembered_heights() {
    let mut app = build_app();
    app.cur.view.look.panels = both_open();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let scene = drive(&mut host, &mut app, hover((2.0, 2.0)));
    let handles = handle_centers(&scene, &app);
    assert_eq!(handles.len(), 2, "境目が 2 本: {handles:?}");
    let (x, y) = handles[0];
    drive(&mut host, &mut app, press((x, y)));
    let mut cur = y;
    while cur > 80.0 {
        cur -= 40.0;
        drive(&mut host, &mut app, hold((x, cur)));
    }
    drive(&mut host, &mut app, release((x, cur)));
    let p = app.cur.view.look.panels;
    assert!(p.arrangement_collapsed, "上端まで引いたら畳む: {p:?}");
    assert_eq!((p.mixer_frac, p.editor_frac), (0.3, 0.3), "覚えている高さは掴んだときのまま");
}

/// 畳んだ状態 (境目は右カラムの上端) から引き下ろすと、境目はポインタに付いて動き、アレンジが戻る。
#[test]
fn dragging_down_from_collapsed_follows_the_pointer() {
    let mut app = build_app();
    app.cur.view.look.panels = PanelLayout { arrangement_collapsed: true, ..both_open() };
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let scene = drive(&mut host, &mut app, hover((2.0, 2.0)));
    let (x, y) = handle_centers(&scene, &app)[0];
    drive(&mut host, &mut app, press((x, y)));
    drive(&mut host, &mut app, hold((x, y + 150.0)));
    drive(&mut host, &mut app, hold((x, y + 300.0)));
    drive(&mut host, &mut app, release((x, y + 300.0)));
    assert!(!app.cur.view.look.panels.arrangement_collapsed);
    let scene = drive(&mut host, &mut app, hover((2.0, 2.0)));
    let moved = handle_centers(&scene, &app)[0].1;
    assert!((moved - (y + 300.0)).abs() < 1.0, "境目はポインタの位置 ({} → {moved})", y + 300.0);
}

/// 動かさずに境目を押して離しただけでは、段の高さの記憶は変わらない (高さが足りずに縮めて描いている段でも)。
#[test]
fn pressing_a_handle_without_moving_changes_nothing() {
    let mut app = build_app();
    app.cur.view.look.panels = PanelLayout { mixer_frac: 0.6, editor_frac: 0.5, ..both_open() };
    let before = app.cur.view.look.panels;
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let scene = drive(&mut host, &mut app, hover((2.0, 2.0)));
    for at in handle_centers(&scene, &app) {
        drive(&mut host, &mut app, press(at));
        drive(&mut host, &mut app, release(at));
        assert_eq!(app.cur.view.look.panels, before, "{at:?} を押しただけ");
    }
}

/// 境目を掴んだまま段が閉じても、離した後に段を開き直したとき境目はポインタに付いてこない。
#[test]
fn a_handle_released_while_hidden_does_not_follow_the_pointer() {
    let mut app = build_app();
    app.cur.view.look.panels = both_open();
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    let scene = drive(&mut host, &mut app, hover((2.0, 2.0)));
    let (x, y) = handle_centers(&scene, &app)[1];
    drive(&mut host, &mut app, press((x, y)));
    drive(&mut host, &mut app, hold((x, y - 30.0)));
    app.handle_event(AppEvent::ToggleEditorPanel);
    drive(&mut host, &mut app, hold((x, y - 30.0)));
    drive(&mut host, &mut app, release((x, y - 30.0)));
    app.handle_event(AppEvent::ToggleEditorPanel);
    drive(&mut host, &mut app, hover((x, y - 30.0)));
    let settled = app.cur.view.look.panels;
    for dy in [60.0, 120.0] {
        drive(&mut host, &mut app, hover((x, y - dy)));
    }
    assert_eq!(app.cur.view.look.panels, settled, "押していないのに境目が付いてこない");
}

/// クリップを開いてエディタの段を出しても Mixer は残り、エディタはその下に出る (Bitwig / Live と同じ)。
/// Mixer のフェーダーの長さは変わらない (高さはアレンジから取る)。
#[test]
fn opening_the_editor_keeps_the_mixer_above_it() {
    let mut app = build_app();
    app.cur.view.look.panels = PanelLayout { mixer_open: true, editor_open: false, ..PanelLayout::default() };
    let n = app.track_mix().len();
    let before = strips(&frame(&app, "mixer"), n);
    assert_eq!(before.len(), n, "Mixer のストリップが出る: {before:?}");
    assert!(glyph_tops(&frame(&app, "mixer"), "Piano Roll").is_empty(), "エディタの段は閉じている");

    app.handle_event(AppEvent::SelectEditorTab(EditorTab::Clip));
    let scene = frame(&app, "mixer_editor");
    let after = strips(&scene, n);
    assert_eq!(after.len(), n, "エディタを開いても Mixer は残る: {after:?}");
    assert!((after[0].h - before[0].h).abs() < 0.5, "フェーダーの長さは変わらない ({} → {})", before[0].h, after[0].h);
    let tab = glyph_tops(&scene, "Piano Roll");
    assert_eq!(tab.len(), 1, "エディタの段のタブ: {tab:?}");
    assert!(tab[0] > after[0].y + after[0].h, "エディタは Mixer の下 (タブ {}、ストリップの下端 {})", tab[0], after[0].y + after[0].h);
}

/// アレンジを畳むとアレンジは描かれず (スナップのツールバーが消える)、Mixer が上へ伸びる。アレンジの widget が
/// 毎フレーム書き直していたポインタ直下の状態 / 帯の rect は空になる (古い値で S / R / X / 貼り付けの宛先が、
/// もう見えない場所を指さない)。
#[test]
fn collapsing_the_arrangement_gives_its_room_to_the_mixer() {
    let mut app = build_app();
    app.cur.view.look.panels = PanelLayout { mixer_open: true, editor_open: false, ..PanelLayout::default() };
    let n = app.track_mix().len();
    let shown = frame(&app, "arrangement_shown");
    assert!(!glyph_tops(&shown, "Snap").is_empty(), "前提: アレンジのツールバーが出ている");
    let before = strips(&shown, n);

    app.handle_event(AppEvent::ToggleArrangementCollapsed);
    let scene = frame(&app, "arrangement_collapsed");
    assert!(glyph_tops(&scene, "Snap").is_empty(), "畳んだアレンジは描かない");
    let after = strips(&scene, n);
    assert_eq!(after.len(), n);
    assert!(after[0].h > before[0].h + 100.0, "Mixer が上へ伸びる ({} → {})", before[0].h, after[0].h);

    // 畳む前にポインタがアレンジの上に居た状態を作ってから、畳んだフレームを回す。
    let track = app.track_mix()[0].track_id;
    app.cur.peph.arrange_hovered_track = Some(track);
    app.cur.peph.launcher_pane_rect = Rect { x: 400.0, y: 200.0, w: 300.0, h: 300.0 };
    frame_applied(&mut app);
    assert_eq!(app.cur.peph.arrange_hovered_track, None, "S の宛先が残らない");
    assert!(app.cur.peph.launcher_pane_rect.w <= 0.0, "ランチャー帯の rect が残らない");
}
