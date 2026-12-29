//! `docs/plan_project_tabs.md` §5.7: プロジェクトタブの状態機械 (コマンド / イベント層)。
//!
//! タブの生死とガード (New / Open / Close / Quit の確認順) は `dirty_guard.rs` が持つ。
//! ここはそれ以外 — 切替 / 巡回 / 並べ替え / 編集の独立 / 背景タブ宛 IPC event の配送 /
//! engine への project 宛 command / 上限 / ドラッグ中の Ctrl+Tab 保留。

use common::audio_bridge::MAX_PROJECTS;
use common::protocol::{AudioCommand, CellPress, DeviceAddr, PluginCommand, PluginEvent, ProjectKey};

use daw_gui::app::{AppData, AppEvent, DirtyGuardAction, FileDialogKind};
use daw_gui::event_tabs::TabEvent;
use daw_gui::event_device::DeviceEvent;
use daw_gui::shutdown::QuitRequest;
use daw_gui::state::ui_ephemeral::GuardAfterSave;

use super::support::{self, drain, load_instrument};

#[test]
fn startup_opens_the_first_project_and_scopes_it() {
    let (app, mut audio_rx, _plugin_rx, _d) = support::build_app();
    let sent = drain(&mut audio_rx);
    let first = app.pk();
    assert!(
        sent.iter().any(|c| matches!(c, AudioCommand::OpenProject { project } if *project == first)),
        "engine slot for the first tab: {sent:?}"
    );
    assert!(
        sent.iter().any(|c| matches!(c, AudioCommand::SetScopeProject { project } if *project == first)),
        "scope (meters / sampler master) follows the first tab: {sent:?}"
    );
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.tabs.order, vec![first]);
}

#[test]
fn new_tab_opens_engine_slot_and_switch_sends_scope() {
    let (mut app, mut audio_rx, _plugin_rx, _d) = support::build_app();
    let a = app.pk();
    let _ = drain(&mut audio_rx);

    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    assert_ne!(a, b);
    let sent = drain(&mut audio_rx);
    assert!(
        sent.iter().any(|c| matches!(c, AudioCommand::OpenProject { project } if *project == b)),
        "OpenProject for the new tab: {sent:?}"
    );
    assert!(
        sent.iter().any(|c| matches!(c, AudioCommand::SetScopeProject { project } if *project == b)),
        "scope moves to the new tab: {sent:?}"
    );

    app.handle_event(AppEvent::Tab(TabEvent::Switch(a)));
    assert_eq!(app.pk(), a);
    let sent = drain(&mut audio_rx);
    assert!(
        sent.iter().any(|c| matches!(c, AudioCommand::SetScopeProject { project } if *project == a)),
        "scope follows the switch: {sent:?}"
    );
    assert!(
        !sent.iter().any(|c| matches!(c, AudioCommand::OpenProject { .. })),
        "switching does not re-open anything: {sent:?}"
    );
}

#[test]
fn next_prev_cycle_through_the_display_order() {
    let (mut app, _a, _p, _d) = support::build_app();
    let a = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let c = app.pk();
    assert_eq!(app.tabs.order, vec![a, b, c]);

    app.handle_event(AppEvent::Tab(TabEvent::Next));
    assert_eq!(app.pk(), a, "wraps from the last to the first");
    app.handle_event(AppEvent::Tab(TabEvent::Next));
    assert_eq!(app.pk(), b);
    app.handle_event(AppEvent::Tab(TabEvent::Prev));
    assert_eq!(app.pk(), a);
    app.handle_event(AppEvent::Tab(TabEvent::Prev));
    assert_eq!(app.pk(), c, "wraps from the first to the last");
}

#[test]
fn move_reorders_without_changing_the_active_tab() {
    let (mut app, _a, _p, _d) = support::build_app();
    let a = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let c = app.pk();

    app.handle_event(AppEvent::Tab(TabEvent::Move { key: c, to: 0 }));
    assert_eq!(app.tabs.order, vec![c, a, b]);
    assert_eq!(app.pk(), c, "active tab unchanged");
    app.handle_event(AppEvent::Tab(TabEvent::Move { key: a, to: 5 }));
    assert_eq!(app.tabs.order, vec![c, b, a], "clamped to the end");
    app.handle_event(AppEvent::Tab(TabEvent::Next));
    assert_eq!(app.pk(), b, "Next follows the new order");
}

#[test]
fn edits_and_undo_stay_inside_their_tab() {
    let (mut app, _a, _p, _d) = support::build_app();
    let a = app.pk();
    app.edit_song(|song| song.bpm = 99.0);
    assert!(app.cur.song_doc.is_dirty());

    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    assert!(!app.cur.song_doc.is_dirty(), "the new tab starts clean");
    assert!(!app.cur.song_doc.can_undo(), "the new tab has no history");
    app.handle_event(AppEvent::Undo);
    assert_eq!(app.cur.song_doc.song().bpm, 120.0, "undo on B does nothing to B");
    assert_eq!(app.tab(a).unwrap().song_doc.song().bpm, 99.0, "undo on B does not touch A");

    app.handle_event(AppEvent::Tab(TabEvent::Switch(a)));
    app.handle_event(AppEvent::Undo);
    assert_eq!(app.cur.song_doc.song().bpm, 120.0, "A's own undo reverts A");
    assert_eq!(app.tab(b).unwrap().song_doc.song().bpm, 120.0);
}

#[test]
fn plugin_events_for_a_background_tab_land_in_that_tab() {
    let (mut app, _a, mut plugin_rx, _d) = support::build_app();
    let a = app.pk();
    // A に synth を積む (SetSlotPlugin は A の住所で出る)。
    let track_id = app.cur.song_doc.song().tracks[0].id;
    support::select_track_single(&mut app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb {
        id: "test.synth".into(),
        keep_open: false,
        open_gui: false,
    });
    let device_id = daw_gui::app::device_id_at(app.cur.song_doc.song(), track_id, 0).unwrap();
    let generation = app.cur.pipc.pending_plugin_loads[&device_id].generation;
    let sent = drain(&mut plugin_rx);
    assert!(
        sent.iter().any(|m| matches!(
            m,
            PluginCommand::SetSlotPlugin { device, .. } if *device == DeviceAddr::new(a, device_id)
        )),
        "SetSlotPlugin carries tab A's address: {sent:?}"
    );

    // B をアクティブにしてから、A 宛の load 完了が届く。
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoaded {
        device: DeviceAddr::new(a, device_id),
        token: common::protocol::InstanceToken(7),
        id: "test.synth".into(),
        name: "test.synth".into(),
        shmem_id: String::new(),
        state_load_error: None,
        aux_output_count: 0,
        aux_input_count: 0,
        ports: None,
        generation,
    }));
    assert_eq!(app.pk(), b, "delivery does not switch the active tab");
    assert!(app.cur.pipc.loaded_devices.is_empty(), "B's ledger untouched");
    let a_state = app.tab(a).unwrap();
    assert!(a_state.pipc.loaded_devices.contains_key(&device_id), "A's ledger got the device");
    assert!(a_state.pipc.pending_plugin_loads.is_empty(), "A's pending load resolved");

    // 閉じたタブ宛 (もう居ない key) は捨てる (panic せず、誰にも入らない)。
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginUnloaded {
        device: DeviceAddr::new(ProjectKey(999), device_id),
    }));
    assert!(app.tab(a).unwrap().pipc.loaded_devices.contains_key(&device_id));
}

