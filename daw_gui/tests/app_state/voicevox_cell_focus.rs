//! r.md #87 — ランチャーのセルと VOICEVOX の噛み合わせ。
//!
//! ここで守るのは **壊れても静かに壊れる** 2 つだけ:
//!
//! - 合成順序ヒント (`SetVocalSynthPriority`) が **合成タイムラインの座標**で送られること。
//!   song の playhead に戻ると、セルはアレンジの終端より後ろの仮想区間に置かれている
//!   ぶん常に最遠 = 最後に回され、「セルの ▶ を押しても当分歌わない」になる。待てば
//!   いつかは鳴るので、ログにも `*` にも出ない。
//! - 口パクの生成物が入力を失ったら消えること。残ると **歌が無いのに口だけ動く**。
//!   再生成の経路 (`mark_lipsync_dirty`) は binding を持つ track が居なければ何も
//!   しないので、一度取り残されると二度と片付かない。
//! - r.md #130: 歌が移調に追従し (セルは曲の基準値)、焼き込みの間だけ書いた音で合成を頼むこと。
//!   外れても歌声が伴奏と別のキーで鳴るだけで、ログにも `*` にも出ない。

use std::sync::Arc;

use common::model::{Clip, ClipContent, ImageContent, MidiContent, MouthMap, Note, PluginInstance, SessionClip, Track};
use common::model::Device;
use common::plugin_format::PluginFormat;
use common::port_config::PortConfig;
use common::protocol::PluginCommand;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent, EditSurface, LoadedDeviceInfo};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::event_launcher::LauncherRow;

fn build_app() -> (AppData, UnboundedReceiver<PluginCommand>) {
    let (audio_tx, _audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let app = AppData::new(audio_tx, plugin_tx, None, None, event_dispatcher, job_dispatcher, None, None, 48_000);
    (app, plugin_rx)
}

/// 歌詞つき note 1 つを持つ MIDI content。
fn sing_content(song: &mut common::model::Song, lyric: &str) -> common::model::ContentId {
    let cid = song.alloc_content_id();
    song.clip_contents.insert(
        cid,
        ClipContent::Midi(MidiContent {
            notes: vec![Note {
                id: 1,
                start_beat: 0.0,
                duration_beats: 1.0,
                pitch: 60,
                velocity: 100,
                muted: false,
                probability: 100, feel: Default::default(),
            }],
            next_note_id: 2,
            lyric_text: lyric.into(),
            ..Default::default()
        }),
    );
    cid
}

/// 送信済み `PluginCommand` を全部取り出す。
fn drain(rx: &mut UnboundedReceiver<PluginCommand>) -> Vec<PluginCommand> {
    let mut out = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        out.push(msg);
    }
    out
}

/// 1 回の `sync_vocal_metadata` が送った `(順序ヒント, セル `clip_id` の区間原点)`。
/// **ヒントの正しさは metadata 自身と突き合わせて判定する** — 期待値を計算式で
/// 書き写すと本番の算術の写経になるので、同じ送信に載っている `cell_base_beat`
/// (= builtin が buffer 位置を解くのに使う値そのもの) を基準にする。
fn priority_and_cell_base(msgs: &[PluginCommand], cell_clip_id: u32) -> (f64, f64) {
    let hint = msgs
        .iter()
        .find_map(|m| match m {
            PluginCommand::SetVocalSynthPriority { playhead_beats, .. } => Some(*playhead_beats),
            _ => None,
        })
        .expect("順序ヒントが送られている");
    let base = msgs
        .iter()
        .find_map(|m| match m {
            PluginCommand::SetBuiltinPluginNoteMetadata { entries, .. } => entries
                .iter()
                .find(|e| e.clip_id == cell_clip_id)
                .map(|e| e.cell_base_beat),
            _ => None,
        })
        .expect("セルの note metadata が送られている");
    (hint, base)
}

