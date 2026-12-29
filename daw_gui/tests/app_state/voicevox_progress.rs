//! VOICEVOX wav 合成 / 口パク生成の進行状態可視化の回帰テスト。
//!
//! 検証する `AppData` 状態機械:
//! - `VoicevoxSynthStatus` IPC → `voicevox_synth_status` map の busy/failing/進捗更新、
//!   idle かつ非failing の entry 掃除。
//! - `voicevox_engine_unreachable` の閾値判定 (= failing が `VOICEVOX_ENGINE_WARNING`
//!   以上継続したら engine 未接続として警告) と `voicevox_animating` の連動。
//! - `LipsyncGenerated` は、聞けなかった (`clips: None`) ときも `lipsync_inflight` を外す。
//! - 口パクは、声の合成が済んでから作り直す。書き出しの間は待ち、済んだら作り直す。動画の書き出しは口パクを待つ。
//! - track → builtin VOICEVOX device_id の解決と、r.md #75 の**フレーズ単位**の進捗集計
//!   (`voicevox_pending_phrase_count`) / **クリップ単位**のスピナー判定
//!   (`clip_wav_synthesizing`)。歌唱クリップも読み上げ (Text) クリップも
//!   `pending_clips` 経由で点く。

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::model::{Clip, PluginInstance, Track};
use common::model::Device;
use common::plugin_format::PluginFormat;
use common::port_config::PortConfig;
use common::protocol::{
    AudioEvent, PluginCommand, PluginEvent, VocalSynthFailure, VocalSynthProgress,
};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent, ExportStage, FileDialogKind, LoadedDeviceInfo, VOICEVOX_ENGINE_WARNING};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::state::project::LipsyncTicket;
use daw_gui::state::transport::VideoExportOpts;

fn build_app() -> (AppData, UnboundedReceiver<PluginCommand>) {
    let (audio_tx, _audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let event_dispatcher_dyn: Arc<dyn BackgroundDispatcher> = event_dispatcher.clone();
    let app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None,
        event_dispatcher_dyn,
        job_dispatcher,
        None,
        None,
        48_000, // (A1 r.md #8) test sample rate
    );
    (app, plugin_rx)
}

/// `(busy, failure)` だけの状態遷移 (進捗を伴わない報告) を組む helper。
fn status(busy: bool, failure: VocalSynthFailure) -> VocalSynthProgress {
    VocalSynthProgress {
        busy,
        failure,
        ..Default::default()
    }
}

fn synth_status(app: &AppData, device_id: u64, progress: VocalSynthProgress) -> AppEvent {
    AppEvent::Plugin(PluginEvent::VoicevoxSynthStatus {
        device: app.dev(device_id),
        progress,
    })
}

#[test]
fn synth_status_busy_then_failing_then_unreachable_threshold() {
    let (mut app, _rx) = build_app();
    // busy + Unreachable → entry が立ち failing_since 記録。
    app.handle_event(synth_status(&app, 1, status(true, VocalSynthFailure::Unreachable)));
    let st = app.cur.pvv.voicevox_synth_status.get(&1).cloned().expect("entry present");
    assert!(st.progress.busy);
    let since = st.failing_since.expect("failing_since set on first failing");

    // 直後 / 閾値未満は「合成中」(警告しない)、animating は true。
    assert!(!app.voicevox_engine_unreachable(since));
    assert!(!app.voicevox_engine_unreachable(since + VOICEVOX_ENGINE_WARNING - Duration::from_millis(1)));
    assert!(app.voicevox_animating(since + Duration::from_secs(1)));

    // 閾値超過で engine 未接続警告へ。警告確定後は animating=false (= static 表示)。
    let warned = since + VOICEVOX_ENGINE_WARNING + Duration::from_millis(1);
    assert!(app.voicevox_engine_unreachable(warned));
    assert!(!app.voicevox_animating(warned));
}