#[test]
fn closing_a_tab_unloads_its_project_from_both_children() {
    let (mut app, mut audio_rx, mut plugin_rx, _d) = support::build_app();
    load_instrument(&mut app);
    app.cur.song_doc.mark_saved(); // clean → 確認なしで閉じる
    let a = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    let _ = drain(&mut audio_rx);
    let _ = drain(&mut plugin_rx);

    app.handle_event(AppEvent::Tab(TabEvent::Close(a)));

    assert_eq!(app.tabs.order, vec![b]);
    assert_eq!(app.pk(), b);
    let audio = drain(&mut audio_rx);
    assert!(
        audio.iter().any(|c| matches!(c, AudioCommand::CloseProject { project } if *project == a)),
        "engine slot released: {audio:?}"
    );
    assert!(
        audio.iter().any(|c| matches!(c, AudioCommand::ClosePluginShmem { project, .. } if *project == a)),
        "A's plugin shmem closed before unload: {audio:?}"
    );
    let plugin = drain(&mut plugin_rx);
    assert!(
        plugin.iter().any(|m| matches!(m, PluginCommand::UnloadProject { project } if *project == a)),
        "host drops A's instances: {plugin:?}"
    );
    assert!(app.ui_ephemeral.retained_state_to_drop.contains(&a), "widget state scheduled for drop");
}

#[test]
fn closing_the_active_tab_moves_to_the_right_neighbour() {
    let (mut app, _a, _p, _d) = support::build_app();
    let a = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let c = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Switch(b)));

    app.handle_event(AppEvent::Tab(TabEvent::Close(b)));
    assert_eq!(app.tabs.order, vec![a, c]);
    assert_eq!(app.pk(), c, "the tab to the right becomes active");

    app.handle_event(AppEvent::Tab(TabEvent::Close(c)));
    assert_eq!(app.pk(), a, "wraps to the first");
}

#[test]
fn tab_limit_refuses_the_33rd_tab() {
    let (mut app, _a, _p, _d) = support::build_app();
    for _ in 1..MAX_PROJECTS {
        app.handle_event(AppEvent::Tab(TabEvent::New));
    }
    assert_eq!(app.tabs.len(), MAX_PROJECTS);
    let last = app.pk();
    app.ui_ephemeral.status_message.clear();

    app.handle_event(AppEvent::Tab(TabEvent::New));

    assert_eq!(app.tabs.len(), MAX_PROJECTS, "no 33rd tab");
    assert_eq!(app.pk(), last, "active tab unchanged");
    assert!(!app.ui_ephemeral.status_message.is_empty(), "the refusal is explained");
}

#[test]
fn flush_all_song_sync_sends_each_tab_under_its_own_key() {
    let (mut app, mut audio_rx, _p, _d) = support::build_app();
    let a = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    let _ = drain(&mut audio_rx);

    app.flush_all_song_sync();

    let sent = drain(&mut audio_rx);
    for key in [a, b] {
        assert!(
            sent.iter().any(|c| matches!(c, AudioCommand::LoadSong { project, .. } if *project == key)),
            "LoadSong for {key:?}: {sent:?}"
        );
    }
    // 変化が無ければ次は何も送らない (タブごとの epoch)。
    app.flush_all_song_sync();
    assert!(drain(&mut audio_rx).is_empty(), "no re-send without edits");
}

#[test]
fn quit_asks_each_dirty_tab_in_display_order() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _a, _p, _d) = support::build_app();
    let a = app.pk();
    app.cur.song_doc.file_path = Some(dir.path().join("a.daw"));
    app.cur.song_doc.normalize(|_| {}); // A: dirty
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.cur.song_doc.normalize(|_| {}); // B: dirty
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let c = app.pk(); // C: clean, active

    app.handle_event(AppEvent::Quit(QuitRequest::USER));

    assert_eq!(app.pk(), a, "first dirty tab is brought forward");
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));
    assert!(!app.shutdown.is_shutting_down());

    // A: 保存して終了 → 次の未保存 (B) を聞く。
    app.handle_event(AppEvent::DirtyGuardSave);
    assert!(dir.path().join("a.daw").exists(), "A saved");
    assert_eq!(app.pk(), b, "then B is brought forward");
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));
    assert!(!app.shutdown.is_shutting_down());

    // B: 保存せず終了 → B の変更は捨てられ、C は clean なので終了へ。
    app.handle_event(AppEvent::DirtyGuardDiscard);
    assert!(app.shutdown.is_shutting_down(), "all tabs resolved → shutdown");
    assert!(app.tabs.order.contains(&b), "終了時はタブを畳まない (捨てるのは変更だけ)");
    assert!(!app.tab(b).unwrap().song_doc.is_dirty(), "discarded tab is no longer asked about");
    assert!(app.tabs.order.contains(&c));
}

/// 「保存せず終了」 でタブを **閉じて** 次へ進む実装だと、書き出し中のタブは閉じるのを
/// 拒否されて dirty が残り、`continue_quit` が同じタブを永久に聞き続ける (答えても終われない)。
/// 捨てると決めたタブは dirty を落とすだけにして、この無限ループを構造的に消す。
#[test]
fn quit_discard_on_an_exporting_tab_does_not_loop() {
    let (mut app, _a, _p, _d) = support::build_app();
    let busy = app.pk();
    app.cur.song_doc.normalize(|_| {});
    // 書き出し中 (= 閉じるのを拒否されるタブ)。
    app.cur.transport.export_stage = Some(daw_gui::app::ExportStage::AudioRender { done: 0, total: 1 });

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));

    app.handle_event(AppEvent::DirtyGuardDiscard);

    assert!(app.ui_ephemeral.dirty_guard.is_none(), "同じタブをもう一度聞かない");
    assert!(app.shutdown.is_shutting_down(), "終了まで進む");
    assert!(!app.tab(busy).unwrap().song_doc.is_dirty());
}

#[test]
fn quit_cancel_on_the_second_tab_keeps_everything() {
    let (mut app, _a, _p, _d) = support::build_app();
    let a = app.pk();
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.cur.song_doc.normalize(|_| {});

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert_eq!(app.pk(), a);
    app.handle_event(AppEvent::DirtyGuardDiscard); // A は「保存せず終了」
    assert_eq!(app.pk(), b);
    app.handle_event(AppEvent::DirtyGuardCancel);

    assert!(app.ui_ephemeral.dirty_guard.is_none(), "確認の窓は閉じる");
    assert!(!app.shutdown.is_shutting_down(), "cancel stops the quit");
    assert_eq!(app.tabs.order, vec![a, b], "終了を取り消してもタブは畳まれない");
    assert!(app.tab(a).unwrap().song_doc.is_dirty(), "取り消したので、A の変更も未保存のまま残る");
    assert!(app.cur.song_doc.is_dirty(), "B keeps its edits");
}

#[test]
fn ctrl_tab_during_a_clip_drag_is_deferred_to_the_arrangement() {
    let (mut app, _a, _p, _d) = support::build_app();
    let a = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Switch(a)));

    // アレンジ widget が「クリップ Move / トラック並べ替え中」を写している間は、
    // 切替を保留して widget に payload へ昇格させる (§5.6)。
    app.cur.peph.arrange_xfer_drag_active = true;
    app.handle_event(AppEvent::Tab(TabEvent::Next));
    assert_eq!(app.pk(), a, "not switched yet");
    assert_eq!(app.ui_ephemeral.pending_tab_switch, Some(b), "switch deferred to the widget");

    // ドラッグしていなければ即切替。
    app.ui_ephemeral.pending_tab_switch = None;
    app.cur.peph.arrange_xfer_drag_active = false;
    app.handle_event(AppEvent::Tab(TabEvent::Next));
    assert_eq!(app.pk(), b);
    assert_eq!(app.ui_ephemeral.pending_tab_switch, None);
}

