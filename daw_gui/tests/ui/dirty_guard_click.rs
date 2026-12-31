//! `docs/plan_project_tabs.md` Q9: アプリ終了時の「全タブを順に保存確認」を **実ポインタ**で駆動する
//! 回帰網。
//!
//! 実機で「『保存せず終了』を押すと次のタブの確認が出ないまま止まる」が出た。event 直叩きの
//! テスト (`tests/app_state/project_tabs.rs`) は全部通るので、この層でしか捕まらない —
//! 原因はモーダルのボタンが `close_modal` を呼び、`Ui::modal` の close 検出が同じフレームに
//! `on_close` (= `DirtyGuardCancel`) を積んで、**次のタブ用に再武装した `dirty_guard` を
//! 消していた**こと。ここは `build_root` を合成 pointer で描き、ボタンを実際に click して
//! 次のタブの確認が立っていることまで見る。

use std::sync::Arc;

use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent, DirtyGuardAction};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::event_tabs::TabEvent;
use daw_gui::shutdown::QuitRequest;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::Scene;

const W: u32 = 1400;
const H: u32 = 900;

fn build_app() -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None,
        event_dispatcher,
        job_dispatcher,
        None,
        None,
        48_000,
    );
    (app, audio_rx, plugin_rx)
}

fn frame(host: &mut UiHost<AppData>, app: &mut AppData, input: FrameInput) -> Scene {
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: W, height: H };
    host.frame(app, &mut scene, screen, input, |app, ui| {
        daw_gui::view::root::build_root(app, ui, screen);
    });
    scene
}

fn frame_pointer(host: &mut UiHost<AppData>, app: &mut AppData, pointer: PointerFrame) {
    frame(host, app, FrameInput { pointer, ..FrameInput::default() });
}

fn click(host: &mut UiHost<AppData>, app: &mut AppData, x: f32, y: f32) {
    frame_pointer(
        host,
        app,
        PointerFrame {
            pos: Some((x, y)),
            primary_just_pressed: true,
            primary_pressed: true,
            ..PointerFrame::default()
        },
    );
    frame_pointer(
        host,
        app,
        PointerFrame {
            pos: Some((x, y)),
            primary_just_released: true,
            ..PointerFrame::default()
        },
    );
    // release で積んだ edit を反映させる idle frame。
    frame_pointer(host, app, PointerFrame { pos: Some((x, y)), ..PointerFrame::default() });
}

/// 「保存せず終了」ボタンの文字の上の 1 点。
fn discard_button(scene: &Scene) -> (f32, f32) {
    let label = scene.iter_glyphs().chain(scene.iter_popup_glyphs()).find(|g| g.text.starts_with("保存せず終了")).expect("ボタンの文字");
    (label.left + label.font_size, label.top + label.font_size * 0.5)
}

#[test]
fn 保存せず終了を押すと次の未保存タブの確認が続けて出る() {
    let (mut app, _audio_rx, _plugin_rx) = build_app();
    let mut host: UiHost<AppData> = UiHost::no_redraw();

    // A / B ともに未保存、C は clean でアクティブ。
    let a = app.pk();
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Tab(TabEvent::New));

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(app.pk(), a, "表示順の最初の未保存タブを前面に出す");
    assert_eq!(
        app.ui_ephemeral.dirty_guard,
        Some(DirtyGuardAction::Quit(QuitRequest::USER))
    );

    // モーダルを 1 フレーム描いてから、実際にボタンを click する。
    let scene = frame(&mut host, &mut app, FrameInput::default());
    let (x, y) = discard_button(&scene);
    click(&mut host, &mut app, x, y);

    assert_eq!(app.pk(), b, "次の未保存タブへ進む");
    assert_eq!(
        app.ui_ephemeral.dirty_guard,
        Some(DirtyGuardAction::Quit(QuitRequest::USER)),
        "次のタブの確認が立っている (close_modal 由来の Cancel に消されない)"
    );
    assert!(!app.shutdown.is_shutting_down(), "まだ終了しない");
    assert!(app.tab(a).unwrap().song_doc.is_dirty(), "未保存の印は、本当に終わるまで残す (取りやめても失わない)");

    // 2 つ目も「保存せず終了」→ 残りは clean なので終了シーケンスへ入る。
    frame(&mut host, &mut app, FrameInput::default());
    click(&mut host, &mut app, x, y);

    assert!(app.ui_ephemeral.dirty_guard.is_none(), "確認は残らない");
    assert!(app.shutdown.is_shutting_down(), "全タブ答え終わったら終了する");
}