#[test]
fn synth_status_failing_then_success_clears_entry() {
    let (mut app, _rx) = build_app();
    app.handle_event(synth_status(&app, 9, status(true, VocalSynthFailure::Unreachable)));
    assert!(app.voicevox_any_generating());
    // 成功 (busy=false, None) で entry 掃除 → 生成中なし。
    app.handle_event(synth_status(&app, 9, status(false, VocalSynthFailure::None)));
    assert!(!app.cur.pvv.voicevox_synth_status.contains_key(&9));
    assert!(!app.voicevox_any_generating());
    // entry が無ければ未接続警告も出ない。
    assert!(!app.voicevox_engine_unreachable(Instant::now() + Duration::from_secs(100)));
}

#[test]
fn synth_status_busy_without_failing_is_generating_but_never_warns() {
    let (mut app, _rx) = build_app();
    app.handle_event(synth_status(&app, 2, status(true, VocalSynthFailure::None)));
    let st = app.cur.pvv.voicevox_synth_status.get(&2).cloned().expect("entry present");
    assert!(st.progress.busy);
    assert!(st.failing_since.is_none(), "failing なしでは failing_since を立てない");
    assert!(app.voicevox_any_generating());
    // failing_since が無いので、いくら時間が経っても未接続警告は出ない。
    assert!(!app.voicevox_engine_unreachable(Instant::now() + Duration::from_secs(3600)));
}

#[test]
fn synth_status_rejected_shows_content_error_not_engine_warning() {
    let (mut app, _rx) = build_app();
    // engine 到達済だが歌詞拒否 (400)。busy=false でも entry は残り、内容エラーを持つ。
    app.handle_event(synth_status(
        &app,
        3,
        status(
            false,
            VocalSynthFailure::Rejected { detail: "lyricが不正です: ー".into() },
        ),
    ));
    let st = app.cur.pvv.voicevox_synth_status.get(&3).cloned().expect("entry present");
    assert!(!st.progress.busy);
    // Rejected は failing_since を立てない → 「engine 未接続」警告は永遠に出ない。
    assert!(st.failing_since.is_none());
    assert!(!app.voicevox_engine_unreachable(Instant::now() + Duration::from_secs(3600)));
    // 代わりに内容エラーの理由を提示する。
    assert_eq!(app.voicevox_rejected_detail(), Some("lyricが不正です: ー"));
    // busy でないので「生成中」でもない (スピナーは回さない)。
    assert!(!app.voicevox_any_generating());

    // 歌詞を直して合成成功 (None) → entry 掃除、内容エラーも消える。
    app.handle_event(synth_status(&app, 3, status(false, VocalSynthFailure::None)));
    assert!(!app.cur.pvv.voicevox_synth_status.contains_key(&3));
    assert_eq!(app.voicevox_rejected_detail(), None);
}

#[test]
fn lipsync_generated_clears_inflight_even_when_the_engine_did_not_answer() {
    let (mut app, _rx) = build_app();
    // in-flight を直接立てる (= 発注した所)。
    let order = std::sync::Arc::new(9);
    let ticket = LipsyncTicket::of(&order);
    app.cur.pvv.lipsync_inflight.insert(42, order);
    assert!(app.voicevox_any_generating());

    app.handle_event(AppEvent::LipsyncGenerated {
        project: app.pk(),
        target_track_id: 42,
        order: ticket,
        clips: None,
        guessed: false,
    });
    assert!(!app.voicevox_any_generating());
}

/// 口 track 200 を声のトラックの出力先にし、直す前の声の口パクを待っている間に、編集が落ち着いた所まで進める (声は合成中)。
/// クリップが無いので、作り直してもエンジンには聞かない。
fn app_with_changed_lipsync() -> AppData {
    let (mut app, _rx) = app_with_vocal_track(&[]);
    app.edit_song(|song| {
        song.track_by_id_mut(100).expect("vocal").lipsync_target_track = Some(200);
        song.tracks.push(Track { id: 200, ..Track::default() });
    });
    app.cur.pvv.lipsync_inflight.insert(200, 9.into());
    app.handle_event(synth_status(&app, 5, status(true, VocalSynthFailure::None)));
    settle_lipsync(&mut app);
    app
}