/// vocal track (id 1 / device 5) + アレンジの歌 clip (id 1) + 列 0 のセル (id 2)。
fn app_with_vocal_cell() -> (AppData, UnboundedReceiver<PluginCommand>) {
    let (mut app, rx) = build_app();
    app.edit_song(|song| {
        song.tracks.clear();
        song.scenes.clear();
        let scene_id = song.push_scene();
        let arrangement = sing_content(song, "あ");
        let cell = sing_content(song, "い");
        song.tracks.push(Track {
            id: 1,
            next_clip_id: 3,
            devices: vec![Device::Plugin(PluginInstance {
                id: 5,
                ..PluginInstance::with_ports(
                    common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
                    PluginFormat::Builtin,
                    PortConfig {
                        has_note_input: true,
                        has_audio_output: true,
                        ..Default::default()
                    },
                )
            })],
            clips: vec![Clip {
                id: 1,
                start_beat: 0.0,
                length_beats: 32.0,
                content_id: arrangement,
                ..Clip::default()
            }],
            session_clips: vec![SessionClip {
                scene_id,
                clip: Clip {
                    id: 2,
                    length_beats: 4.0,
                    content_id: cell,
                    ..Clip::default()
                },
                launch: common::model::LaunchSettings::default(),
            }],
            ..Track::default()
        });
        song.ids.next_track_id = 2;
    });
    app.cur.pipc.loaded_devices.insert(
        5,
        LoadedDeviceInfo {
            plugin_id_str: common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
            token: common::protocol::InstanceToken(1), sound: 0,
        },
    );
    app.cur.transport.playhead_beat = Some(0.0);
    (app, rx)
}

/// セルを選んでいる (= セル面が直近に触った面) 間は、順序ヒントが **そのセルの
/// 仮想区間**を指す。アレンジを触っている間は playhead のまま = セルは後回し。
#[test]
fn 選んだセルが合成順序ヒントの座標を決める() {
    let (mut app, mut rx) = app_with_vocal_cell();
    let cell = app
        .cell_in_row_at_scene(LauncherRow::Track(1), app.cur.song_doc.song().scenes[0].id)
        .expect("列 0 にセルが居る");
    app.cur.selection.selected_launcher_cells = vec![cell];
    app.cur.selection.last_edit_select = Some(EditSurface::LauncherCells);

    app.sync_vocal_metadata();
    let msgs = drain(&mut rx);
    // 順序ヒントは metadata より **先**に届く必要がある (合成順序は job を積んだ
    // 瞬間に 1 度だけ決まるので、後から送っても その job には効かない)。
    assert!(
        matches!(msgs.first(), Some(PluginCommand::SetVocalSynthPriority { .. })),
        "順序ヒントは note metadata より先に送る: {msgs:?}"
    );
    let (hint, base) = priority_and_cell_base(&msgs, 2);
    assert!(base > 0.0, "セルはアレンジの終端より後ろの仮想区間に置かれる");
    assert!(
        (hint - base).abs() <= 1e-9,
        "選んだセルの区間の先頭を指す: hint={hint} base={base}"
    );

    // アレンジ側へ戻る (= セル選択が降りる) → ヒントは song の playhead。
    // セル選択とアレンジの選択は排他なので、「アレンジを触った」は選択を捨てる
    // ことで表す (r.md #90 / `drop_cell_selection_if_arrangement`)。
    app.cur.pvv.voicevox_metadata_sent.clear();
    app.handle_event(AppEvent::ClearSelection);
    app.sync_vocal_metadata();
    let msgs = drain(&mut rx);
    let (hint, base) = priority_and_cell_base(&msgs, 2);
    assert!(
        (hint - 0.0_f64).abs() <= 1e-9 && hint < base,
        "セルを触っていなければアレンジの playhead を指す (セルの合成が割り込まない): hint={hint}"
    );
}

