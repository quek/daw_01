//! Integration test: プラグインピッカーの上下キーカーソル選択 (daw_01 #057 wire / gui_01 Phase 86)。
//!
//! 検証する model 操作:
//! - 初期値は cursor = 0
//! - `MovePluginPickerCursor` で +/- 移動、`[0, visible.len()-1]` で clamp
//! - `SetPluginPickerQuery` で cursor が 0 にリセット
//! - `OpenPluginPicker` で cursor が 0 にリセット
//! - 空 visible での Move は no-op
//!
//! UI 側 (text_input の `nav` 読み取り、 list_view の selected ハイライト)
//! は visual なので smoke test ではなく手動確認 (CLAUDE.md run before commit)。

use std::sync::Arc;

use common::plugin_db::{PluginDatabase, PluginEntry};
use common::plugin_format::PluginFormat;
use common::protocol::{AudioCommand, PluginCommand};
use common::unreadable_plugin::{ScanProblem, UnreadablePlugin};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_ui_core::{FrameInput, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Primitive, Scene};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};

/// plugin DB と無関係に picker に常に並ぶ行: 内蔵の全種 (`NativeKind::ALL`、r.md #129 Q8) +
/// 「Parallel」 (r.md #110)。**種類を足したら自動で追従する** (数を手で書くと静かに古くなる)。
const BUILTIN_ENTRIES: usize = common::model::NativeKind::ALL.len() + 1;

fn make_plugin_db_with_n_instruments(n: usize) -> Arc<PluginDatabase> {
    let mut entries = Vec::with_capacity(n);
    for i in 0..n {
        entries.push(PluginEntry {
            id: format!("test.synth.{i}"),
            format: PluginFormat::Clap,
            name: format!("Synth {i}"),
            vendor: "Test".into(),
            version: "1.0".into(),
            features: vec!["instrument".into()],
            path: std::path::PathBuf::from(format!("C:/fake/synth_{i}.clap")),
            descriptor_index: 0,
            has_note_input: true,
            has_note_output: false,
            has_audio_output: true,
            // instrument: audio を生成するだけ → audio 入力なし。
            has_audio_input: false,
            has_video_input: false,
            has_video_output: false,
            has_embedded_gui: true,
        });
    }
    Arc::new(PluginDatabase::new(entries, None, 0))
}

fn build_app(
    n_instruments: usize,
) -> (
    AppData,
    UnboundedReceiver<AudioCommand>,
    UnboundedReceiver<PluginCommand>,
) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let mut app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        Some(make_plugin_db_with_n_instruments(n_instruments)),
        event_dispatcher,
        job_dispatcher,
        None,
        // app_dirs: None = 永続化なし。 実 ~/.local/share/daw_01/recent*.json を汚染しない。
        None,
        48_000, // (A1 r.md #8) test sample rate
    );
    app.cur.selection.selected_track_ids = vec![app.cur.song_doc.song().tracks[0].id];
    (app, audio_rx, plugin_rx)
}

#[test]
fn cursor_resets_to_zero_when_query_changes() {
    let (mut app, _, _) = build_app(5);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::MovePluginPickerCursor(1));
    app.handle_event(AppEvent::MovePluginPickerCursor(1));
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, 2);
    // クエリを入れると visible が再計算され cursor が 0 に戻る
    app.handle_event(AppEvent::SetPluginPickerQuery("synth".into()));
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, 0);
}

#[test]
fn cursor_resets_to_zero_when_picker_reopened() {
    let (mut app, _, _) = build_app(5);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::MovePluginPickerCursor(1));
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, 1);
    // 開き直す → cursor が 0 に戻る
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, 0);
}

#[test]
fn move_is_noop_when_visible_is_empty() {
    let (mut app, _, _) = build_app(0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    // 内蔵 4 種と 「Parallel」 は plugin が 0 件でも常に並ぶので、 何にも一致しないクエリで空にする。
    app.handle_event(AppEvent::SetPluginPickerQuery("zzz-no-match".into()));
    assert!(app.ui_ephemeral.plugin_picker_visible.is_empty());
    app.handle_event(AppEvent::MovePluginPickerCursor(1));
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, 0);
}

#[test]
fn large_delta_clamps_to_bounds() {
    let (mut app, _, _) = build_app(3);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::MovePluginPickerCursor(100));
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, BUILTIN_ENTRIES + 3 - 1); // visible.len() - 1
    app.handle_event(AppEvent::MovePluginPickerCursor(1));
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, BUILTIN_ENTRIES + 3 - 1, "下端で ↓ を押しても先頭へ回らない");

    app.handle_event(AppEvent::MovePluginPickerCursor(-100));
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, 0);
    app.handle_event(AppEvent::MovePluginPickerCursor(-1));
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, 0, "上端で ↑ を押しても末尾へ回らない");
}

/// ピッカーを 1 frame 描いて、出ている文字を返す。
fn picker_window() -> impl FnMut(&mut AppData, Vec<KeyEvent>) -> Vec<String> {
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    *host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
    let screen = PhysicalSize { width: 1000, height: 700 };
    move |app: &mut AppData, keyboard: Vec<KeyEvent>| -> Vec<String> {
        let mut scene = Scene::new();
        let input = FrameInput { keyboard, ..FrameInput::default() };
        host.frame(app, &mut scene, screen, input, |app, ui| daw_gui::view::plugin_picker::draw(app, ui, screen));
        let texts = scene.popup_primitives.iter().filter_map(|p| match p {
            Primitive::Glyph(g) => Some(g.text.to_string()),
            _ => None,
        });
        texts.collect()
    }
}

