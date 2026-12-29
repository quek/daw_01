//! plugin host が crash でなく **hang** した (プロセス・パイプは生存の
//! まま `state_save` 等で停止) とき、 `RequestAllStates` の応答 (`AllStatesReceived`)
//! が永久に来ず、 `pending_state_queue` が drain しないため保存 / New / Open /
//! Open Recent / 終了(✕) が恒久ロックする。 `ChildDisconnected` も発火しないので
//! #63 の disconnect 救済 (`plugin_host_disconnect_unblocks_dirty_guard`) では救えない。
//!
//! `on_tick` の hang watchdog (`poll_state_roundtrip_watchdog`) が、 round-trip の
//! 送信時刻から一定時間応答が無ければ queue を破棄し、 保留中のガード操作を捨てて
//! 脱出口を作ることを検証する。 経過時間は `now` 引数で注入する (実時間に依存しない)。

use std::time::{Duration, Instant};

use common::protocol::{AudioCommand, AudioEvent, PluginCommand, PluginEvent, VocalSynthProgress};
use tokio::sync::mpsc::UnboundedReceiver;

use daw_gui::shutdown::QuitRequest;
use daw_gui::state::ui_ephemeral::GuardAfterSave;
use daw_gui::app::{AppData, AppEvent, DirtyGuardAction, ExportStage};
use daw_gui::event_tabs::TabEvent;

use super::support::{self, drain, load_instrument};

/// 旧独立バイナリ時代のシグネチャを保つ thin adapter (audio_rx はここで drop)。
fn build_app() -> (AppData, UnboundedReceiver<PluginCommand>) {
    let (app, plugin_rx, _audio_rx) = build_app_with_audio();
    (app, plugin_rx)
}

/// `build_app` と同じだが audio 側 receiver も返す (ExportWav の発射検証用)。
/// 戻り順が support::build_app と違う (plugin が先) のは旧シグネチャの保存。
fn build_app_with_audio() -> (
    AppData,
    UnboundedReceiver<PluginCommand>,
    UnboundedReceiver<AudioCommand>,
) {
    let (app, audio_rx, plugin_rx, _dispatcher) = support::build_app();
    (app, plugin_rx, audio_rx)
}

/// 過去に始まった round-trip として watchdog を発火させる「未来」時刻。
/// `Instant + Duration` は underflow しないので安全。
fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(120)
}

/// 応答が来なくても、閾値までは待つ (重い処理の途中の host を見限らない)。
#[test]
fn a_slow_host_is_not_given_up_before_the_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _rx) = build_app();
    load_instrument(&mut app);
    app.cur.song_doc.file_path = Some(dir.path().join("proj.daw"));
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    app.handle_event(AppEvent::DirtyGuardSave);
    app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(5));
    assert!(!app.cur.pipc.pending_state_queue.is_empty());
    let waits = GuardAfterSave { project: app.pk(), action: DirtyGuardAction::Quit(QuitRequest::USER) };
    assert_eq!(app.ui_ephemeral.guard_after_save, Some(waits));
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Answer {
    Save,
    Discard,
    Cancel,
}

/// 終了の確認が出た所の、窓でも曲でも作業した app。`hung` = host が固まっている (`false` = 居ない)。
fn asked_on_quit(data: &std::path::Path, saved: Option<&std::path::Path>, hung: bool) -> AppData {
    let (mut app, _rx) = build_app();
    app.ui_prefs.app_dirs = Some(common::app_dirs::AppDirs::under(data.to_path_buf()));
    load_instrument(&mut app);
    let device_id = app.cur.song_doc.song().tracks[0].plugins().next().expect("synth").id;
    if let Some(path) = saved {
        app.cur.song_doc.file_path = Some(path.to_path_buf());
        app.handle_event(AppEvent::Save);
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates {
            project: app.pk(),
            request: app.awaited_state_request(),
            entries: Vec::new(),
        }));
    }
    app.edit_song(|song| song.bpm = 133.0);
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginStateChanged { device: app.dev(device_id) }));
    if !hung {
        app.ipc.plugin_tx = None;
    }
    app.handle_event(AppEvent::Quit(QuitRequest::USER));
    app.poll_state_roundtrip_watchdog(far_future());
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(QuitRequest::USER)), "聞く");
    app
}