/// 編集が落ち着いた所まで進める。
fn settle_lipsync(app: &mut AppData) {
    let (project, generation) = (app.pk(), app.cur.pvv.lipsync_gen);
    app.handle_event(AppEvent::LipsyncDebounceFired { project, generation });
}

/// 口パクを作り直したか。
fn lipsync_rebuilt(app: &AppData) -> bool {
    app.cur.pvv.lipsync_fingerprints.contains_key(&200)
}

/// 声を合成している間は口パクを作り直さず、済んだら作り直す (同じ query をエンジンに 2 回させない)。直す前の声の口パクは、
/// もう聞かない。
#[test]
fn 口パクは声の合成が済むのを待つ() {
    let mut app = app_with_changed_lipsync();
    assert!(!lipsync_rebuilt(&app), "合成中に作り直した");
    assert!(!app.lipsync_target_generating(200), "要らなくなった発注を待っている");
    app.handle_event(synth_status(&app, 5, status(false, VocalSynthFailure::None)));
    assert!(lipsync_rebuilt(&app), "合成が済んだのに作り直さない");
}

/// 書き出しの間は曲に書けないので作り直さず、書き出しが終わったら作り直す。
#[test]
fn 口パクは書き出しが済むのを待つ() {
    let mut app = app_with_changed_lipsync();
    app.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 0 });
    app.handle_event(synth_status(&app, 5, status(false, VocalSynthFailure::None)));
    assert!(!lipsync_rebuilt(&app), "書き出し中に作り直した");
    let project = app.pk();
    app.handle_event(AppEvent::Audio(AudioEvent::ExportWavComplete { project, error: None, cancelled: false }));
    assert!(lipsync_rebuilt(&app), "書き出しが済んだのに作り直さない");
}

/// 動画は、口パクがそろってから書き出す (書き出しの間は曲に書けないので、先に始めると直す前の口が焼かれる)。
#[test]
fn 動画の書き出しは口パクがそろうのを待つ() {
    let mut app = app_with_changed_lipsync();
    let opts = VideoExportOpts { resolution: (64, 64), framerate: 30.0, screen: false };
    let request = app.ui_ephemeral.export_dialog.press((), &mut app.ui_ephemeral.status_message).unwrap();
    app.handle_event(AppEvent::FileDialogResult {
        owner: app.dialog_owner(),
        kind: FileDialogKind::ExportMp4 { request, range_beats: Some((0.0, 1.0)), opts },
        paths: vec!["/nonexistent/out.mp4".into()],
    });
    // 書き出しは、始める前に直前の編集を流す。
    settle_lipsync(&mut app);
    assert!(app.cur.transport.export_stage.is_none(), "古い口のまま書き出しを始めた");
    app.handle_event(synth_status(&app, 5, status(false, VocalSynthFailure::None)));
    assert!(lipsync_rebuilt(&app));
    assert!(app.cur.transport.export_stage.is_some(), "口パクがそろったのに始めない");
}

/// builtin VOICEVOX device を 1 つ持つ vocal track を組む (track_id=100, device_id=5)。
/// `clip_ids` の clip を持たせる。
// Track / Clip はモジュール外からリテラル構築不可 (private legacy field) なので
// `default()` + フィールド代入で組む (= field_reassign_with_default は意図的)。
#[allow(clippy::field_reassign_with_default)]
fn app_with_vocal_track(clip_ids: &[u32]) -> (AppData, UnboundedReceiver<PluginCommand>) {
    let (mut app, rx) = build_app();
    let mut track = Track::default();
    track.id = 100;
    track.name = "Vocal".into();
    // v29: device には安定 id を持たせる (host addressing = この id)。
    track.devices.push(Device::Plugin(PluginInstance {
        id: 5,
        ..PluginInstance::with_ports(
            common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
            PluginFormat::Builtin,
            PortConfig { has_note_input: true, has_audio_output: true, ..Default::default() },
        )
    }));
    for &cid in clip_ids {
        let mut clip = Clip::default();
        clip.id = cid;
        clip.start_beat = f64::from(cid) * 8.0;
        clip.length_beats = 4.0;
        track.clips.push(clip);
    }
    app.edit_song(|song| song.tracks.push(track));
    // device が host に載っている印 (= SlotPluginLoaded 相当)。
    app.cur.pipc.loaded_devices.insert(
        5,
        LoadedDeviceInfo {
            plugin_id_str: common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
            token: common::protocol::InstanceToken(1),
        },
    );
    (app, rx)
}