/// 歌うトラックに作った Text のセルは、アレンジの後ろの自分の区間で読み上げる。声は歌手を引き継がず既定の話者
/// (歌手の番号を読み上げへ渡すと engine に断られる)。
#[test]
fn テキストのセルは自分の区間で読み上げる() {
    let (mut app, mut rx) = app_with_vocal_cell();
    app.edit_song(|song| song.tracks[0].clips[0].speaker_id = 3001);
    app.handle_event(AppEvent::Launcher(daw_gui::event_launcher::LauncherEvent::CreateTextCell {
        row: LauncherRow::Track(1),
        scene_index: 1,
    }));
    app.sync_vocal_metadata();
    let spoken: Vec<_> = drain(&mut rx)
        .into_iter()
        .filter_map(|m| match m {
            PluginCommand::SetBuiltinPluginNoteMetadata { talk, .. } => Some(talk),
            _ => None,
        })
        .flatten()
        .collect();
    let [talk] = spoken.as_slice() else { panic!("読み上げは 1 つ: {spoken:?}") };
    assert!(talk.cell_base_beat > 32.0 && talk.start_beat == talk.cell_base_beat, "{talk:?}");
    assert_eq!(talk.speaker_id, common::voicevox::DEFAULT_TALK_SPEAKER_ID);
}

/// 行がセルを鳴らしていれば、選択に頼らずその座標で送る (アレンジの clip は
/// そもそも鳴らない行なので、playhead を送る意味が無い)。
#[test]
fn 鳴っている行はそのセルの座標で送る() {
    let (mut app, mut rx) = app_with_vocal_cell();
    // 行がセルを鳴らす状態 (= engine 未接続なら `Song` の起点がそのまま走行状態)。
    app.edit_song(|song| {
        song.track_by_id_mut(1).unwrap().launcher =
            common::model::RowPlayback::Launcher { clip_id: 2 };
    });
    app.cur.selection.selected_launcher_cells.clear();
    app.cur.selection.last_edit_select = None;

    app.sync_vocal_metadata();
    let msgs = drain(&mut rx);
    let (hint, base) = priority_and_cell_base(&msgs, 2);
    assert!(
        (hint - base).abs() <= 1e-9,
        "鳴っているセルの区間を指す: hint={hint} base={base}"
    );
}

// ---------------------------------------------------------------------------
// r.md #130 グローバルトランスポーズ
// ---------------------------------------------------------------------------

/// 最後に送った note metadata の `(clip_id, 歌う音程)`。
fn sung_pitches(msgs: &[PluginCommand]) -> Vec<(u32, u8)> {
    msgs.iter()
        .rev()
        .find_map(|m| match m {
            PluginCommand::SetBuiltinPluginNoteMetadata { entries, .. } => {
                Some(entries.iter().map(|e| (e.clip_id, e.pitch)).collect())
            }
            _ => None,
        })
        .expect("note metadata が送られている")
}

/// 移調した曲の歌は **移調した音程** で合成を頼む — アレンジの clip はノートの拍の移調量 (レーンがあればレーン)、
/// 曲の位置を持たないセルは曲の基準値。そのトラックを **焼いている間** (合成待ち → offline render) は書いた音で
/// 頼み、焼き終えたら移調込みへ戻す (焼いた音はもう一度移調に追従するので、移調を焼き込むと二重になる)。
/// 送り直しは差分キャッシュの比較だけで起きる (音程が metadata に載っているので)。
#[test]
fn 移調した歌は移調した音程で合成し_焼いている間だけ書いた音で頼む() {
    let (mut app, mut rx) = app_with_vocal_cell();
    let dir = tempfile::tempdir().expect("tempdir");
    app.cur.song_doc.file_path = Some(dir.path().join("proj.daw"));
    app.handle_event(AppEvent::SetSongTranspose(3));
    app.sync_vocal_metadata();
    assert_eq!(sung_pitches(&drain(&mut rx)), vec![(1, 63), (2, 63)]);

    app.edit_song(|song| {
        let lane = common::model::AutomationLane::new(common::model::AutomationTarget::SongTranspose, -5.0);
        song.song_lanes.push(common::model::AutomationLane { id: 1, ..lane });
    });
    app.sync_vocal_metadata();
    assert_eq!(sung_pitches(&drain(&mut rx)), vec![(1, 55), (2, 63)], "アレンジはレーン、セルは基準値");

    app.handle_event(AppEvent::BounceClipInPlace(common::model::ClipKey { track_id: 1, clip_id: 1 }));
    assert!(app.cur.pipc.pending_vocal_synth_bounce.is_some(), "前提: 歌唱の合成待ちに入った");
    assert_eq!(sung_pitches(&drain(&mut rx)), vec![(1, 60), (2, 60)], "焼いている間は書いた音");

    app.cur.pipc.pending_vocal_synth_bounce = None;
    app.sync_vocal_metadata();
    assert_eq!(sung_pitches(&drain(&mut rx)), vec![(1, 55), (2, 63)], "焼き終えたら移調込みへ戻す");
}