/// plugin host が固まっていても居なくても、「保存して終了」で、曲を失わずに 1 度で終われる。設定が古いことは、次の起動で
/// 知らせる。取りやめれば、そのまま残る。
#[test]
fn a_dead_plugin_host_never_costs_the_song_on_quit() {
    for hung in [true, false] {
        for has_file in [true, false] {
            for answer in [Answer::Save, Answer::Discard, Answer::Cancel] {
                let case = format!("hung {hung}, file {has_file}, {answer:?}");
                let dir = tempfile::tempdir().unwrap();
                let (data, path) = (dir.path().join("data"), dir.path().join("proj").join("proj.daw"));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let mut app = asked_on_quit(&data, has_file.then_some(&path), hung);
                let bpm = |path: &std::path::Path| common::project::load_project(path).ok().map(|p| p.song.bpm);
                match answer {
                    Answer::Save => save_and_quit(&mut app, &path, has_file),
                    Answer::Discard => app.handle_event(AppEvent::DirtyGuardDiscard),
                    Answer::Cancel => app.handle_event(AppEvent::DirtyGuardCancel),
                }
                assert_eq!(app.shutdown.is_shutting_down(), answer != Answer::Cancel, "{case}");
                let written = match answer {
                    Answer::Save => Some(133.0),
                    _ => has_file.then_some(120.0),
                };
                assert_eq!(bpm(&path), written, "{case}");
                assert_eq!(app.cur.song_doc.song().bpm, 133.0, "{case}");
                app.poll_shutdown();

                let (mut next, _rx) = build_app();
                next.ui_prefs.app_dirs = app.ui_prefs.app_dirs.clone();
                next.reopen_held_over_docs();
                let told = &next.ui_ephemeral.status_message;
                assert_eq!(told.contains("proj") && told.contains("応答しなかった"), answer == Answer::Save, "{case}: {told}");
            }
        }
    }
}

/// 「保存して終了」と答えて、保存先が要れば選び、host の応答を待ち切る。
fn save_and_quit(app: &mut AppData, path: &std::path::Path, has_file: bool) {
    if has_file {
        app.handle_event(AppEvent::DirtyGuardSave);
    } else {
        // 保存先のダイアログを開いた後の形 (本物は開かない)。
        let action = app.ui_ephemeral.dirty_guard.take().expect("asked");
        let key = app.pk();
        let request = app.ui_ephemeral.save_as_dialog.press(key, &mut app.ui_ephemeral.status_message).expect("dialog");
        app.ui_ephemeral.guard_after_save = Some(GuardAfterSave { project: key, action });
        app.handle_event(AppEvent::SaveAsResolved { request, path: Some(path.to_path_buf()), overwrite_asked: false });
    }
    app.poll_state_roundtrip_watchdog(far_future());
}