#[test]
fn track_wav_synthesizing_resolves_plugin_id_and_counts_pending_phrases() {
    let (mut app, _rx) = app_with_vocal_track(&[1]);

    // status 未受信ならどちらも非生成。
    assert!(!app.track_wav_synthesizing(100));
    assert_eq!(app.voicevox_pending_phrase_count(), 0);

    // device_id=5 が busy → そのトラックが合成中。残件はフレーズ数で数える
    // (r.md #75: 旧「busy な track 数」ではない)。
    app.handle_event(synth_status(
        &app,
        5,
        VocalSynthProgress {
            busy: true,
            failure: VocalSynthFailure::None,
            pending: 7,
            total: 11,
            pending_clips: vec![1],
        },
    ));
    assert!(app.track_wav_synthesizing(100));
    assert_eq!(app.voicevox_pending_phrase_count(), 7);

    // idle に戻ると 0 件 (entry も掃除される)。
    app.handle_event(synth_status(&app, 5, status(false, VocalSynthFailure::None)));
    assert!(!app.track_wav_synthesizing(100));
    assert_eq!(app.voicevox_pending_phrase_count(), 0);
}

/// r.md #75: クリップ上スピナーは **そのクリップに未完了フレーズがあるときだけ**点く。
/// 1 ノート直しただけで同トラックの全クリップが回らないことの回帰。
#[test]
fn clip_spinner_follows_pending_clips_not_track_busy() {
    let (mut app, _rx) = app_with_vocal_track(&[1, 2, 3]);

    // clip 2 だけに未完了フレーズが掛かっている。
    app.handle_event(synth_status(
        &app,
        5,
        VocalSynthProgress {
            busy: true,
            failure: VocalSynthFailure::None,
            pending: 1,
            total: 40,
            pending_clips: vec![2],
        },
    ));
    // トラックとしては busy だが、
    assert!(app.track_wav_synthesizing(100));
    // スピナーは clip 2 にだけ点く。
    assert!(!app.clip_wav_synthesizing(100, 1));
    assert!(app.clip_wav_synthesizing(100, 2));
    assert!(!app.clip_wav_synthesizing(100, 3));
    // 存在しない track / clip では false (探索が失敗しても panic しない)。
    assert!(!app.clip_wav_synthesizing(999, 2));
}

/// r.md #75: 読み上げ (Text) クリップにもスピナーが点く。builtin は talk 発話も
/// `TalkMetadata::clip_id` から `pending_clips` に入れるので、歌唱と同じ経路で届く。
#[test]
fn talk_clip_spinner_lights_via_pending_clips() {
    let (mut app, _rx) = app_with_vocal_track(&[1, 9]);

    // clip 9 = Text クリップ相当 (talk 発話が未完了)。
    app.handle_event(synth_status(
        &app,
        5,
        VocalSynthProgress {
            busy: true,
            failure: VocalSynthFailure::None,
            pending: 1,
            total: 1,
            pending_clips: vec![9],
        },
    ));
    assert!(app.clip_wav_synthesizing(100, 9), "Text クリップにもスピナーが点く");
    assert!(!app.clip_wav_synthesizing(100, 1));
    assert_eq!(app.voicevox_pending_phrase_count(), 1);

    // 完了で消える (idle 報告で entry ごと掃除)。
    app.handle_event(synth_status(&app, 5, status(false, VocalSynthFailure::None)));
    assert!(!app.clip_wav_synthesizing(100, 9));
}

/// 複数 device の残件は合算される (= 全体オーバーレイの「残り N フレーズ」)。
#[test]
fn pending_phrase_count_sums_across_devices() {
    let (mut app, _rx) = build_app();
    app.handle_event(synth_status(
        &app,
        1,
        VocalSynthProgress { busy: true, pending: 3, total: 10, ..Default::default() },
    ));
    app.handle_event(synth_status(
        &app,
        2,
        VocalSynthProgress { busy: true, pending: 4, total: 20, ..Default::default() },
    ));
    assert_eq!(app.voicevox_pending_phrase_count(), 7);
}