#[test]
fn dropped_clips_from_another_tab_become_independent_copies() {
    let (mut app, _a, _p, _d) = support::build_app();
    // A: クリップ 1 個。
    let track_id = app.cur.song_doc.song().tracks[0].id;
    // `CreateClip.track` は song.tracks の index。
    app.handle_event(AppEvent::CreateClip { track: 0, start_beat: 4.0 });
    let a_clip = app.cur.song_doc.song().tracks[0].clips[0].clone();
    let refs = vec![common::model::ClipKey { track_id, clip_id: a_clip.id }];
    let (envelope, base, min_track) = app.clips_copy_envelope(&refs).expect("envelope");
    assert_eq!((base, min_track), (4.0, 0));

    // B へ落とす (cross-project paste と同じ口)。
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b_track = app.cur.song_doc.song().tracks[0].id;
    let clips = match envelope.payload {
        daw_gui::clipboard::ClipboardPayload::Clips(c) => c,
        _ => unreachable!(),
    };
    let n = app.paste_clips_at(clips, envelope.source_project_id, b_track, 8.0, &envelope.media);
    assert_eq!(n, 1);
    let b_clip = &app.cur.song_doc.song().tracks[0].clips[0];
    assert_eq!(b_clip.start_beat, 8.0, "placed at the drop beat");
    // content は B の Song に **独立して** 採番される (id 空間はタブごとなので数値の
    // 一致 / 不一致に意味は無い。B の Song が自分の entry を持つことが独立の証拠)。
    let b_content = b_clip.content_id;
    assert!(app.cur.song_doc.song().clip_contents.contains_key(&b_content));
    assert_eq!(app.cur.song_doc.song().clip_contents.len(), 1, "B got exactly one new content");
    assert!(app.cur.song_doc.is_dirty(), "B is edited");
    // A は無変更。
    app.handle_event(AppEvent::Tab(TabEvent::Prev));
    assert_eq!(app.cur.song_doc.song().tracks[0].clips.len(), 1);
    assert_eq!(app.cur.song_doc.song().tracks[0].clips[0].start_beat, 4.0);
    assert_eq!(app.cur.song_doc.song().clip_contents.len(), 1, "A's contents untouched");
}

/// 実機で出た穴の回帰: 別のタブへ運んだ **オーディオクリップが殻だけ**になっていた。
/// `ClipContent` は音源を id (Song スコープの名前) で指すので、写しが `Song.media` を
/// 連れて行かないと貼り先で `source_id` が宙に浮く (`docs/plan_project_tabs.md` §8)。
#[test]
fn audio_clips_carry_their_media_to_another_tab() {
    use common::model::{AudioContent, AudioEvent, AudioSource, AudioSourcePath, Clip, ClipContent};

    let (mut app, _a, _p, _d) = support::build_app();
    let track_id = app.cur.song_doc.song().tracks[0].id;
    app.edit_song(|song| {
        let src = song.alloc_audio_source_id();
        song.media.audio_sources.insert(
            src,
            AudioSource {
                path: AudioSourcePath::Generated { id: 7 },
                sample_rate: 48_000,
                channels: 2,
                frames: 8 * 24_000,
                original_bpm: None,
                root_key: None,
            },
        );
        let cid = song.alloc_content(
            ClipContent::Audio(AudioContent {
                events: vec![AudioEvent {
                    id: 1,
                    source_id: src,
                    event_start_in_clip_beats: 0.0,
                    event_length_beats: 8.0,
                    source_start_frames: 0,
                    source_end_frames: 8 * 24_000,
                    ..AudioEvent::default()
                }],
                next_event_id: 2,
            }),
            "audio".to_string(),
        );
        song.tracks[0].clips = vec![Clip {
            id: 1,
            start_beat: 0.0,
            length_beats: 8.0,
            content_id: cid,
            ..Default::default()
        }];
    });

    let refs = vec![common::model::ClipKey { track_id, clip_id: 1 }];
    let (envelope, _, _) = app.clips_copy_envelope(&refs).expect("envelope");
    assert_eq!(envelope.media.audio.len(), 1, "写しが音源テーブルを連れている");

    // B タブへ落とす (タブ間 D&D の着地と同じ口)。
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b_track = app.cur.song_doc.song().tracks[0].id;
    let clips = match envelope.payload {
        daw_gui::clipboard::ClipboardPayload::Clips(c) => c,
        _ => unreachable!(),
    };
    assert_eq!(app.paste_clips_at(clips, envelope.source_project_id, b_track, 0.0, &envelope.media), 1);

    let song = app.cur.song_doc.song();
    let clip = &song.tracks[0].clips[0];
    let ClipContent::Audio(audio) = song.clip_contents.get(&clip.content_id).expect("content")
    else {
        panic!("オーディオの content が貼られていない");
    };
    let src = audio.events[0].source_id;
    let entry = song.media.audio_sources.get(&src).expect("音源が B のテーブルに取り込まれる");
    assert_eq!(entry.path, AudioSourcePath::Generated { id: 7 });
    assert_eq!(entry.frames, 8 * 24_000);
}

/// オーディオのイベントを別の曲へ貼ると、音源を取り込んで指し直す (番号の一致した無関係な音源を鳴らさない)。
#[test]
fn audio_events_from_another_song_bring_their_own_source() {
    use common::model::{AudioContent, AudioEvent, AudioSource, AudioSourcePath, Clip, ClipContent};

    // 音源 1 本とそれを鳴らすクリップ 1 つの曲で、オーディオエディタを開く。どの曲でも音源の番号は同じになる。
    let song_with = |file: &str| {
        let (mut app, _a, _p, _d) = support::build_app();
        let track_id = app.cur.song_doc.song().tracks[0].id;
        app.edit_song(|song| {
            let source_id = song.alloc_audio_source_id();
            let path = AudioSourcePath::Absolute(std::path::PathBuf::from(file));
            let source = AudioSource { path, sample_rate: 48_000, channels: 2, frames: 24_000, original_bpm: None, root_key: None };
            song.media.audio_sources.insert(source_id, source);
            let event = AudioEvent { id: 1, source_id, event_length_beats: 1.0, source_end_frames: 24_000, ..AudioEvent::default() };
            let content_id = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), String::new());
            song.tracks[0].clips = vec![Clip { id: 1, length_beats: 1.0, content_id, ..Default::default() }];
        });
        app.cur.peph.audio_editor_clip = Some(common::model::ClipKey { track_id, clip_id: 1 });
        app
    };
    /// 開いているクリップの、イベントごとの音源のファイル。
    fn files(app: &daw_gui::app::AppData) -> Vec<String> {
        let song = app.cur.song_doc.song();
        let content = &song.clip_contents[&song.tracks[0].clips[0].content_id];
        let path = |e: &AudioEvent| format!("{:?}", song.media.audio_sources[&e.source_id].path);
        content.audio_events().expect("audio").iter().map(path).collect()
    }
    let mut from = song_with("/a/first.wav");
    from.handle_event(AppEvent::SelectAudioEditorEvent(Some(0)));
    let (json, _) = from.copy_events_clip().expect("copy");
    let env = daw_gui::clipboard::ClipboardEnvelope::from_json(&json).expect("envelope");
    let daw_gui::clipboard::ClipboardPayload::AudioEvents(events) = env.payload else { unreachable!() };

    let mut to = song_with("/b/second.wav");
    let before = files(&to);
    assert_eq!(to.paste_events_at(events.clone(), 0, &common::model::MediaManifest::default(), 2.0), 0, "音源の無い写しは貼らない");
    assert_eq!(to.paste_events_at(events, 0, &env.media, 2.0), 1);
    assert_eq!(files(&to), [before, files(&from)].concat());
}

