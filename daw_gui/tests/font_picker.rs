//! Integration test: フォントピッカーの絞り込み + デフォルト行 + カーソル
//! (`docs/plan_font_picker.md`)。
//!
//! 検証する model 操作:
//! - `FontFamiliesLoaded` で visible 構築、 先頭にデフォルト行 (`""`)
//! - `SetFontPickerQuery` で subsequence 絞り込み + デフォルト行は非表示
//! - `MoveFontPickerCursor` で `[0, visible.len()-1]` clamp
//!
//! ライブプレビューと確定 / 取り消しは `tests/app_state/subtitle_clips.rs`、各行の実フォント描画は目視。

use std::sync::Arc;

use common::model::{Clip, ClipContent, LaneRef, TextContent};
use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};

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
    let (mut app, _, _) = build_app();
    app.handle_event(AppEvent::FontFamiliesLoaded(families()));
    app.edit_song(|song| {
        let text = ClipContent::Text(TextContent { text: "字幕".into(), ..TextContent::default() });
        let content_id = song.alloc_content(text, String::new());
        song.tracks[0].clips.push(Clip { id: 1, content_id, length_beats: 4.0, ..Clip::default() });
    });
    let lanes = vec![LaneRef::Track(app.cur.song_doc.song().tracks[0].id)];
    app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 4.0, lanes });
    app.handle_event(AppEvent::OpenFontPicker);
    app
}

fn cursor(app: &AppData) -> usize {
    app.cur.peph.font_picker.as_ref().unwrap().cursor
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
fn loaded_families_show_with_default_row_first() {
    let app = open_picker();
    // query 空 → 先頭にデフォルト行 ("") + 全フォント。
    assert_eq!(visible(&app), ["", "Arial", "Times New Roman", "Yu Gothic"]);
    assert_eq!(cursor(&app), 0);
    assert!(!app.ui_ephemeral.font_picker_loading);
}

#[test]
fn query_filters_and_drops_default_row() {
    let mut app = open_picker();
    // "Aria" は "Arial" にのみ subsequence マッチ (case-insensitive)。
    app.handle_event(AppEvent::SetFontPickerQuery("Aria".into()));
    assert_eq!(visible(&app), ["Arial"]);
    assert_eq!(cursor(&app), 0);
    // 空クエリに戻すとデフォルト行 + 全件が復活。
    app.handle_event(AppEvent::SetFontPickerQuery(String::new()));
    assert_eq!(visible(&app), ["", "Arial", "Times New Roman", "Yu Gothic"]);
}

#[test]
fn cursor_clamps_within_visible() {
    let mut app = open_picker();
    app.handle_event(AppEvent::MoveFontPickerCursor(100));
    assert_eq!(cursor(&app), 3); // 4 件 (default + 3) → max index 3
    app.handle_event(AppEvent::MoveFontPickerCursor(-100));
    assert_eq!(cursor(&app), 0);
}