/// 口パク生成中判定 (= 出力先 口 track が `lipsync_inflight` に居る)。per-clip の
/// `auto_lipsync` gate は view 側 (`draw_clip_synth_spinner`) なのでここでは集合のみ検証。
#[test]
fn lipsync_target_generating_tracks_inflight_set() {
    let (mut app, _rx) = build_app();
    assert!(!app.lipsync_target_generating(200));
    app.cur.pvv.lipsync_inflight.insert(200, 9.into());
    assert!(app.lipsync_target_generating(200));
    assert!(app.voicevox_any_generating());
    // 別 target は無関係。
    assert!(!app.lipsync_target_generating(201));
}

/// 書き出しと解析は、歌を描き終えるのを待つ。host が待つのをやめたのにまだ描けていなければ、途中までの歌を焼かずに、
/// 理由を出して畳む。歌えなかった所があるだけなら続け、完了の文言で知らせる。
#[test]
fn 歌がそろわなければ書き出しも解析も始めない() {
    let ready = |app: &AppData, finished: bool| {
        let request = app.cur.pipc.vocal_synth_request;
        AppEvent::Plugin(PluginEvent::VocalSynthReady { device: app.dev(5), request, finished })
    };
    let started = |rx: &mut UnboundedReceiver<PluginCommand>| {
        std::iter::from_fn(|| rx.try_recv().ok()).any(|c| matches!(c, PluginCommand::ReinitAllPlugins { .. }))
    };
    let export = |app: &mut AppData| {
        let kind = FileDialogKind::ExportWav { range: Some((0.0, 1.0)) };
        app.handle_event(AppEvent::FileDialogResult { owner: app.dialog_owner(), kind, paths: vec!["/nonexistent/out.wav".into()] });
    };
    let rejected = VocalSynthFailure::Rejected { detail: "lyricが不正です: ー".into() };

    let (mut app, mut rx) = app_with_vocal_track(&[]);
    export(&mut app);
    assert!(!started(&mut rx), "歌を待たずに始めた");
    // パニックの起こし直しの返事では始めない。
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginsReinitDone { project: None, request: 0 }));
    assert!(app.cur.transport.pending_export.is_some(), "歌を待たずに始めた");
    app.handle_event(synth_status(&app, 5, status(true, VocalSynthFailure::Unreachable)));
    let gave_up = ready(&app, false);
    app.handle_event(gave_up.clone());
    assert!(!started(&mut rx) && app.cur.transport.export_stage.is_none());
    assert!(app.ui_ephemeral.status_message.contains("VOICEVOX エンジンにつながらず"), "{}", app.ui_ephemeral.status_message);

    export(&mut app);
    app.handle_event(gave_up);
    assert!(app.cur.transport.export_stage.is_some(), "前の待ちの返事で中止した");
    app.handle_event(synth_status(&app, 5, status(false, rejected)));
    app.handle_event(ready(&app, true));
    assert!(started(&mut rx), "歌えない所があるだけなら続ける");
    let project = app.pk();
    app.handle_event(AppEvent::Audio(AudioEvent::ExportWavComplete { project, error: None, cancelled: false }));
    assert!(app.ui_ephemeral.status_message.contains("lyricが不正です"), "{}", app.ui_ephemeral.status_message);

    app.handle_event(AppEvent::SetLoopRange { start: 0.0, end: 1.0 });
    app.handle_event(AppEvent::AnalyzeLoudness);
    app.handle_event(AppEvent::ConfirmExportRange);
    assert!(app.loudness_in_progress() && !started(&mut rx), "歌を待たずに測り始めた");
    app.handle_event(synth_status(&app, 5, status(true, VocalSynthFailure::None)));
    app.handle_event(ready(&app, false));
    assert!(!app.loudness_in_progress() && !started(&mut rx), "途中までの歌を測った");
}