/// レビューで出た穴の回帰: 持ち込みは常に独立コピー (`source_project_id = 0`) なので、
/// **元のタブへ戻して落としても媒体の取り込みが走る**。写しは絶対パスなので、貼り先の
/// フォルダ基準へ戻してから取り込まないと、同じ音源が `ProjectRelative` と `Absolute` の
/// 2 本になる (`Song::import_media` はパスの一致で流用を決める)。
#[test]
fn dropping_back_into_the_source_tab_reuses_the_same_media_entry() {
    use common::model::{AudioContent, AudioEvent, AudioSource, AudioSourcePath, Clip, ClipContent};

    let (mut app, _a, _p, _d) = support::build_app();
    // プロジェクトのフォルダ基準を持たせる (samples/ は project_dir からの相対)。
    app.cur.song_doc.file_path = Some(std::path::PathBuf::from("C:/songs/demo.daw"));
    let track_id = app.cur.song_doc.song().tracks[0].id;
    app.edit_song(|song| {
        let src = song.alloc_audio_source_id();
        song.media.audio_sources.insert(
            src,
            AudioSource {
                path: AudioSourcePath::ProjectRelative(std::path::PathBuf::from("samples/a.wav")),
                sample_rate: 48_000,
                channels: 2,
                frames: 24_000,
                original_bpm: None,
                root_key: None,
            },
        );
        let cid = song.alloc_content(
            ClipContent::Audio(AudioContent {
                events: vec![AudioEvent {
                    id: 1,
                    source_id: src,
                    event_start_in_clip_beats: 0.0,
                    event_length_beats: 1.0,
                    source_start_frames: 0,
                    source_end_frames: 24_000,
                    ..AudioEvent::default()
                }],
                next_event_id: 2,
            }),
            "audio".to_string(),
        );
        song.tracks[0].clips = vec![Clip {
            id: 1,
            start_beat: 0.0,
            length_beats: 1.0,
            content_id: cid,
            ..Default::default()
        }];
    });

    // 持ち込みの写し (絶対パスに解かれる) を、同じタブへ落とす。
    let refs = vec![common::model::ClipKey { track_id, clip_id: 1 }];
    let (mut envelope, _, _) = app.clips_copy_envelope(&refs).expect("envelope");
    envelope.source_project_id = 0; // §5.6: 持ち込みは常に独立コピー
    assert!(
        matches!(
            envelope.media.audio[0].1.path,
            AudioSourcePath::Absolute(_)
        ),
        "写しは絶対パスで運ぶ"
    );
    let clips = match envelope.payload {
        daw_gui::clipboard::ClipboardPayload::Clips(c) => c,
        _ => unreachable!(),
    };
    assert_eq!(app.paste_clips_at(clips, 0, track_id, 4.0, &envelope.media), 1);

    let song = app.cur.song_doc.song();
    assert_eq!(song.media.audio_sources.len(), 1, "音源は 1 本のまま (二重登録しない)");
    assert_eq!(song.tracks[0].clips.len(), 2);
}

/// r.md #129 F-G7 (§10.14 / §10.18): SC Listen はタブごとの session state。audio を respawn したら
/// タブごとに `OpenProject` → `SetScListen(Some)` の順で再送し、LoadSong より前に届く。
#[test]
fn sc_listen_is_resent_per_tab_after_audio_respawn_before_load_song() {
    use common::model::{CompParam, NativeKind, NativeParamId};
    use daw_gui::event_device::DeviceEvent;
    use daw_gui::event_native::NativeEdit;

    let (mut app, mut audio_rx, _plugin_rx, _d) = support::build_app();
    let listen_on_first_comp = |app: &mut daw_gui::app::AppData| {
        let track = app.cur.song_doc.song().tracks[0].id;
        let comp = app.cur.song_doc.song().builtin_native(track, NativeKind::Comp).expect("組み込み Comp").id;
        app.handle_event(AppEvent::Device(DeviceEvent::NativeEdit {
            device_id: comp,
            edit: NativeEdit::param(NativeParamId::Comp(CompParam::Threshold), -10.0),
        }));
        app.handle_event(AppEvent::Device(DeviceEvent::SetScListen { device_id: Some(comp) }));
        comp
    };
    let a = app.pk();
    let comp_a = listen_on_first_comp(&mut app);
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    let comp_b = listen_on_first_comp(&mut app);
    app.cur.peph.device_scopes_sent = vec![comp_b];
    let _ = drain(&mut audio_rx);

    app.restore_tabs_after_respawn(common::protocol::ChildKind::Audio);
    let sent = drain(&mut audio_rx);
    for (key, comp) in [(a, comp_a), (b, comp_b)] {
        let pos = |pred: &dyn Fn(&AudioCommand) -> bool| sent.iter().position(pred);
        let open = pos(&|c| matches!(c, AudioCommand::OpenProject { project } if *project == key)).expect("OpenProject");
        let listen = pos(&|c| {
            matches!(c, AudioCommand::SetScListen { project, device_id } if *project == key && *device_id == Some(comp))
        })
        .expect("SetScListen の再送");
        assert!(open < listen, "{key:?}: OpenProject の後に Listen: {sent:?}");
        let load = pos(&|c| matches!(c, AudioCommand::LoadSong { project, .. } if *project == key)).expect("LoadSong");
        assert!(listen < load, "{key:?}: Listen は LoadSong より前: {sent:?}");
    }
    assert!(app.cur.peph.device_scopes_sent.is_empty(), "scope の送信記憶は捨てて次のフレームで再送する");
}

/// 起こし直した engine は何も知らない: メトロノームの on / off と、曲と、画面の再生位置をタブごとに送り直す。
#[test]
fn restarted_engine_gets_the_metronome_the_song_and_the_playhead() {
    let (mut app, mut audio_rx, _plugin_rx, _d) = support::build_app();
    app.handle_event(AppEvent::SetMetronomeEnabled(true));
    let a = app.pk();
    app.cur.transport.playhead_beat = Some(8.0);
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    app.flush_all_song_sync();
    let _ = drain(&mut audio_rx);

    app.restore_tabs_after_respawn(common::protocol::ChildKind::Audio);
    let sent = drain(&mut audio_rx);
    for (key, metronome, playhead) in [(a, true, Some(8.0)), (b, false, app.cur.transport.playhead_beat)] {
        let pos = |pred: &dyn Fn(&AudioCommand) -> bool| sent.iter().position(pred);
        assert!(
            pos(&|c| matches!(c, AudioCommand::SetMetronomeEnabled { project, enabled } if *project == key && *enabled == metronome)).is_some(),
            "{key:?} のメトロノーム: {sent:?}"
        );
        let load = pos(&|c| matches!(c, AudioCommand::LoadSong { project, .. } if *project == key)).expect("LoadSong");
        let want = playhead.map(|beat: f64| (beat * 60.0 / f64::from(app.cur.song_doc.song().bpm) * f64::from(app.ipc.sample_rate)).round() as u64);
        let seek = sent.iter().rposition(|c| matches!(c, AudioCommand::SeekTo { project, samples } if *project == key && Some(*samples) == want));
        assert_eq!(seek.is_some_and(|at| at > load), playhead.is_some(), "{key:?} の再生位置: {sent:?}");
    }
}