/// 歌を録っている最中にそのクリップを焼くと、録音を終えてから合成を頼む — 押したままの音も、そこまでの長さで歌う。合成を待つ
/// 間に録り足したら、録り終えた曲で合成からやり直す。焼けないなら録音は続く。
#[test]
fn 録っている歌を焼くと_録り終えた長さで合成を頼む() {
    let (mut app, mut rx) = app_with_vocal_cell();
    let tick = |app: &mut AppData, beat: f64| {
        let (project, samples) = (app.pk(), (beat * 24_000.0) as u64);
        app.handle_event(AppEvent::Tick { project, samples, beat, preroll: 0, playing: true, recording_live: true });
    };
    app.handle_event(AppEvent::ToggleTrackArmed(1));
    app.handle_event(AppEvent::ToggleMidiRecording);
    tick(&mut app, 1.0);
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 64, velocity: 100 });
    tick(&mut app, 3.0);
    drain(&mut rx);
    let bounce = |app: &mut AppData| app.handle_event(AppEvent::BounceClipInPlace(common::model::ClipKey { track_id: 1, clip_id: 1 }));
    let sung = |msgs: &[PluginCommand], pitch: u8| {
        let entries = msgs.iter().rev().find_map(|m| match m {
            PluginCommand::SetBuiltinPluginNoteMetadata { entries, .. } => Some(entries),
            _ => None,
        })?;
        entries.iter().find(|e| e.clip_id == 1 && e.pitch == pitch).map(|e| e.duration_beats)
    };

    bounce(&mut app);
    assert!(app.cur.pipc.pending_vocal_synth_bounce.is_none(), "置き場が無いので断る: {}", app.ui_ephemeral.status_message);
    assert!(app.cur.recording.requested, "断られたら録音は続く");

    let dir = tempfile::tempdir().expect("tempdir");
    app.cur.song_doc.file_path = Some(dir.path().join("proj.daw"));
    bounce(&mut app);
    assert!(app.cur.pipc.pending_vocal_synth_bounce.is_some(), "前提: 歌唱の合成待ちに入った");
    assert!(!app.cur.recording.requested);
    let msgs = drain(&mut rx);
    assert_eq!(sung(&msgs, 64), Some(2.0), "{msgs:?}");
    assert!(app.ui_ephemeral.status_message.contains("録音を終えました"), "{}", app.ui_ephemeral.status_message);

    app.handle_event(AppEvent::ToggleMidiRecording);
    tick(&mut app, 4.0);
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 67, velocity: 100 });
    tick(&mut app, 5.5);
    let ready = |app: &AppData| {
        let device = common::protocol::DeviceAddr { project: app.pk(), device_id: 5 };
        AppEvent::Plugin(common::protocol::PluginEvent::VocalSynthReady { device, request: app.cur.pipc.vocal_synth_request, finished: true })
    };
    let done = ready(&app);
    app.handle_event(done);
    assert!(app.cur.pipc.pending_clip_fx_bounce.is_none(), "録り足した歌の合成を待たずに焼いた");
    assert!(app.cur.pipc.pending_vocal_synth_bounce.is_some() && !app.cur.recording.requested, "合成からやり直す");
    assert_eq!(sung(&drain(&mut rx), 67), Some(1.5));
    let done = ready(&app);
    app.handle_event(done);
    assert!(app.cur.pipc.pending_clip_fx_bounce.is_some(), "焼き始める: {}", app.ui_ephemeral.status_message);
}