/// ↓ を押し続けて一覧の下端を越えても、カーソルの行が見えている。
#[test]
fn the_list_follows_the_cursor() {
    let (mut app, _, _) = build_app(60);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    let mut frame = picker_window();
    for _ in 0..3 {
        frame(&mut app, Vec::new());
    }
    for i in 0..40 {
        let key = KeyEvent { state: ElementState::Pressed, text: None, physical_key: PhysicalKey::ArrowDown, repeat: i > 0 };
        frame(&mut app, vec![key]);
    }
    let rows = frame(&mut app, Vec::new());
    assert_eq!(app.ui_ephemeral.plugin_picker_cursor, 40);
    let name = app.ui_ephemeral.plugin_picker_visible[40].name.to_string();
    assert!(rows.contains(&name), "{name} が見えていない: {rows:?}");
}

/// 前の走査で読めていた物は、今回読めなくても、普通の行のまま選べる。
#[test]
fn a_plugin_that_was_readable_before_stays_in_the_list() {
    let (mut app, _audio, _plugin) = build_app(1);
    let old = Arc::clone(app.ipc.plugin_db.as_ref().unwrap());
    let slow = old.entries().last().unwrap().clone();
    let hung = UnreadablePlugin {
        format: slow.format,
        path: slow.path.clone(),
        file: slow.path.clone(),
        stamp: None,
        problem: ScanProblem::Hung,
        ids: Vec::new(),
    };
    let mut again = PluginDatabase::default().with_unreadable(vec![hung]);
    again.inherit_unreadable(&old, &[]);
    *app.ipc.rescan_result.lock().unwrap() = Some(again);
    app.handle_event(AppEvent::PluginDbRescanCompleted);
    assert!(app.ui_ephemeral.status_message.contains("前に読めたときの内容で使います"), "{}", app.ui_ephemeral.status_message);
    let path = slow.path.to_string_lossy();
    let listed = app.ui_ephemeral.plugin_picker_entries.iter().filter(|e| e.id == slow.id || e.id == path);
    assert_eq!(listed.map(|e| e.unreadable).collect::<Vec<_>>(), [None]);
}

/// 探したときに読めなかった物は、種別で絞っていても一覧の最後に理由と並び、Enter を押しても載らず、閉じない。
#[test]
fn an_unreadable_plugin_is_listed_last_and_cannot_be_chosen() {
    let (mut app, _audio, mut plugin) = build_app(2);
    let broken = UnreadablePlugin {
        format: PluginFormat::Clap,
        path: "/fake/Broken.clap".into(),
        file: "/fake/Broken.clap".into(),
        stamp: None,
        problem: ScanProblem::Crashed,
        ids: Vec::new(),
    };
    *app.ipc.rescan_result.lock().unwrap() = Some(PluginDatabase::default().with_unreadable(vec![broken]));
    app.handle_event(AppEvent::PluginDbRescanCompleted);
    assert_eq!(app.ui_ephemeral.status_message, "読めなかったプラグイン: Broken (探す途中で落ちました)");
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SetPluginPickerQuery("i ".into()));
    app.handle_event(AppEvent::MovePluginPickerCursor(100));
    let mut frame = picker_window();
    for _ in 0..3 {
        frame(&mut app, Vec::new());
    }
    let rows = frame(&mut app, Vec::new());
    assert!(rows.contains(&"Broken".to_string()) && rows.contains(&"探す途中で落ちました".to_string()), "{rows:?}");
    assert_eq!(app.ui_ephemeral.plugin_picker_visible.last().unwrap().name, "Broken");

    let devices = app.cur.song_doc.song().tracks[0].devices.len();
    while plugin.try_recv().is_ok() {}
    let enter = KeyEvent { state: ElementState::Pressed, text: None, physical_key: PhysicalKey::Enter, repeat: false };
    frame(&mut app, vec![enter.clone()]);
    assert!(app.ui_ephemeral.is_plugin_picker_open);
    assert_eq!(app.cur.song_doc.song().tracks[0].devices.len(), devices);
    assert!(plugin.try_recv().is_err());

    // 対照: 同じ Enter で、読めた物は載って閉じる。
    app.handle_event(AppEvent::SetPluginPickerQuery("comp".into()));
    frame(&mut app, vec![enter]);
    assert!(!app.ui_ephemeral.is_plugin_picker_open);
    assert_eq!(app.cur.song_doc.song().tracks[0].devices.len(), devices + 1);
}

/// 末尾だけが違う長い名前は、切らずに全部見える。
#[test]
fn a_long_name_is_shown_to_its_end() {
    let (mut app, _, _) = build_app(1);
    let name = "LSP Sidechain Multiband Dynamics Processor LeftRight x8";
    let mut entry = app.ipc.plugin_db.as_ref().unwrap().entries()[0].clone();
    entry.name = name.into();
    *app.ipc.rescan_result.lock().unwrap() = Some(PluginDatabase::new(vec![entry], None, 0));
    app.handle_event(AppEvent::PluginDbRescanCompleted);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    let rows = picker_window()(&mut app, Vec::new());
    assert!(rows.contains(&name.to_string()), "{rows:?}");
}