/// 再生中に daw_audio を起こし直しても、画面の再生位置は動かない。前の daw_audio の Tick は起こし直した後に届き、新しい
/// daw_audio は、送り直した位置へ動くまで曲の頭を知らせる。
#[test]
fn playhead_survives_the_restart_while_old_ticks_are_still_queued() {
    let (mut app, _audio_rx, _plugin_rx, _d) = support::build_app();
    let project = app.pk();
    let tick = |generation, beat: f64, playing| {
        let samples = (beat * 24_000.0) as u64;
        let event = Box::new(AppEvent::Tick { project, samples, beat, preroll: 0, playing, recording_live: false });
        AppEvent::Telemetry { generation, event }
    };
    app.handle_event(tick(0, 8.0, true));
    app.ipc.audio_generation = 1;
    app.cur.transport.is_playing = false;
    app.restore_tabs_after_respawn(common::protocol::ChildKind::Audio);
    app.handle_event(tick(0, 8.0, true));
    app.handle_event(tick(1, 0.0, false));
    assert_eq!((app.cur.transport.is_playing, app.cur.transport.playhead_beat), (false, Some(8.0)));
}

/// §5.5: 押したままタブを替えて離す。離しは押したときのタブへ届き、替えた先のタブには何も起きない。
mod release_after_a_switch {
    use common::model::{BindingTarget, LaunchMode, LauncherLayout, MidiBindInput, MidiBinding, PanelLayout};
    use daw_gui::app::AppData;
    use daw_gui::event_launcher::{
        LaunchEdit, LauncherCellKey, LauncherCellMove, LauncherDropMode, LauncherEvent, LauncherRow,
    };
    use daw_gui::event_midi::MidiEvent;
    use daw_gui::event_virtual_keyboard::VirtualKeyboardEvent;
    use daw_gui::midi::MidiDevices;
    use daw_ui_core::{FrameInput, GrabbedKey, PointerFrame, UiHost};
    use daw_ui_platform::{PhysicalKey, PhysicalSize};
    use daw_ui_renderer::Scene;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;

