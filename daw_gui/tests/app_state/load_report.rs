//! r.md #165: プロジェクトを開いたとき、読み込めなかったプラグイン / ファイルを、読み込みが全部確定した時点で
//! 1 枚の一覧 (`ProjectState::load_report` の `Ready`) にまとめる。
//!
//! 確定のきっかけは非同期に届く (plugin host の応答 / 切断、asset decode の完了) ので、ここでは本番と同じ順に
//! event を届けて、途中では出ず、揃った event の終わりに出ることを見る。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::model::{AudioContent, AudioEvent, AudioSource, AudioSourcePath, Clip, ClipContent, Device, PluginInstance};
use common::plugin_format::PluginFormat;
use common::protocol::{PluginEvent, SlotState};
use common::unreadable_plugin::{ScanProblem, UnreadablePlugin};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::RecordingDispatcher;
use daw_gui::state::load_report::{MediaProblem, PluginProblem};

use super::support::{self, add_track_with_plugin, fake_plugin_load_failed, fake_plugin_loaded};

/// 開く前のプロジェクトを `dir` に保存する。`with_problems` なら、この PC に無い plugin / 失敗させる plugin /
/// 無いファイル / 壊れたファイル / どこからも使われていない無いファイル を入れる。
fn save_project(dir: &Path, with_problems: bool) -> PathBuf {
    let samples = dir.join("samples");
    std::fs::create_dir_all(&samples).unwrap();
    std::fs::write(samples.join("broken.wav"), b"this is not a wav file").unwrap();

    let (mut app, _a, _p, _d) = support::build_app();
    app.edit_song(|song| song.tracks[0].name = "Drums".into());
    add_track_with_plugin(&mut app, "Synth", "test.synth");
    if with_problems {
        // この PC に入っていない plugin (VST3 の id は class UUID の hex)。名前はファイルに残っている。
        let base = app.cur.song_doc.song().tracks[0].clone();
        app.edit_song(|song| {
            let mut t = base;
            t.id = song.alloc_track_id();
            t.name = "Gone".into();
            t.clips.clear();
            t.devices = vec![Device::Plugin(PluginInstance {
                id: song.alloc_device_id(),
                name: "Gone Synth".into(),
                ..PluginInstance::new("5653544753594E".into(), PluginFormat::Vst3)
            })];
            song.tracks.push(t);
        });
        add_track_with_plugin(&mut app, "Broken FX", "test.fx");
    }
    app.edit_song(|song| {
        if !with_problems {
            return;
        }
        let mut source = |file: &str| {
            let id = song.alloc_audio_source_id();
            song.media.audio_sources.insert(
                id,
                AudioSource {
                    path: AudioSourcePath::ProjectRelative(PathBuf::from("samples").join(file)),
                    sample_rate: 48_000,
                    channels: 2,
                    frames: 48_000,
                    original_bpm: None,
                    root_key: None,
                },
            );
            id
        };
        let missing = source("missing.wav");
        let broken = source("broken.wav");
        // pool に残っているが、どのクリップも使っていない (Undo 用に残る entry と同じ) — 一覧に出さない。
        source("unused.wav");
        let event = |id: u32, source_id: u32| AudioEvent {
            id,
            source_id,
            event_start_in_clip_beats: f64::from(id - 1) * 4.0,
            event_length_beats: 4.0,
            source_start_frames: 0,
            source_end_frames: 48_000,
            ..AudioEvent::default()
        };
        let content = song.alloc_content(
            ClipContent::Audio(AudioContent { events: vec![event(1, missing), event(2, broken)], next_event_id: 3 }),
            "audio".to_string(),
        );
        song.tracks[0].clips =
            vec![Clip { id: 1, start_beat: 0.0, length_beats: 8.0, content_id: content, ..Default::default() }];
    });
    // アプリの書く口 (保存 / autosave) を通さないので、読み込める plugin も名前を持たない (この版より前のファイルと同じ)。
    let proj = dir.join("proj.daw");
    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    proj
}

/// 新しいアプリで開く (未使用の Untitled タブへそのまま開く)。
fn open(proj: &Path) -> (AppData, std::sync::Arc<RecordingDispatcher>) {
    let (mut app, _a, _p, dispatcher) = support::build_app();
    app.handle_event(AppEvent::OpenRecent(proj.to_path_buf()));
    assert_eq!(app.cur.song_doc.file_path.as_deref(), Some(proj));
    (app, dispatcher)
}