/// Deferred edit (track 削除) の round-trip 中に host が hang し、 さらにその間に
/// Open Recent が保留 (`guard_pending_action`) されていた場合、 watchdog は queue と
/// 保留操作を破棄する。 削除は **適用されない** (= 完了ハンドラが走らない) ので
/// project は無傷で残る。
#[test]
fn hang_during_deferred_edit_aborts_without_applying_edit() {
    let (mut app, _rx) = build_app();
    load_instrument(&mut app); // plugin あり → DeleteTracks は deferred round-trip。
    // id は必ず採番し直す (clone のまま push すると同 id が 2 本並び、 安定 id での
    // 削除が意図しない方を指す)。
    let extra = app.cur.song_doc.song().tracks[0].clone();
    let target_id = app
        .edit_song(|song| {
            let id = song.alloc_track_id();
            let mut t = extra;
            t.id = id;
            song.tracks.push(t);
            id
        })
        .expect("edit_song");
    let track_count = app.cur.song_doc.song().tracks.len();

    app.handle_event(AppEvent::DeleteTracks(vec![target_id]));
    assert!(
        !app.cur.pipc.pending_state_queue.is_empty(),
        "deferred delete round-trip in flight"
    );

    // round-trip 中にタブを閉じる → 完了まで保留。
    let key = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    assert_eq!(
        app.cur.pipc.guard_pending_action,
        Some(DirtyGuardAction::CloseTabs(vec![key])),
        "close deferred until the queue drains"
    );

    // host hang → watchdog 発火。
    app.poll_state_roundtrip_watchdog(far_future());
    assert!(app.cur.pipc.pending_state_queue.is_empty(), "queue cleared");
    assert!(
        app.cur.pipc.guard_pending_action.is_none(),
        "stuck queue-drain action dropped"
    );
    // 削除は完了ハンドラ (on_all_states_from_child) でしか実行されない。 watchdog は
    // それを呼ばないので track は残る (= データ破壊しない)。
    assert_eq!(
        app.cur.song_doc.song().tracks.len(),
        track_count,
        "deferred delete was NOT applied (project intact)"
    );
}

/// round-trip が無いときの watchdog は完全に no-op (誤って状態を壊さない)。
#[test]
fn watchdog_is_noop_when_no_roundtrip_in_flight() {
    let (mut app, _rx) = build_app();
    assert!(app.cur.pipc.pending_state_queue.is_empty());

    app.poll_state_roundtrip_watchdog(far_future());

    assert!(app.cur.pipc.pending_state_queue.is_empty());
    assert!(app.ui_ephemeral.guard_after_save.is_none());
    assert!(app.cur.pipc.guard_pending_action.is_none());
    assert!(app.ui_ephemeral.status_message.is_empty(), "no spurious notification");
}

/// review finding #1: export 進行中は handle_event の gate が `AllStatesReceived` を
/// drop するので、 その間に watchdog が発火すると「応答が gate に食われただけ」の save を
/// hang と誤判定して中止してしまう。 export 中は watchdog を抑制し、 export 後に再評価する。
#[test]
fn watchdog_suppressed_during_export_then_fires_after() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app();
    load_instrument(&mut app);
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Save);
    assert!(!app.cur.pipc.pending_state_queue.is_empty(), "save round-trip in flight");

    // export 進行中を模す。 閾値を遥かに超えても抑制される。
    app.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 0 });
    app.poll_state_roundtrip_watchdog(far_future());
    assert!(
        !app.cur.pipc.pending_state_queue.is_empty(),
        "watchdog must not fire while an export gates the response"
    );

    // video export の音声前段 (export_stage 未設定でも pending_video_export で gate) も抑制。
    app.cur.transport.export_stage = None;
    app.cur.transport.pending_video_export = Some(daw_gui::state::transport::PendingVideoExport {
        path: std::path::PathBuf::from("C:/out.mp4"),
        range_beats: None,
        opts: daw_gui::state::transport::VideoExportOpts { resolution: (1920, 1080), framerate: 30.0, screen: false },
        rendering_lead: false,
        capture: None,
    });
    app.poll_state_roundtrip_watchdog(far_future());
    assert!(
        !app.cur.pipc.pending_state_queue.is_empty(),
        "watchdog also suppressed while a video export is pending"
    );

    // gate 解除後は、 真に応答が来ない round-trip を改めて閾値超過で reap する。
    app.cur.transport.pending_video_export = None;
    app.poll_state_roundtrip_watchdog(far_future());
    assert!(
        app.cur.pipc.pending_state_queue.is_empty(),
        "watchdog fires once the export gate is lifted"
    );
}