// ---------------------------------------------------------------------------
// 口パク生成物の孤児
// ---------------------------------------------------------------------------

/// vocal track (id 1) → 口 track (id 2)。口 track には生成済みの
/// `auto_lipsync` clip と列 0 の `auto_lipsync` セルが載っている。
fn app_with_generated_lipsync(sources: u32) -> AppData {
    let (mut app, _rx) = build_app();
    app.edit_song(|song| {
        song.tracks.clear();
        song.scenes.clear();
        let scene_id = song.push_scene();
        for i in 0..sources {
            let cid = sing_content(song, "あ");
            song.tracks.push(Track {
                id: 1 + i,
                next_clip_id: 2,
                lipsync_target_track: Some(100),
                clips: vec![Clip {
                    id: 1,
                    length_beats: 4.0,
                    content_id: cid,
                    ..Clip::default()
                }],
                ..Track::default()
            });
        }
        let img = song.alloc_content_id();
        song.clip_contents
            .insert(img, ClipContent::Image(ImageContent { events: vec![] }));
        let cell_img = song.alloc_content_id();
        song.clip_contents
            .insert(cell_img, ClipContent::Image(ImageContent { events: vec![] }));
        song.tracks.push(Track {
            id: 100,
            next_clip_id: 3,
            mouth_map: Some(MouthMap { closed: 9, ..Default::default() }),
            clips: vec![Clip {
                id: 1,
                length_beats: 4.0,
                content_id: img,
                auto_lipsync: true,
                ..Clip::default()
            }],
            session_clips: vec![SessionClip {
                scene_id,
                clip: Clip {
                    id: 2,
                    length_beats: 4.0,
                    content_id: cell_img,
                    auto_lipsync: true,
                    ..Clip::default()
                },
                launch: common::model::LaunchSettings::default(),
            }],
            launcher: common::model::RowPlayback::Launcher { clip_id: 2 },
            ..Track::default()
        });
        song.ids.next_track_id = 101;
    });
    app
}

/// 最後のソースを消したら、口 track の生成物 (アレンジの clip と列のセルの両方) が
/// 消え、そのセルを鳴らしていた行は停止に落ちる。
#[test]
fn 最後のソースを消すと口パクの生成物が残らない() {
    let mut app = app_with_generated_lipsync(1);
    app.handle_event(AppEvent::DeleteTracks(vec![1]));

    let song = app.cur.song_doc.song();
    let mouth = song.track_by_id(100).expect("口 track は残る");
    assert!(
        mouth.clips.iter().all(|c| !c.auto_lipsync),
        "アレンジの auto_lipsync clip が残っている"
    );
    assert!(
        mouth.session_clips.iter().all(|c| !c.clip.auto_lipsync),
        "列の auto_lipsync セルが残っている (撃つと歌が無いのに口だけ動く)"
    );
    assert_eq!(
        mouth.launcher,
        common::model::RowPlayback::LauncherStopped,
        "消えたセルを指したままにしない"
    );
}

/// ソースが 1 つでも残っていれば触らない (掃除が過剰に効いて口が消えない)。
#[test]
fn ソースが残っていれば口パクの生成物は消えない() {
    let mut app = app_with_generated_lipsync(2);
    app.handle_event(AppEvent::DeleteTracks(vec![1]));

    let song = app.cur.song_doc.song();
    let mouth = song.track_by_id(100).expect("口 track");
    assert!(mouth.clips.iter().any(|c| c.auto_lipsync));
    assert!(mouth.session_clips.iter().any(|c| c.clip.auto_lipsync));
}

/// 口 track 側を消したら、ソースに残る dangling binding を落とす
/// (残すと編集のたびに口パク再生成の debounce が空回りする)。
#[test]
fn 口トラックを消すと出力先の参照が残らない() {
    let mut app = app_with_generated_lipsync(1);
    app.handle_event(AppEvent::DeleteTracks(vec![100]));

    let song = app.cur.song_doc.song();
    assert_eq!(song.track_by_id(1).expect("vocal").lipsync_target_track, None);
}