    /// 1 本目のトラックを録音待機にして選び、先頭のシーン (名前は SCENE) に Gate のセル (CELL) を置いて、エディタで開く。
    /// ch 10 のノート 36 と CC 20 で撃てる。
    fn put_gate_cell(app: &mut AppData) -> LauncherCellKey {
        let track_id = app.cur.song_doc.song().tracks[0].id;
        app.handle_event(AppEvent::ToggleTrackArmed(track_id));
        support::select_track_single(app, 0);
        let row = LauncherRow::Track(track_id);
        app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell { row, scene_index: 0 }));
        let scene_id = app.cur.song_doc.song().scenes[0].id;
        let cell = app.cell_in_row_at_scene(row, scene_id).expect("置いたセル");
        let edit = LaunchEdit::Mode(LaunchMode::Gate);
        app.handle_event(AppEvent::Launcher(LauncherEvent::SetLaunchSettings { cells: vec![cell], edit }));
        app.handle_event(AppEvent::Launcher(LauncherEvent::OpenCellEditor(cell)));
        app.edit_song(|song| {
            let content_id = song.tracks[0].session_clips[0].clip.content_id;
            song.clip_content_names.insert(content_id, "CELL".into());
            song.scenes[0].name = "SCENE".into();
            let target = BindingTarget::LaunchCell { track_id, scene_id };
            let bind = |input| MidiBinding { channel: 9, input, legacy_controller: None, target };
            song.midi_bindings = vec![bind(MidiBindInput::Note(36)), bind(MidiBindInput::cc(20))];
        });
        cell
    }

    /// 同じ番号の Gate のセルを持つ 2 つのタブ。2 つ目では鳴っていて、CC 20 は音量に割り当ててある。1 つ目を表示している。
    fn two_tabs() -> (AppData, UnboundedReceiver<AudioCommand>, ProjectKey, ProjectKey) {
        let (mut app, mut audio_rx, _plugin_rx, _d) = support::build_app();
        let a = app.pk();
        put_gate_cell(&mut app);
        app.handle_event(AppEvent::Tab(TabEvent::New));
        let b = app.pk();
        let cell = put_gate_cell(&mut app);
        app.edit_song(|song| song.midi_bindings[1].target = BindingTarget::TrackVolume(song.tracks[0].id));
        app.launch_cell(cell, true, false);
        app.handle_event(AppEvent::Tab(TabEvent::Switch(a)));
        let _ = drain(&mut audio_rx);
        (app, audio_rx, a, b)
    }

    /// engine へ届いた押し (`true`) と離し (`false`)。
    fn held(audio_rx: &mut UnboundedReceiver<AudioCommand>) -> Vec<(ProjectKey, bool)> {
        drain(audio_rx)
            .into_iter()
            .filter_map(|c| match c {
                AudioCommand::PreviewNoteOn { project, .. } => Some((project, true)),
                AudioCommand::PreviewNoteOff { project, .. } => Some((project, false)),
                AudioCommand::LaunchCell { project, press, .. } => Some((project, press != CellPress::Release)),
                AudioCommand::LaunchScene { project, pressed, .. } => Some((project, pressed)),
                _ => None,
            })
            .collect()
    }

    fn note(channel: u8, pitch: u8, on: bool) -> AppEvent {
        if on {
            AppEvent::MidiNoteOn { at_ns: 0, channel, pitch, velocity: 100 }
        } else {
            AppEvent::MidiNoteOff { at_ns: 0, channel, pitch }
        }
    }

    /// Launchpad の左上のパッド (0x90, 81) や、いちばん上のシーンのボタン (0xB0, 89)。
    fn launchpad(status: u8, number: u8, on: bool) -> AppEvent {
        let bytes = vec![status, number, if on { 100 } else { 0 }];
        AppEvent::Midi(MidiEvent::ControllerInput { controller: "lp".into(), bytes })
    }

    fn connect_launchpad(app: &mut AppData) {
        app.handle_event(AppEvent::Midi(MidiEvent::ControllerConnected("lp".into())));
        app.sync_surfaces();
    }

    /// ch 10 の CC 20。
    fn knob(value: u8) -> AppEvent {
        AppEvent::MidiControlChange { channel: 9, controller: 20, value }
    }

    type Input = (&'static str, fn(bool) -> AppEvent);

    /// セル 1 つを撃つパッド。
    const PADS: [Input; 3] = [
        ("パッド (ノート)", |on| note(9, 36, on)),
        ("パッド (CC)", |on| knob(if on { 127 } else { 0 })),
        ("Launchpad のパッド", |on| launchpad(0x90, 81, on)),
    ];
    const KEYS: [Input; 4] = [
        ("鍵盤", |on| note(0, 60, on)),
        ("Launchpad のシーン", |on| launchpad(0xB0, 89, on)),
        ("仮想鍵盤の PC キー", |pressed| {
            let key = GrabbedKey { key: PhysicalKey::Char('Z'), pressed, repeat: false, shift: false };
            AppEvent::VirtualKeyboard(VirtualKeyboardEvent::Key(key))
        }),
        ("仮想鍵盤のマウス", |on| {
            AppEvent::VirtualKeyboard(VirtualKeyboardEvent::MousePitch(on.then_some(60)))
        }),
    ];

    #[test]
    fn keys_and_pads() {
        for (name, input) in PADS.into_iter().chain(KEYS) {
            let (mut app, mut audio_rx, a, b) = two_tabs();
            connect_launchpad(&mut app);

            app.handle_event(input(true));
            assert_eq!(held(&mut audio_rx), [(a, true)], "{name}: 押した");
            app.handle_event(AppEvent::Tab(TabEvent::Switch(b)));
            app.sync_surfaces();
            let epoch = app.cur.song_doc.sync_epoch();
            app.handle_event(input(false));
            assert_eq!(held(&mut audio_rx), [(a, false)], "{name}: 離した");
            assert_eq!(app.cur.song_doc.sync_epoch(), epoch, "{name}: 表示中のタブのセルも音量も変わらない");

            app.handle_event(AppEvent::Tab(TabEvent::Switch(a)));
            app.sync_surfaces();
            app.handle_event(input(true));
            assert_eq!(held(&mut audio_rx), [(a, true)], "{name}: 戻って押し直した");
        }
    }

    /// 離しが届かないままもう一度押した。同じタブなら鳴っている音を続け、別のタブなら前の押しはそこで終わる。
    #[test]
    fn a_key_pressed_again() {
        let (mut app, mut audio_rx, a, b) = two_tabs();
        app.handle_event(note(0, 60, true));
        app.handle_event(note(0, 60, true));
        assert_eq!(held(&mut audio_rx), [(a, true)]);
        app.handle_event(AppEvent::Tab(TabEvent::Switch(b)));
        app.handle_event(note(0, 60, true));
        assert_eq!(held(&mut audio_rx), [(a, false), (b, true)]);
    }

    /// 押している間にセルを隣のシーンへ動かしても、離しはそのセルへ届く。
    #[test]
    fn a_cell_moved_while_its_pad_is_held() {
        for (name, input) in PADS {
            let (mut app, mut audio_rx, a, _b) = two_tabs();
            connect_launchpad(&mut app);
            app.handle_event(input(true));
            let song = app.cur.song_doc.song();
            let row = LauncherRow::Track(song.tracks[0].id);
            let from = app.cell_in_row_at_scene(row, song.scenes[0].id).expect("置いたセル");
            let moves = vec![LauncherCellMove { from, to_row: row, to_scene_index: 1 }];
            app.handle_event(AppEvent::Launcher(LauncherEvent::MoveCells { moves, mode: LauncherDropMode::Move }));
            app.handle_event(input(false));
            assert_eq!(held(&mut audio_rx), [(a, true), (a, false)], "{name}");
        }
    }

    /// セルを撃ったつまみを上げたまま回しても撃ち直さず、値は、見えているタブでの割り当てに効く。
    #[test]
    fn a_knob_that_stays_up() {
        let (mut app, mut audio_rx, a, b) = two_tabs();
        let volume = |app: &AppData| app.cur.song_doc.song().tracks[0].volume;
        app.handle_event(knob(100));
        app.handle_event(knob(110));
        app.handle_event(AppEvent::Tab(TabEvent::Switch(b)));
        app.handle_event(knob(80));
        assert!((volume(&app) - 80.0 / 127.0).abs() < 1e-6, "{}", volume(&app));
        assert_eq!(held(&mut audio_rx), [(a, true)]);
        app.handle_event(knob(0));
        assert_eq!(held(&mut audio_rx), [(a, false)]);
        assert!(volume(&app) > 0.5, "撃った押しの離しは、つまみの値にしない");
    }

    /// セルを撃って上げたままのつまみをパラメータに Learn すると、下げる 1 通でも割り当てが済み、撃ったセルは離れる。
    #[test]
    fn a_knob_learned_while_it_stays_up() {
        let (mut app, mut audio_rx, a, _b) = two_tabs();
        app.handle_event(knob(100));
        let volume = BindingTarget::TrackVolume(app.cur.song_doc.song().tracks[0].id);
        app.handle_event(AppEvent::StartMidiLearn(volume));
        app.handle_event(knob(40));
        assert_eq!(app.cur.recording.midi_learn_target, None);
        assert!(app.cur.song_doc.song().midi_bindings.iter().any(|b| b.target == volume));
        assert_eq!(held(&mut audio_rx), [(a, true), (a, false)]);
    }

    /// 押したまま機器が消えたら、その場で離れる。つなぎ直した後は、1 回目の押しから効く。
    #[test]
    fn a_device_that_went_away() {
        let (mut app, mut audio_rx, a, _b) = two_tabs();
        connect_launchpad(&mut app);
        let lost = [
            MidiEvent::ControlLost { channel: 9, controller: 20 },
            MidiEvent::Devices(MidiDevices::default()),
        ];
        for ((name, input), lost) in PADS.into_iter().skip(1).zip(lost) {
            app.handle_event(input(true));
            app.handle_event(AppEvent::Midi(lost));
            assert_eq!(held(&mut audio_rx), [(a, true), (a, false)], "{name}: 消えた");
            connect_launchpad(&mut app);
            app.handle_event(input(true));
            assert_eq!(held(&mut audio_rx), [(a, true)], "{name}: つなぎ直した");
        }
    }

    /// 録音中のノートの長さは、離したところで決まる (届かないと、録音を止めるまで伸びる)。
    #[test]
    fn a_recorded_note() {
        let (mut app, _audio_rx, a, b) = two_tabs();
        app.handle_event(AppEvent::ToggleMidiRecording);
        let tick = |app: &mut AppData, beat: f64| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let samples = (beat * 24_000.0) as u64;
            app.handle_event(AppEvent::Tick { project: a, samples, beat, preroll: 0, playing: true, recording_live: true });
        };
        tick(&mut app, 1.0);
        app.handle_event(note(0, 60, true));
        app.handle_event(AppEvent::Tab(TabEvent::Switch(b)));
        tick(&mut app, 2.0);
        app.handle_event(note(0, 60, false));
        tick(&mut app, 8.0);
        app.handle_event(AppEvent::Tab(TabEvent::Switch(a)));
        app.handle_event(AppEvent::ToggleMidiRecording);
        let song = app.cur.song_doc.song();
        let notes: Vec<(f64, f64)> =
            song.clip_notes(&song.tracks[0].clips[0]).iter().map(|n| (n.start_beat, n.duration_beats)).collect();
        assert_eq!(notes, [(0.0, 1.0)]);
    }

    fn frame(host: &mut UiHost<AppData>, app: &mut AppData, pointer: PointerFrame) -> Scene {
        let screen = PhysicalSize { width: 1280, height: 1000 };
        let mut scene = Scene::new();
        host.frame(app, &mut scene, screen, FrameInput { pointer, ..FrameInput::default() }, |app, ui| {
            daw_gui::view::root::build_root(app, ui, screen);
        });
        scene
    }

    #[test]
    fn the_mouse() {
        let arrangement = PanelLayout { mixer_open: false, editor_open: false, ..PanelLayout::default() };
        let mixer = PanelLayout { mixer_open: true, arrangement_collapsed: true, ..arrangement };
        let editor = PanelLayout { editor_open: true, arrangement_collapsed: true, ..arrangement };
        // (面, 段の開閉, 目印の文字, そこから押す所までのずれ)。
        let surfaces = [
            ("アレンジのセルの ▶", arrangement, "CELL", (-8.0, 6.0)),
            ("アレンジのシーンの ▶", arrangement, "SCENE", (-8.0, 6.0)),
            ("Mixer のセルの ▶", mixer, "CELL", (-8.0, 6.0)),
            ("Mixer のシーンの ▶", mixer, "SCENE", (-8.0, 6.0)),
            ("ピアノロールの鍵盤", editor, "C4", (0.0, 4.0)),
        ];
        for (name, panels, mark, offset) in surfaces {
            let (mut app, mut audio_rx, a, b) = two_tabs();
            let mut host = UiHost::no_redraw();
            app.ui_prefs.side.inspector_open = false;
            for key in [b, a] {
                app.handle_event(AppEvent::Tab(TabEvent::Switch(key)));
                app.cur.view.look.panels = panels;
                app.cur.view.look.launcher_layout = LauncherLayout::Both;
                app.cur.view.look.mixer_launcher_open = true;
            }
            frame(&mut host, &mut app, PointerFrame::default());
            let scene = frame(&mut host, &mut app, PointerFrame::default());
            let marks: Vec<(f32, f32)> =
                scene.iter_glyphs().filter(|g| g.text.as_ref() == mark).map(|g| (g.left, g.top)).collect();
            let [(x, y)] = marks[..] else { panic!("{name}: 目印は 1 つ: {marks:?}") };
            let hover = PointerFrame { pos: Some((x + offset.0, y + offset.1)), ..PointerFrame::default() };
            let hold = PointerFrame { primary_pressed: true, ..hover };
            let _ = drain(&mut audio_rx);

            // 重いフレームでは、押して離したのが 1 フレームに届く (鍵盤は鳴らさない)。
            let click = PointerFrame { primary_just_pressed: true, primary_just_released: true, ..hover };
            frame(&mut host, &mut app, click);
            frame(&mut host, &mut app, hover);
            let launched: &[(ProjectKey, bool)] = if mark == "C4" { &[] } else { &[(a, true), (a, false)] };
            assert_eq!(held(&mut audio_rx), launched, "{name}: 1 フレームのクリック");

            frame(&mut host, &mut app, PointerFrame { primary_just_pressed: true, ..hold });
            frame(&mut host, &mut app, hold);
            assert_eq!(held(&mut audio_rx), [(a, true)], "{name}: 押した");
            app.handle_event(AppEvent::Tab(TabEvent::Switch(b)));
            let epoch = app.cur.song_doc.sync_epoch();
            frame(&mut host, &mut app, hold);
            assert_eq!(held(&mut audio_rx), [], "{name}: まだ押している");
            frame(&mut host, &mut app, PointerFrame { primary_just_released: true, ..hover });
            frame(&mut host, &mut app, hover);
            assert_eq!(held(&mut audio_rx), [(a, false)], "{name}: 離した");
            assert_eq!(app.cur.song_doc.sync_epoch(), epoch, "{name}: 表示中のタブのセルは変わらない");
        }
    }
}

