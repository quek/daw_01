//! Integration test: フォントピッカーの絞り込み + デフォルト行 + カーソル
//! (`docs/plan_font_picker.md`)。
//!
//! 検証する model 操作:
//! - `FontFamiliesLoaded` で visible 構築、 先頭にデフォルト行 (`""`)
//! - `SetFontPickerQuery` で絞り込み + デフォルト行は非表示
//! - 開いた直後はいまの書体の行を強調し、見える所まで送る。Enter なら変えずに閉じる
//! - `MoveFontPickerCursor` で `[0, visible.len()-1]` clamp
//!
//! ライブプレビューと確定 / 取り消しは `tests/app_state/subtitle_clips.rs`、各行の実フォント描画は目視。

use std::sync::Arc;

use common::model::{Clip, ClipContent, ClipKey, LaneRef, TextContent};
use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};

use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
use daw_ui_renderer::{Primitive, Scene};

fn build_app() -> (
    AppData,
    UnboundedReceiver<AudioCommand>,
    UnboundedReceiver<PluginCommand>,
) {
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
        // app_dirs: None = 永続化なし。 実 ~/.local/share/daw_01/recent*.json を汚染しない。
        None,
        48_000, // (A1 r.md #8) test sample rate
    );
    (app, audio_rx, plugin_rx)
}

/// 字幕を選んでピッカーを開いた app。
fn open_picker() -> AppData {
    open_picker_on("", families())
}

/// 書体 `font` の字幕を選んで、`families` の並ぶピッカーを開いた app。
fn open_picker_on(font: &str, families: Vec<String>) -> AppData {
    let (mut app, _, _) = build_app();
    app.handle_event(AppEvent::FontFamiliesLoaded(families));
    app.edit_song(|song| {
        let text = ClipContent::Text(TextContent { text: "字幕".into(), font_family: font.into(), ..TextContent::default() });
        let content_id = song.alloc_content(text, String::new());
        song.tracks[0].clips.push(Clip { id: 1, content_id, length_beats: 4.0, ..Clip::default() });
    });
    let lanes = vec![LaneRef::Track(app.cur.song_doc.song().tracks[0].id)];
    app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 4.0, lanes });
    app.handle_event(AppEvent::OpenFontPicker);
    app
}

fn cursor(app: &AppData) -> Option<usize> {
    app.font_picker_row()
}

fn visible(app: &AppData) -> Vec<&str> {
    app.cur.peph.font_picker.as_ref().unwrap().visible.iter().map(|f| &**f).collect()
}

fn families() -> Vec<String> {
    vec![
        "Arial".into(),
        "Times New Roman".into(),
        "Yu Gothic".into(),
    ]
}

#[test]
fn query_filters_and_drops_default_row() {
    let mut app = open_picker();
    // "Aria" は "Arial" にのみ一致 (case-insensitive)。
    app.handle_event(AppEvent::SetFontPickerQuery("Aria".into()));
    assert_eq!(visible(&app), ["Arial"]);
    assert_eq!(cursor(&app), Some(0));
    // 空クエリに戻すとデフォルト行 + 全件が復活。
    app.handle_event(AppEvent::SetFontPickerQuery(String::new()));
    assert_eq!(visible(&app), ["", "Arial", "Times New Roman", "Yu Gothic"]);
}

#[test]
fn cursor_clamps_within_visible() {
    let mut app = open_picker();
    app.handle_event(AppEvent::MoveFontPickerCursor(100));
    assert_eq!(cursor(&app), Some(3)); // 4 件 (default + 3) → max index 3
    app.handle_event(AppEvent::MoveFontPickerCursor(-100));
    assert_eq!(cursor(&app), Some(0));
}

/// 開いた直後と検索を空に戻した後は、いまの書体の行が強調され、Enter を押しても曲は変わらない。
#[test]
fn enter_before_choosing_keeps_the_font() {
    for (font, row) in [("Times New Roman", Some(2)), ("", Some(0)), ("Not Installed", None)] {
        let mut app = open_picker_on(font, families());
        let epoch = app.cur.song_doc.edit_epoch();
        assert_eq!(cursor(&app), row, "{font}");
        app.handle_event(AppEvent::SetFontPickerQuery("Aria".into()));
        app.handle_event(AppEvent::SetFontPickerQuery(String::new()));
        assert_eq!(cursor(&app), row, "{font}");
        app.handle_event(AppEvent::AcceptFontPicker);
        assert!(app.cur.peph.font_picker.is_none(), "{font}: 閉じる");
        assert_eq!(app.cur.song_doc.edit_epoch(), epoch, "{font}: 曲は変わらない");
    }
}