/// 文字キーを 1 回押す (shortcut の登録は本番の表)。
fn press(host: &mut UiHost<AppData>, app: &mut AppData, c: char) {
    let key = KeyEvent {
        state: ElementState::Pressed,
        text: Some(c.to_ascii_lowercase().to_string()),
        physical_key: PhysicalKey::Char(c),
        repeat: false,
    };
    frame(host, app, FrameInput { keyboard: vec![key], ..FrameInput::default() });
    frame(host, app, FrameInput::default());
}

#[test]
fn 保存の確認は_y_と_n_で答えられる() {
    let (mut app, _audio_rx, _plugin_rx) = build_app();
    let mut host: UiHost<AppData> =
        UiHost::no_redraw().with_shortcut_map(daw_gui::view::shortcuts::daw_shortcut_map());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.daw01");

    // A は保存先あり、B は未保存の新規。
    let a = app.pk();
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.cur.song_doc.normalize(|_| {});

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(app.pk(), a);
    frame(&mut host, &mut app, FrameInput::default());

    press(&mut host, &mut app, 'Y');
    assert!(path.exists(), "Y で保存される");
    assert_eq!(app.pk(), b, "保存して次の未保存タブへ進む");
    assert!(app.ui_ephemeral.dirty_guard.is_some());
    assert!(!app.shutdown.is_shutting_down());

    press(&mut host, &mut app, 'N');
    assert!(app.ui_ephemeral.dirty_guard.is_none());
    assert!(app.shutdown.is_shutting_down(), "N で保存せず終了へ進む");
}

/// 検索欄にフォーカスのある picker を開いたまま終了しようとしても、Y / N が検索欄へ文字として入らない。
#[test]
fn 検索欄を開いたままでも_n_で答えられる() {
    let (mut app, _audio_rx, _plugin_rx) = build_app();
    let mut host: UiHost<AppData> =
        UiHost::no_redraw().with_shortcut_map(daw_gui::view::shortcuts::daw_shortcut_map());
    app.cur.song_doc.normalize(|_| {});
    app.ui_ephemeral.is_plugin_picker_open = true;
    frame(&mut host, &mut app, FrameInput::default());
    press(&mut host, &mut app, 'A');
    assert_eq!(app.ui_ephemeral.plugin_picker_query, "a", "前提: 検索欄が文字を受けている");

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    frame(&mut host, &mut app, FrameInput::default());
    press(&mut host, &mut app, 'N');
    assert_eq!(app.ui_ephemeral.plugin_picker_query, "a", "検索欄へは入らない");
    assert!(app.shutdown.is_shutting_down(), "N で終了へ進む");
}

/// 「保存した時点に戻す」の確認は Y で戻り、N ではやめる (「保存せず〜」の N と違い、変更を捨てない)。
#[test]
fn 保存した時点に戻す確認は_y_で戻り_n_でやめる() {
    let (mut app, _audio_rx, _plugin_rx) = build_app();
    let mut host: UiHost<AppData> =
        UiHost::no_redraw().with_shortcut_map(daw_gui::view::shortcuts::daw_shortcut_map());
    let dir = tempfile::tempdir().unwrap();
    app.cur.song_doc.file_path = Some(dir.path().join("a.daw"));
    app.handle_event(AppEvent::Save);
    let saved = app.cur.song_doc.song().bpm;
    app.edit_song(|song| song.bpm = saved + 10.0);

    for (key, bpm) in [('N', saved + 10.0), ('Y', saved)] {
        app.handle_event(AppEvent::Tab(TabEvent::Revert));
        frame(&mut host, &mut app, FrameInput::default());
        press(&mut host, &mut app, key);
        assert!(app.ui_ephemeral.dirty_guard.is_none(), "{key}");
        assert_eq!(app.cur.song_doc.song().bpm, bpm, "{key}");
    }
}