/// background の asset decode が届ける event を、全部取り込むまで本番と同じ口へ流す。
fn finish_asset_decode(app: &mut AppData, dispatcher: &RecordingDispatcher) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.cur.media.asset_decode.is_some() {
        assert!(Instant::now() < deadline, "asset decode did not finish");
        for event in dispatcher.drain() {
            app.handle_event(event);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn device_on(app: &AppData, track_name: &str) -> (u32, u64) {
    let song = app.cur.song_doc.song();
    let track = song.tracks.iter().find(|t| t.name == track_name).expect("track");
    let device = common::model::plugins(&track.devices).next().expect("device").id;
    (track.id, device)
}

#[test]
fn unreadable_plugins_and_files_are_listed_once_loading_settles() {
    let dir = tempfile::tempdir().unwrap();
    let proj = save_project(dir.path(), true);
    let (mut app, dispatcher) = open(&proj);
    assert!(app.cur.load_report.is_collecting(), "開いた直後は集めている");

    // 音を先に揃えても、plugin の応答待ちがある間は出さない。
    finish_asset_decode(&mut app, &dispatcher);
    assert!(app.cur.load_report.ready().is_none(), "plugin の応答待ちがある間は出さない");

    let (synth_track, _) = device_on(&app, "Synth");
    fake_plugin_loaded(&mut app, synth_track, 0, "test.synth");
    assert!(app.cur.load_report.ready().is_none(), "Broken FX の応答がまだ");
    let (_, fx) = device_on(&app, "Broken FX");
    fake_plugin_load_failed(&mut app, fx, "test.fx", "activate failed: boom");

    let list = app.cur.load_report.ready().expect("最後の応答の event の終わりに一覧が出る").clone();
    let plugins: Vec<(&str, &str, &str, &str)> =
        list.plugins.iter().map(|r| (r.place.as_str(), r.what.as_str(), r.why, r.detail.as_str())).collect();
    assert_eq!(
        plugins,
        vec![
            // DB に無い plugin はファイルに残した名前で出し、探す手掛かりに形式と id を添える。
            ("Gone", "Gone Synth", PluginProblem::NotInstalled.why(), "VST3 5653544753594E"),
            ("Broken FX", "Test FX", PluginProblem::LoadFailed(String::new()).why(), "activate failed: boom"),
        ]
    );
    let files: Vec<(&str, &str, &str)> = list.files.iter().map(|r| (r.place.as_str(), r.what.as_str(), r.why)).collect();
    assert_eq!(
        files,
        vec![
            ("Drums", "missing.wav", MediaProblem::Missing.why()),
            ("Drums", "broken.wav", MediaProblem::Unreadable(String::new()).why()),
        ],
        "使われていない unused.wav は出さない"
    );

    // DB に無い plugin も、読み込みに失敗した plugin と同じくインスペクタの「未ロード」に出る (再読込の対象)。
    let (_, gone) = device_on(&app, "Gone");
    assert!(matches!(app.cur.pipc.failed_plugin_loads.get(&gone), Some(PluginProblem::NotInstalled)));
    assert!(!app.cur.song_doc.is_dirty(), "開いただけで * が付かない");

    app.handle_event(AppEvent::DismissLoadReport);
    assert!(app.cur.load_report.ready().is_none() && !app.cur.load_report.is_collecting(), "閉じたら記録は捨てる");
}

/// 入っているのに探すときに読めなかったプラグインは、「入っていません」ではなくその理由で出る。1 度も読めていないファイルは
/// 名前で、前に読めていたファイルは中の id で見分ける。
#[test]
fn a_plugin_that_crashed_the_scan_is_listed_with_that_reason() {
    let dir = tempfile::tempdir().unwrap();
    let proj = save_project(dir.path(), true);
    let unreadable = |name: &str, ids: Vec<String>, problem| UnreadablePlugin {
        format: PluginFormat::Vst3,
        path: format!("/fake/{name}.vst3").into(),
        file: format!("/fake/{name}.vst3").into(),
        stamp: None,
        problem,
        ids,
    };
    for (found, why) in [
        (unreadable("Gone Synth", vec![], ScanProblem::Crashed), "探す途中で落ちました"),
        (unreadable("bundle", vec!["5653544753594E".into()], ScanProblem::Hung), "探す途中で固まりました"),
        (unreadable("Gone Synth", vec!["other".into()], ScanProblem::Crashed), "この PC に入っていません"),
    ] {
        let (mut app, _a, _p, dispatcher) = support::build_app();
        let db = support::make_plugin_db().as_ref().clone().with_unreadable(vec![found]);
        *app.ipc.rescan_result.lock().unwrap() = Some(db);
        app.handle_event(AppEvent::PluginDbRescanCompleted);
        app.handle_event(AppEvent::OpenRecent(proj.clone()));
        finish_asset_decode(&mut app, &dispatcher);
        let (synth_track, _) = device_on(&app, "Synth");
        fake_plugin_loaded(&mut app, synth_track, 0, "test.synth");
        let (fx_track, _) = device_on(&app, "Broken FX");
        fake_plugin_loaded(&mut app, fx_track, 0, "test.fx");
        let list = app.cur.load_report.ready().expect("一覧");
        let rows: Vec<_> = list.plugins.iter().map(|r| (r.what.as_str(), r.why)).collect();
        assert_eq!(rows, [("Gone Synth", why)]);
    }
}

#[test]
fn nothing_is_shown_when_everything_loads() {
    let dir = tempfile::tempdir().unwrap();
    let proj = save_project(dir.path(), false);
    let (mut app, dispatcher) = open(&proj);
    finish_asset_decode(&mut app, &dispatcher);
    let (synth_track, _) = device_on(&app, "Synth");
    fake_plugin_loaded(&mut app, synth_track, 0, "test.synth");
    assert!(app.cur.load_report.ready().is_none() && !app.cur.load_report.is_collecting());
}

/// 保存したファイルには plugin の一覧の名前が入る (別の PC で入っていなかったとき、一覧に名前で出せる)。開いた Song は
/// 触らない (名前を持たない古いファイルを開いて保存しただけで、中身が変わったことにならない)。
#[test]
fn saving_writes_plugin_names_into_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let proj = save_project(dir.path(), false);
    let (mut app, dispatcher) = open(&proj);
    finish_asset_decode(&mut app, &dispatcher);
    let (synth_track, synth) = device_on(&app, "Synth");
    fake_plugin_loaded(&mut app, synth_track, 0, "test.synth");

    app.handle_event(AppEvent::Save);
    let request = app.awaited_state_request();
    let entries = vec![SlotState { sound: 0, device_id: synth, data: Some(vec![1]), controller_state: None, param_keys: vec![], ara_archive: None, error: None, unanswered: false, editor_touch: 0, window_edits: Default::default() }];
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request, entries }));
    assert!(!app.cur.song_doc.is_dirty(), "saved: {}", app.ui_ephemeral.status_message);

    let saved = common::project::load(&proj).expect("read saved project");
    assert_eq!(saved.plugin_by_id(synth).expect("synth").name, "Test Synth");
    assert_eq!(app.cur.song_doc.song().plugin_by_id(synth).expect("synth").name, "", "開いている Song は触らない");
}