/// review finding #2: plugin host が居ない (crash 後 respawn 断念で plugin_tx=None) のに
/// song に plugin が在る degraded 状態で Save すると、 旧実装は届かない RequestAllStates に
/// 30s 武装してから中止していた。 host 不在は dispatch 時点で分かるので、 30s 待たず
/// **即** round-trip を破棄し、最後に受け取った設定で書く。
#[test]
fn saving_without_a_plugin_host_writes_the_last_settings_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app();
    load_instrument(&mut app); // song_has_plugin() == true。
    // crash 後 respawn 断念で host が居ない状況を模す (plugin_tx=None、 song は plugin 保持)。
    app.ipc.plugin_tx = None;
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});

    app.handle_event(AppEvent::Save);

    // dispatch が host 不在を検知して即 abort。 watchdog (30s) を一切回さずに queue は空。
    assert!(
        app.cur.pipc.pending_state_queue.is_empty(),
        "no doomed round-trip is armed when there is no host to answer"
    );
    assert!(app.ui_ephemeral.status_message.contains("最後に受け取った設定で保存しました"), "{}", app.ui_ephemeral.status_message);
    assert!(path.exists() && !app.cur.song_doc.is_dirty());

    // 以後もガードは生きている (恒久ロックしない)。
    app.cur.song_doc.normalize(|_| {});
    let key = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    assert_eq!(
        app.ui_ephemeral.dirty_guard,
        Some(DirtyGuardAction::CloseTabs(vec![key])),
        "dirty guard still works in the degraded no-host state"
    );
}

/// round-trip が応答 (`AllStatesReceived`) で正常完了したら、 その後に watchdog が
/// 過去 deadline で呼ばれても発火しない (= deadline が解除されている)。
#[test]
fn watchdog_does_not_fire_after_roundtrip_completes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app();
    load_instrument(&mut app);
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Save);
    assert!(!app.cur.pipc.pending_state_queue.is_empty(), "save round-trip in flight");

    // 正常応答で完了。
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries: Vec::new() }));
    assert!(app.cur.pipc.pending_state_queue.is_empty(), "queue drained on response");
    assert!(path.exists(), "project saved");

    // 完了後は watchdog が発火しない (deadline 解除済み)。
    app.poll_state_roundtrip_watchdog(far_future());
    assert!(
        app.ui_ephemeral.status_message.is_empty() || !app.ui_ephemeral.status_message.contains("応答しない"),
        "no hang notification after a clean completion"
    );
}

/// plugin の再初期化を待っている間のキャンセルは、返事が来たところで、まだ送っていない書き出しごと畳む (送って
/// しまうと、engine が書き出しの頭でキャンセルの印を消すので完走する)。返事までは画面をロックしたままにする。
#[test]
fn cancel_while_plugins_reinit_drops_the_stashed_export() {
    let (mut app, _plugin_rx, mut audio_rx) = build_app_with_audio();
    app.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 0 });
    app.cur.transport.pending_export =
        Some((std::path::PathBuf::from("/nonexistent/out.wav"), None, common::protocol::WavExportKind::VideoLead));
    app.handle_event(AppEvent::CancelExport);
    assert!(app.cur.transport.export_stage.is_some(), "返事が来るまで次の書き出しを始めさせない");
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginsReinitDone { project: Some(app.pk()), request: app.cur.pipc.reinit_request }));
    assert!(app.cur.transport.pending_export.is_none() && app.cur.transport.export_stage.is_none());
    assert!(!drain(&mut audio_rx).iter().any(|m| matches!(m, AudioCommand::ExportWav { .. })));
}

/// gate を開け過ぎていないことの確認: export 中、 song を変える user 操作
/// (`SetTrackVolume`) は従来どおり drop される (render desync 防止)。
#[test]
fn export_gate_still_blocks_song_mutations() {
    let (mut app, _plugin_rx, _audio_rx) = build_app_with_audio();
    let track_id = app.cur.song_doc.song().tracks[0].id;
    app.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 0 });

    app.handle_event(AppEvent::SetTrackVolume {
        track: track_id,
        amp: 0.137,
    });

    let vol = app
        .cur.song_doc.song()
        .tracks
        .iter()
        .find(|t| t.id == track_id)
        .map(|t| t.volume);
    assert_ne!(
        vol,
        Some(0.137),
        "song-mutating user events stay gated during export"
    );
}