/// 矢印はいまの書体の行から動き (一覧に無ければ先頭の行から)、辿った行は Enter で確定する。
#[test]
fn arrows_start_from_the_current_font() {
    for (font, next) in [("Arial", "Times New Roman"), ("Not Installed", "")] {
        let mut app = open_picker_on(font, families());
        app.handle_event(AppEvent::MoveFontPickerCursor(1));
        app.handle_event(AppEvent::AcceptFontPicker);
        let key = ClipKey { track_id: app.cur.song_doc.song().tracks[0].id, clip_id: 1 };
        assert_eq!(app.clip_text(key).unwrap().font_family, next);
    }
}

const SCREEN: PhysicalSize = PhysicalSize { width: 800, height: 600 };

fn draw(host: &mut UiHost<AppData>, app: &mut AppData, pointer: PointerFrame, keyboard: Vec<KeyEvent>) -> Scene {
    let mut scene = Scene::new();
    let input = FrameInput { pointer, keyboard, ..FrameInput::default() };
    host.frame(app, &mut scene, SCREEN, input, |app, ui| daw_gui::view::font_picker::draw(app, ui, SCREEN));
    scene
}

/// 1 フレーム描いて、見えている `Font ...` の行の名前を返す。
fn frame(host: &mut UiHost<AppData>, app: &mut AppData, pos: (f32, f32), keyboard: Vec<KeyEvent>) -> Vec<String> {
    let scene = draw(host, app, PointerFrame { pos: Some(pos), ..PointerFrame::default() }, keyboard);
    let names = scene.popup_primitives.iter().filter_map(|p| match p {
        Primitive::Glyph(g) if g.text.starts_with("Font ") => Some(g.text.to_string()),
        _ => None,
    });
    names.collect()
}

/// 遠くにあるいまの書体の行まで一覧が送られ、止まっているマウスはその強調を奪わない。動かせば乗った行になる。
#[test]
fn the_current_font_is_scrolled_into_view_and_a_resting_pointer_does_not_steal_it() {
    let mut app = open_picker_on("Font 080", (0..100).map(|i| format!("Font {i:03}")).collect());
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    *host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
    let rest = (400.0, 300.0);
    let picker = app.cur.peph.font_picker.take();
    let mut rows = frame(&mut host, &mut app, rest, Vec::new());
    app.cur.peph.font_picker = picker;
    for _ in 0..4 {
        rows = frame(&mut host, &mut app, rest, Vec::new());
    }
    assert!(rows.iter().any(|name| name == "Font 080"), "{rows:?}");
    assert_eq!(cursor(&app), Some(81));
    assert!(app.cur.peph.font_picker.as_ref().unwrap().preview().is_none(), "開いただけでは絵を変えない");

    let down = KeyEvent { state: ElementState::Pressed, text: None, physical_key: PhysicalKey::ArrowDown, repeat: false };
    for _ in 0..3 {
        frame(&mut host, &mut app, rest, vec![down.clone()]);
        rows = frame(&mut host, &mut app, rest, Vec::new());
    }
    assert_eq!(cursor(&app), Some(84), "矢印の行をマウスの下の行が奪わない");
    assert!(rows.iter().any(|name| name == "Font 083"), "{rows:?}");

    frame(&mut host, &mut app, (400.0, 302.0), Vec::new());
    assert_ne!(cursor(&app), Some(84), "マウスを動かせば、乗った行になる");
}

/// 矢印の押しっぱなしで毎フレーム行が進んでも、最後の行まで一覧が付いてくる。view の Enter で確定する。
#[test]
fn holding_an_arrow_keeps_the_row_in_view_and_enter_commits_it() {
    let mut app = open_picker_on("Font 010", (0..100).map(|i| format!("Font {i:03}")).collect());
    let mut host: UiHost<AppData> = UiHost::no_redraw();
    *host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
    let away = (1.0, 1.0);
    let press = |physical_key, repeat| vec![KeyEvent { state: ElementState::Pressed, text: None, physical_key, repeat }];
    for _ in 0..3 {
        frame(&mut host, &mut app, away, Vec::new());
    }
    for i in 0..30 {
        frame(&mut host, &mut app, away, press(PhysicalKey::ArrowDown, i > 0));
    }
    let rows = frame(&mut host, &mut app, away, Vec::new());
    assert!(rows.iter().any(|name| name == "Font 040"), "{rows:?}");
    frame(&mut host, &mut app, away, press(PhysicalKey::Enter, false));
    let key = ClipKey { track_id: app.cur.song_doc.song().tracks[0].id, clip_id: 1 };
    assert_eq!(app.clip_text(key).unwrap().font_family, "Font 040");
}