/// 読み込み中に plugin host が落ちて戻らない: 応答待ちだった plugin は「落ちた原因の候補」、読み込み済みだった
/// plugin は「host が止まっている」で一覧に出る。
#[test]
fn plugin_host_crash_while_loading_is_listed() {
    let dir = tempfile::tempdir().unwrap();
    let proj = save_project(dir.path(), true);
    let (mut app, dispatcher) = open(&proj);
    finish_asset_decode(&mut app, &dispatcher);
    let (synth_track, _) = device_on(&app, "Synth");
    fake_plugin_loaded(&mut app, synth_track, 0, "test.synth");

    // test の AppData は supervisor を持たない = 落ちた host を起こし直さない経路。
    app.handle_event(AppEvent::Plugin(PluginEvent::ChildDisconnected));

    let list = app.cur.load_report.ready().expect("host が落ちて応答待ちが消えたので確定する");
    let plugins: Vec<(&str, &str)> = list.plugins.iter().map(|r| (r.place.as_str(), r.why)).collect();
    assert_eq!(
        plugins,
        vec![
            ("Synth", PluginProblem::HostStopped.why()),
            ("Gone", PluginProblem::NotInstalled.why()),
            ("Broken FX", PluginProblem::HostCrashed.why()),
        ]
    );
}

/// plugin host が落ちたまま戻っていない (test の AppData は起こし直さない) ときに開く: 頼んでも届かないので応答待ちに
/// 積まず、すぐ「host が止まっている」で一覧が出る (積むと応答が永久に来ず、一覧も預けた再生も待ち続ける)。
#[test]
fn opening_while_plugin_host_is_down_settles() {
    let dir = tempfile::tempdir().unwrap();
    let proj = save_project(dir.path(), false);
    let (mut app, _a, _p, dispatcher) = support::build_app();
    app.handle_event(AppEvent::Plugin(PluginEvent::ChildDisconnected));
    app.handle_event(AppEvent::OpenRecent(proj));
    finish_asset_decode(&mut app, &dispatcher);

    assert!(app.cur.pipc.pending_plugin_loads.is_empty(), "届かない読み込みを待たない");
    let list = app.cur.load_report.ready().expect("待つものが無いので確定する");
    let plugins: Vec<(&str, &str)> = list.plugins.iter().map(|r| (r.place.as_str(), r.why)).collect();
    assert_eq!(plugins, vec![("Synth", PluginProblem::HostStopped.why())]);
}