/// gate 反転 (allow-list → block-list) の回帰。 export 中でも block-list 外の
/// protocol event は default で流れる (= 「新 variant を allow に入れ忘れ →
/// GUI 永久ロック」 class が構造的に消えた)。 一方、 走行中 render を壊す host
/// 再構成 round-trip は引き続き drop される。
#[test]
fn export_gate_flows_default_events_but_blocks_host_reconfig() {
    let (mut app, mut plugin_rx, _audio_rx) = build_app_with_audio();
    app.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 0 });

    // (1) 正例: 旧 allow-list に無かった VoicevoxSynthStatus は今 export 中も流れ、
    //     handler が status entry を作る。 追加した variant を何もせず default で
    //     通す = 「allow 忘れ → deadlock」 が不能。
    app.handle_event(AppEvent::Plugin(PluginEvent::VoicevoxSynthStatus {
        device: app.dev(7),
        progress: VocalSynthProgress { busy: true, ..Default::default() },
    }));
    assert!(
        app.cur.pvv.voicevox_synth_status.contains_key(&7),
        "block-list 外の event は export 中も流れて処理される (positive-default)"
    );

    // (2) 反例: host を再構成する round-trip は block-list で drop される。
    //     BounceClipFxComplete の handler は pending 無しでも防御的に
    //     SetRenderMode(Realtime) を plugin へ送るので、 block されれば handler に
    //     到達せず、 その送信も起きない。
    let _ = drain(&mut plugin_rx); // setup 由来の command を掃除
    app.handle_event(AppEvent::Audio(AudioEvent::BounceClipFxComplete {
        project: app.pk(),
        path: std::path::PathBuf::from("x.wav"),
        source_track: 0,
        source_clip: 0,
        error: None,
        frames: 0,
    }));
    assert!(
        drain(&mut plugin_rx).is_empty(),
        "host 再構成 round-trip (BounceClipFxComplete) は export 中 block-list で drop される"
    );
}

/// 焼き終えた知らせには、プラグインを実時間の処理に戻し、戻し終えてから返事をする (engine はそれを待って、全部のタブの
/// 再生を続ける)。焼いていたタブがもう閉じていても、返事をする。host が居なければ、待たせない。
#[test]
fn 焼き終えたら_プラグインを戻し終えてから_engine_に知らせる() {
    let (mut app, mut plugin_rx, mut audio_rx) = build_app_with_audio();
    let baked = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    app.handle_event(AppEvent::Tab(TabEvent::Close(baked)));
    assert!(app.tab(baked).is_none(), "前提: 閉じた");
    let released = |rx: &mut UnboundedReceiver<AudioCommand>, n: u64| {
        drain(rx).iter().any(|m| matches!(m, AudioCommand::BakePluginsReleased { request } if *request == n))
    };
    drain(&mut plugin_rx);
    app.handle_event(AppEvent::Audio(AudioEvent::BakeReleasesPlugins { request: 7 }));
    assert!(matches!(drain(&mut plugin_rx)[..], [PluginCommand::ReleaseFromBake { request: 7 }]));
    assert!(!released(&mut audio_rx, 7));
    // 中止した初期化の、遅れて届いた返事では再開しない。
    let project = app.pk();
    app.handle_event(AppEvent::Plugin(PluginEvent::DevicesReinitDone { project, request: 7 }));
    assert!(!released(&mut audio_rx, 7));
    app.handle_event(AppEvent::Plugin(PluginEvent::BakeReleased { request: 7 }));
    assert!(released(&mut audio_rx, 7));

    app.ipc.plugin_tx = None;
    app.handle_event(AppEvent::Audio(AudioEvent::BakeReleasesPlugins { request: 8 }));
    assert!(released(&mut audio_rx, 8), "host が居ない");
}