/// 保存先の選択を開いた形にする (実物の画面は開かない)。
fn press_save_as(app: &mut AppData) -> u64 {
    let key = app.pk();
    app.ui_ephemeral.save_as_dialog.press(key, &mut app.ui_ephemeral.status_message).unwrap()
}

/// 別のタブで開いているファイルへは、上書きを確かめる前に断って保存しない (Open と同じ規則)。symlink と、まだ書かれて
/// いない (plugin の state 待ちの) 保存先でも見分ける。「保存して閉じる」の途中なら閉じない。
#[test]
fn save_as_refuses_a_file_open_in_another_tab() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("x");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
    let (path, alias) = (real.join("x.daw"), dir.path().join("link").join("x.daw"));

    let (mut app, _a, _p, _d) = support::build_app();
    load_instrument(&mut app);
    let request = press_save_as(&mut app);
    app.handle_event(AppEvent::SaveAsResolved { request, path: Some(path.clone()), overwrite_asked: false });
    let first = app.pk();
    assert!(!path.exists() && !app.cur.pipc.pending_state_queue.is_empty(), "plugin の state を待っている");
    let state_request = app.awaited_state_request();

    app.handle_event(AppEvent::New);
    let second = app.pk();
    app.cur.song_doc.normalize(|_| {});
    let refused = |app: &mut AppData| {
        let request = press_save_as(app);
        app.ui_ephemeral.guard_after_save =
            Some(GuardAfterSave { project: second, action: DirtyGuardAction::CloseTabs(vec![second]) });
        app.handle_event(AppEvent::SaveAsResolved { request, path: Some(alias.clone()), overwrite_asked: false });
        assert!(app.ui_ephemeral.status_message.contains("別のタブで開いているファイル"));
        assert!(app.cur.song_doc.file_path.is_none() && app.cur.song_doc.is_dirty());
        assert!(app.ui_ephemeral.guard_after_save.is_none(), "閉じる続きが残った");
        assert_eq!(app.tabs.order, vec![first, second]);
    };
    refused(&mut app);

    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: first, request: state_request, entries: vec![] }));
    let saved = std::fs::read(&path).expect("1 本目は保存できた");
    refused(&mut app);
    assert_eq!(std::fs::read(&path).unwrap(), saved);
}

/// 拍 0 に 1 音だけの MIDI ファイル。
const ONE_NOTE_MID: &[u8] = b"MThd\x00\x00\x00\x06\x00\x00\x00\x01\x01\xe0MTrk\x00\x00\x00\x0d\x00\x90\x3c\x40\x83\x60\x80\x3c\x00\x00\xff\x2f\x00";

/// ファイル選択の答えは、待つ間にタブを替えても、選択を開いたタブの曲に使い、そのタブを出す。見ていたタブは変えない。
#[test]
fn file_dialog_answer_goes_to_the_tab_that_asked() {
    let dir = tempfile::tempdir().unwrap();
    let (mid, out) = (dir.path().join("in.mid"), dir.path().join("out.mid"));
    std::fs::write(&mid, ONE_NOTE_MID).unwrap();
    let (mut app, _a, _p, _d) = support::build_app();
    let (asked, owner) = (app.pk(), app.dialog_owner());
    let tracks = app.cur.song_doc.song().tracks.len();
    app.handle_event(AppEvent::New);
    let other = app.pk();
    let untouched = app.cur.song_doc.edit_epoch();

    app.handle_event(AppEvent::FileDialogResult { owner, kind: FileDialogKind::ImportMidi, paths: vec![mid.clone()] });
    assert_eq!(app.pk(), asked, "頼んだタブを出す: {}", app.ui_ephemeral.status_message);
    assert_eq!(app.cur.song_doc.song().tracks.len(), tracks + 1);
    assert_eq!(app.tab(other).unwrap().song_doc.edit_epoch(), untouched, "見ていたタブを編集した");
    app.handle_event(AppEvent::Undo);
    assert_eq!(app.cur.song_doc.song().tracks.len(), tracks, "取り込みは 1 回の undo で戻る");
    app.handle_event(AppEvent::Redo);

    // 書き出しも、音の入っていない見ているタブではなく、頼んだタブの曲。
    app.handle_event(AppEvent::Tab(TabEvent::Switch(other)));
    app.handle_event(AppEvent::FileDialogResult { owner, kind: FileDialogKind::ExportMidi, paths: vec![out.clone()] });
    let written = std::fs::read(&out).expect("書き出した");
    assert!(written.windows(2).any(|w| w == [0x90, 0x3c]), "頼んだタブの音が入っている");
    app.handle_event(AppEvent::Tab(TabEvent::Switch(other)));
    let range = Some((1.0, 3.0));
    app.handle_event(AppEvent::FileDialogResult { owner, kind: FileDialogKind::ExportWav { range }, paths: vec!["/nonexistent/o.wav".into()] });
    assert_eq!(app.pk(), asked);
    assert!(app.cur.transport.export_stage.is_some() && app.tab(other).unwrap().transport.export_stage.is_none());
}

