//! 再生ループ (ON/OFF + 範囲) を「dirty は立てないが保存される」 session state
//! (`common::model::LoopRegion`) へ移したことの回帰テスト。
//!
//! 検証する挙動:
//! - **dirty を立てない**: ループ範囲 / ON-OFF をどう変えても `*` (未保存マーク) が
//!   付かず、undo 履歴も汚さない (= ズーム / スクロールと同じ扱い)。
//! - **engine には届く**: それでも `AudioCommand::SetLoop` は毎回送られる
//!   (「保存しない」 のではなく「Song の編集ではない」 だけ)。
//! - **時間への追従**: 時間を動かす編集では、`Song` の外に住むループ範囲と範囲選択も一緒に動く
//!   (動き方の規則は `common` の `loop_region_follows_the_time_it_covers`)。
//!
//! save / load 往復と旧 `.daw` からの移行は `common::project` 側のテストが持つ
//! (`loop_region_roundtrips_through_view_state` /
//! `legacy_song_loop_range_migrates_to_loaded_loop_region`)。

use std::sync::Arc;

use common::model::{LaneRef, LoopRegion, Section};
use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::event_section::SectionEvent;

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

/// audio へ送られた `SetLoop` のうち最後のものを取り出す。
fn last_set_loop(rx: &mut UnboundedReceiver<AudioCommand>) -> Option<LoopRegion> {
    let mut last = None;
    while let Ok(cmd) = rx.try_recv() {
        if let AudioCommand::SetLoop { project: _, region: r } = cmd {
            last = Some(r);
        }
    }
    last
}

/// (a) ループ範囲 / ON-OFF の変更は dirty を立てず、undo 履歴も増やさない。
/// それでも engine には毎回 `SetLoop` が届く。
#[test]
fn loop_changes_do_not_dirty_the_project() {
    let (mut app, mut audio_rx, _p) = build_app();
    app.cur.song_doc.mark_saved();
    assert!(!app.cur.song_doc.is_dirty(), "前提: 保存直後は clean");
    let undo_depth = app.cur.song_doc.undo_depth();

    app.handle_event(AppEvent::SetLoopRange { start: 4.0, end: 12.0 });
    assert!(!app.cur.song_doc.is_dirty(), "ループ範囲の変更で '*' が付いてはいけない");
    assert_eq!(
        last_set_loop(&mut audio_rx),
        Some(LoopRegion { enabled: false, start_beat: 4.0, end_beat: 12.0 }),
        "dirty にしないが engine へは届く"
    );

    app.handle_event(AppEvent::ToggleLoop);
    assert!(!app.cur.song_doc.is_dirty(), "ループ ON/OFF でも '*' が付いてはいけない");
    assert_eq!(
        last_set_loop(&mut audio_rx),
        Some(LoopRegion { enabled: true, start_beat: 4.0, end_beat: 12.0 })
    );

    assert_eq!(
        app.cur.song_doc.undo_depth(),
        undo_depth,
        "undo 履歴も汚さない (ループは Song の編集ではない)"
    );
}

/// 範囲を「未定義」 に戻す指定 (end <= start) は 0/0 の正規形に畳まれる
/// (engine 側 `effective_loop_bounds` が曲全体へフォールバックする形)。
#[test]
fn degenerate_loop_range_collapses_to_undefined() {
    let (mut app, _a, _p) = build_app();
    app.handle_event(AppEvent::SetLoopRange { start: 4.0, end: 12.0 });
    app.handle_event(AppEvent::SetLoopRange { start: 8.0, end: 8.0 });
    assert_eq!(app.cur.transport.loop_region.range(), None);
    assert_eq!(app.cur.transport.loop_region.start_beat, 0.0);
    assert_eq!(app.cur.transport.loop_region.end_beat, 0.0);
}

/// 手前のセクションを範囲ごと消すと、ループ範囲も範囲選択も、指していた中身と一緒に前へ詰まる。
#[test]
fn loop_and_selection_follow_the_time_they_cover() {
    let (mut app, mut audio_rx, _p) = build_app();
    app.edit_song(|song| {
        song.sections = vec![Section { id: 1, name: "A".to_string(), color: [0.5; 3], start_beat: 0.0, len_beats: 4.0 }];
    });
    let lanes = vec![LaneRef::Track(app.cur.song_doc.song().tracks[0].id)];
    app.handle_event(AppEvent::SetTimeSelection { start_beat: 8.0, end_beat: 10.0, lanes });
    app.handle_event(AppEvent::SetLoopRange { start: 4.0, end: 12.0 });

    app.handle_event(AppEvent::Section(SectionEvent::DeleteRange(1)));

    let region = app.cur.transport.loop_region;
    assert_eq!(region.range(), Some((0.0, 8.0)));
    assert_eq!(last_set_loop(&mut audio_rx), Some(region), "engine にも届く");
    assert_eq!(app.time_selection().map(|t| (t.start_beat, t.end_beat)), Some((4.0, 6.0)));
}