/// 一覧の読み込みが後から終わっても、いまの書体の行に落ち着く (待つ間の矢印は「デフォルト」を選ばない)。
/// 検索に当たるものが無いときの Enter は、何も変えず閉じもしない。
#[test]
fn a_late_font_list_lands_on_the_current_font() {
    let mut app = open_picker_on("Yu Gothic", Vec::new());
    assert!(app.ui_ephemeral.font_picker_loading);
    app.handle_event(AppEvent::MoveFontPickerCursor(1));
    assert_eq!(cursor(&app), None);
    app.handle_event(AppEvent::FontFamiliesLoaded(families()));
    assert_eq!(cursor(&app), Some(3));
    app.handle_event(AppEvent::SetFontPickerQuery("zzz".into()));
    let epoch = app.cur.song_doc.edit_epoch();
    app.handle_event(AppEvent::AcceptFontPicker);
    assert!(app.cur.peph.font_picker.is_some());
    assert_eq!(app.cur.song_doc.edit_epoch(), epoch);
}

/// 書体の違う字幕をまとめて選んでいれば、いちばん早く始まる字幕の書体を強調する。すぐ Enter ならどれも変えない。
#[test]
fn a_mixed_selection_highlights_the_earliest_font() {
    let (mut app, _, _) = build_app();
    app.handle_event(AppEvent::FontFamiliesLoaded(families()));
    app.edit_song(|song| {
        for (id, start_beat, font) in [(1, 4.0, "Arial"), (2, 0.0, "Yu Gothic")] {
            let text = ClipContent::Text(TextContent { text: "字幕".into(), font_family: font.into(), ..TextContent::default() });
            let content_id = song.alloc_content(text, String::new());
            song.tracks[0].clips.push(Clip { id, content_id, start_beat, length_beats: 4.0, ..Clip::default() });
        }
    });
    let lanes = vec![LaneRef::Track(app.cur.song_doc.song().tracks[0].id)];
    app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 8.0, lanes });
    app.handle_event(AppEvent::OpenFontPicker);
    assert_eq!(cursor(&app), Some(3));
    let epoch = app.cur.song_doc.edit_epoch();
    app.handle_event(AppEvent::AcceptFontPicker);
    assert_eq!(app.cur.song_doc.edit_epoch(), epoch);
}

/// [`draw`] して、題名の左上を返す。`[押した, 押している, 離した]`。
fn title_at(host: &mut UiHost<AppData>, app: &mut AppData, pos: (f32, f32), [down, held, up]: [bool; 3], key: Option<PhysicalKey>) -> (f32, f32) {
    let pointer = PointerFrame { pos: Some(pos), primary_just_pressed: down, primary_just_released: up, primary_pressed: held, ..PointerFrame::default() };
    let keyboard = key.map(|physical_key| KeyEvent { state: ElementState::Pressed, text: None, physical_key, repeat: false });
    let scene = draw(host, app, pointer, keyboard.into_iter().collect());
    let title = scene.popup_primitives.iter().find_map(|p| match p {
        Primitive::Glyph(g) if &*g.text == "フォントを選ぶ" => Some((g.left, g.top)),
        _ => None,
    });
    title.expect("開いている")
}

/// タイトルの帯を掴んで動かすと、離した所に残る。押しただけでは位置を決めず、押したまま Esc なら元へ戻る。どの後も検索欄の矢印が効く。
#[test]
fn dragging_the_title_moves_the_dialog_and_keeps_the_keyboard() {
    const IDLE: [bool; 3] = [false; 3];
    const DOWN: [bool; 3] = [true, true, false];
    const HELD: [bool; 3] = [false, true, false];
    const UP: [bool; 3] = [false, false, true];
    let (grip, away) = ((300.0, 70.0), (200.0, 120.0));
    for what in ["動かす", "押しただけ", "速いクリック", "Esc"] {
        let mut app = open_picker();
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        *host.shortcut_map_mut() = daw_gui::view::shortcuts::daw_shortcut_map();
        frame(&mut host, &mut app, (1.0, 1.0), Vec::new());
        let from = title_at(&mut host, &mut app, grip, IDLE, None);
        let moved = (from.0 - 100.0, from.1 + 50.0);
        let mut run = |pos, buttons, key| title_at(&mut host, &mut app, pos, buttons, key);
        match what {
            "動かす" => {
                run(grip, DOWN, None);
                assert_eq!(run(away, HELD, None), moved, "掴んでいる間も付いてくる");
                run(away, UP, None);
            }
            "押しただけ" => {
                run(grip, DOWN, None);
                run(grip, UP, None);
            }
            "速いクリック" => {
                run(grip, [true, false, true], None);
            }
            _ => {
                run(grip, DOWN, None);
                run(away, HELD, None);
                assert_eq!(run(away, HELD, Some(PhysicalKey::Escape)), from, "取りやめる");
                run(away, UP, None);
            }
        }
        let rests = if what == "動かす" { moved } else { from };
        assert_eq!(run((1.0, 1.0), IDLE, None), rests, "{what}");
        run((1.0, 1.0), IDLE, Some(PhysicalKey::ArrowDown));
        assert_eq!(app.ui_prefs.font_picker_pos.is_some(), what == "動かす", "{what}: 覚える位置");
        assert_eq!(cursor(&app), Some(1), "{what}: 矢印が効く");
    }
}