/// 頼んだタブを閉じた・そこで別の曲を開いた・別のタブの保存を聞いている間に届いた答えは、使わずに理由を出す。
/// キャンセルは黙って済む。
#[test]
fn file_dialog_answer_without_its_song_is_refused_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (mid, song) = (dir.path().join("in.mid"), dir.path().join("song.daw"));
    std::fs::write(&mid, ONE_NOTE_MID).unwrap();
    let (mut app, _a, _p, _d) = support::build_app();
    common::project::save(&song, app.cur.song_doc.song()).unwrap();
    app.cur.song_doc.mark_saved();
    let answer = |app: &mut AppData, owner, paths| {
        app.ui_ephemeral.status_message.clear();
        app.handle_event(AppEvent::FileDialogResult { owner, kind: FileDialogKind::ImportMidi, paths });
        app.ui_ephemeral.status_message.clone()
    };

    let replaced = app.dialog_owner();
    app.handle_event(AppEvent::OpenRecent(song));
    let epoch = app.cur.song_doc.edit_epoch();
    assert!(answer(&mut app, replaced, vec![mid.clone()]).contains("曲が入れ替わったので"));
    assert_eq!(app.cur.song_doc.edit_epoch(), epoch);

    let background = app.dialog_owner();
    app.handle_event(AppEvent::New);
    let asking = app.pk();
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Tab(TabEvent::Close(asking)));
    assert!(app.ui_ephemeral.dirty_guard.is_some());
    assert!(answer(&mut app, background, vec![mid.clone()]).contains("確認している途中なので"));
    assert_eq!(app.pk(), asking, "確認中のタブを替えない");
    app.handle_event(AppEvent::DirtyGuardCancel);

    app.handle_event(AppEvent::Tab(TabEvent::Close(background.project)));
    assert!(app.tab(background.project).is_none());
    assert!(answer(&mut app, background, vec![mid]).contains("タブを閉じたので"));
    assert_eq!(answer(&mut app, background, vec![]), "", "キャンセルは知らせない");
}

/// 選んでいる間に見えているタブが保存の確認か書き出しに入ったら、「開く」も取り込みも、そのタブを替えない
/// (替えると、確認の「保存」が別の曲を保存し、聞いた方の未保存分が消えた)。
#[test]
fn file_dialog_answer_does_not_replace_a_tab_that_is_asking_or_rendering() {
    let dir = tempfile::tempdir().unwrap();
    let (mid, song) = (dir.path().join("in.mid"), dir.path().join("song.daw"));
    std::fs::write(&mid, ONE_NOTE_MID).unwrap();
    let (mut app, _a, _p, _d) = support::build_app();
    common::project::save(&song, app.cur.song_doc.song()).unwrap();
    let background = app.dialog_owner();
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::New);
    let front = app.pk();
    app.cur.song_doc.normalize(|_| {});
    let refused = |app: &mut AppData, reason: &str| {
        for (kind, path) in [(FileDialogKind::OpenProject, &song), (FileDialogKind::ImportMidi, &mid)] {
            app.handle_event(AppEvent::FileDialogResult { owner: background, kind, paths: vec![path.clone()] });
            assert!(app.ui_ephemeral.status_message.contains(reason), "{}", app.ui_ephemeral.status_message);
            assert_eq!((app.pk(), app.tabs.order.len()), (front, 2));
        }
    };
    app.handle_event(AppEvent::Tab(TabEvent::Close(front)));
    refused(&mut app, "確認している途中なので");
    app.handle_event(AppEvent::DirtyGuardCancel);

    app.handle_event(AppEvent::FileDialogResult {
        owner: app.dialog_owner(),
        kind: FileDialogKind::ExportWav { range: None },
        paths: vec!["/nonexistent/o.wav".into()],
    });
    assert!(app.cur.transport.export_stage.is_some());
    refused(&mut app, "書き出しか解析の途中なので");
    // engine の描画は全体で 1 本なので、別のタブからも始めない。
    app.handle_event(AppEvent::Tab(TabEvent::Switch(background.project)));
    app.handle_event(AppEvent::FileDialogResult {
        owner: background,
        kind: FileDialogKind::ExportWav { range: None },
        paths: vec!["/nonexistent/p.wav".into()],
    });
    assert!(app.cur.transport.export_stage.is_none(), "{}", app.ui_ephemeral.status_message);
}

/// 「保存して終了」の返事を待つ間に並んだ操作は、保存が済んで終了の確認が別のタブへ移っても、頼んだタブで続きが進む
/// (移った先の列を進めていて、元のタブは以後の保存も始まらなくなっていた)。
#[test]
fn state_queue_goes_on_in_its_own_tab_when_quit_moves_to_another() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _a, mut p, _d) = support::build_app();
    let asked_next = app.pk();
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::New);
    let saving = app.pk();
    load_instrument(&mut app);
    app.cur.song_doc.file_path = Some(dir.path().join("a.daw"));
    app.cur.song_doc.normalize(|_| {});
    app.with_project(asked_next, |app| app.cur.song_doc.mark_saved());

    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    app.handle_event(AppEvent::DirtyGuardSave);
    let device = app.cur.song_doc.song().tracks[0].plugins().next().unwrap().id;
    app.handle_event(AppEvent::Device(DeviceEvent::RemoveDevices { device_ids: vec![device] }));
    assert_eq!(app.cur.pipc.pending_state_queue.len(), 2, "保存の後ろに削除が並ぶ");
    app.handle_event(AppEvent::Tab(TabEvent::Switch(asked_next)));
    app.handle_event(AppEvent::SetSongBpmFromScrub(91.0));
    app.handle_event(AppEvent::Tab(TabEvent::Switch(saving)));

    let mut reply = |app: &mut AppData| {
        let request = drain(&mut p)
            .into_iter()
            .rev()
            .find_map(|c| match c {
                PluginCommand::RequestAllStates { project, request } if project == saving => Some(request),
                _ => None,
            })
            .expect("保存中のタブへの要求");
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: saving, request, entries: vec![] }));
    };
    reply(&mut app);
    assert_eq!(app.pk(), asked_next, "終了の確認は次の未保存のタブへ移る");
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)));

    reply(&mut app);
    let tab = app.tab(saving).unwrap();
    assert!(tab.pipc.pending_state_queue.is_empty());
    assert_eq!(tab.song_doc.song().tracks[0].plugins().count(), 0, "並んでいた削除が済む");
    assert_eq!(app.pk(), asked_next, "確認中のタブは替えない");
}
