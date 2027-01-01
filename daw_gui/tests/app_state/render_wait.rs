//! plugin の読み込み中に押したオフライン描画 (書き出し / 解析 / Bounce) は、断らずに読み込みの確定 (成功 / 失敗) を
//! 待ってから始まる (再生の A7 と同じ規則、`handler/render_wait.rs`)。
//!
//! 読み込み中の plugin を鳴らすトラックは engine のグラフに入らない (r.md #131) ので、待たずに焼くとそのトラックは
//! 無音で焼かれる。待っている間に何を止め何を通すか (再生 / ほかの描画 / キャンセル) と、読み込みが「応答以外」
//! (読み込み中の plugin を消す undo) で空になっても始まることをここで留める。

use common::model::{Clip, ClipContent, ClipKey, LaneRef, MidiContent, Note};
use common::protocol::{AudioCommand, PluginCommand, PluginEvent};
use tokio::sync::mpsc::UnboundedReceiver;

use daw_gui::app::{AppData, AppEvent, ExportStage, FileDialogKind};
use daw_gui::event_device::DeviceEvent;
use daw_gui::event_tabs::TabEvent;
use daw_gui::event_split::{SplitJoinEvent, SplitSurface};
use daw_gui::state::file_dialog::STILL_OPEN;
use daw_gui::state::transport::VideoExportOpts;
use daw_gui::state::{LoudnessPhase, PendingRender};

use super::support::{build_app, drain, fake_plugin_load_failed, fake_plugin_loaded, select_track_single};

/// track 0 に picker で `plugin_id` を足す (応答はまだ返さない = 読み込み中)。`(track_id, device_id)`。
fn loading_plugin(app: &mut AppData, plugin_id: &str) -> (u32, u64) {
    let track_id = app.cur.song_doc.song().tracks[0].id;
    select_track_single(app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb { id: plugin_id.into(), keep_open: false, open_gui: false });
    let device_id = app.cur.song_doc.song().tracks[0].plugins().last().expect("足した plugin").id;
    assert!(app.cur.pipc.pending_plugin_loads.contains_key(&device_id), "前提: 読み込み中");
    (track_id, device_id)
}

fn export_wav(app: &mut AppData) {
    app.handle_event(AppEvent::FileDialogResult {
        owner: app.dialog_owner(),
        kind: FileDialogKind::ExportWav { range: None },
        paths: vec![std::path::PathBuf::from("C:/out.wav")],
    });
}

fn reload(app: &mut AppData, device_id: u64) {
    app.handle_event(AppEvent::Device(DeviceEvent::ReloadDevice { device_id }));
}

fn reinits(rx: &mut UnboundedReceiver<PluginCommand>) -> usize {
    drain(rx).iter().filter(|m| matches!(m, PluginCommand::ReinitAllPlugins { .. })).count()
}

fn position(msgs: &[AudioCommand], pred: impl Fn(&AudioCommand) -> bool) -> Option<usize> {
    msgs.iter().position(pred)
}

/// 書き出しは読み込み中に押しても断らず、確定を待ってから始まる — 失敗で確定しても始まる (失敗した device は素通しで
/// 鳴るのが規則なので、待つ理由が無くなる)。待っている間は書き出しが始まっている扱い: 再生を止め、再生もほかの描画も
/// 始めない。
#[test]
fn 読み込み中の書き出しは確定を待って始まり_待つ間は再生もほかの描画も始めない() {
    let (mut app, mut audio_rx, mut plugin_rx, _d) = build_app();
    let (_track, device_id) = loading_plugin(&mut app, "test.synth");
    app.cur.transport.is_playing = true;
    drain(&mut audio_rx);
    drain(&mut plugin_rx);

    export_wav(&mut app);
    assert!(matches!(app.cur.transport.pending_render, Some(PendingRender::Wav { .. })), "書き出しを預かる");
    assert!(app.cur.transport.export_stage.is_none(), "読み込み中に書き出しを始めた");
    assert_eq!(reinits(&mut plugin_rx), 0, "読み込み中に plugin の再初期化を始めた");
    assert!(drain(&mut audio_rx).iter().any(|m| matches!(m, AudioCommand::Stop { .. })), "押した時点で再生を止める");
    app.cur.transport.is_playing = false;

    app.handle_event(AppEvent::Play);
    assert!(!drain(&mut audio_rx).iter().any(|m| matches!(m, AudioCommand::Play { .. })), "待っている間に再生した");
    assert_eq!(app.cur.transport.pending_play, None, "読み込み後に再生を予約した");
    app.handle_event(AppEvent::AnalyzeLoudness);
    assert!(app.ui_ephemeral.export_range_picker.is_none(), "待っている間にほかの描画を始めた");
    assert!(app.ui_ephemeral.status_message.contains("WAV 書き出しの開始待ち"), "{}", app.ui_ephemeral.status_message);

    fake_plugin_load_failed(&mut app, device_id, "test.synth", "boom");
    assert!(app.cur.transport.pending_render.is_none());
    assert!(matches!(app.cur.transport.export_stage, Some(ExportStage::AudioRender { .. })), "確定したら書き出しを始める");
    assert_eq!(reinits(&mut plugin_rx), 1, "書き出しのクリーンスタート (再初期化) から始まる");
}

/// 待っている書き出し / 解析は取り消せる。取り消した後に読み込みが確定しても始まらない。取り消さなければ確定で始まる。
#[test]
fn 読み込み待ちの書き出しと解析は取り消すと始まらず_取り消さなければ確定で始まる() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let (track_id, _device_id) = loading_plugin(&mut app, "test.synth");

    export_wav(&mut app);
    app.handle_event(AppEvent::CancelExport);
    assert!(app.cur.transport.pending_render.is_none());
    assert_eq!(app.ui_ephemeral.status_message, "WAV 書き出しをキャンセルしました");

    app.handle_event(AppEvent::AnalyzeLoudness);
    app.handle_event(AppEvent::ConfirmExportRange);
    assert!(app.loudness_in_progress(), "解析を預かっている間はレポート窓が解析中として塞ぐ");
    assert!(app.ui_prefs.loudness_report_open, "待っている間の表示はレポート窓");
    assert_eq!(app.cur.loudness.phase, LoudnessPhase::Idle, "読み込み中に解析を始めた");
    app.handle_event(AppEvent::CancelLoudnessAnalysis);
    assert!(!app.loudness_in_progress());
    drain(&mut plugin_rx);

    // もう一度頼んでから確定させる。取り消した書き出しは始まらず、頼み直した解析だけが始まる。
    app.handle_event(AppEvent::AnalyzeLoudness);
    app.handle_event(AppEvent::ConfirmExportRange);
    fake_plugin_loaded(&mut app, track_id, 0, "test.synth");
    assert!(app.cur.transport.export_stage.is_none(), "取り消した書き出しが始まった");
    assert!(matches!(app.cur.loudness.phase, LoudnessPhase::AwaitingReinit { .. }), "確定したら解析を始める");
    assert_eq!(reinits(&mut plugin_rx), 1);
}

/// Bounce は走っている間も画面を塞がないので、待っている間も再生を頼める (A7 と同じく読み込み後に走り出す)。
/// 読み込みが **応答以外** で空になっても始まる: 読み込み中の plugin を足した操作を undo すると、その event の終わりに
/// 預かった再生 → Bounce の順に出る。Bounce の完了は押した操作の名前で積む (出した event の名前ではない)。
#[test]
fn 読み込み待ちの_bounce_は再生を妨げず_読み込み中の_plugin_を消す_undo_でも始まる() {
    let (mut app, mut audio_rx, _plugin_rx, _d) = build_app();
    let dir = tempfile::tempdir().expect("tempdir");
    app.cur.song_doc.file_path = Some(dir.path().join("proj.daw"));
    let track_id = app.cur.song_doc.song().tracks[0].id;
    let clip_id = midi_clip(&mut app, track_id, 0.0);
    loading_plugin(&mut app, "test.fx");
    drain(&mut audio_rx);

    app.handle_event(AppEvent::BounceClipInPlace(ClipKey { track_id, clip_id }));
    assert!(matches!(app.cur.transport.pending_render, Some(PendingRender::Bounce { .. })), "Bounce を預かる");
    assert!(app.cur.pipc.pending_clip_fx_bounce.is_none(), "読み込み中に焼き始めた");
    app.handle_event(AppEvent::Play);
    assert!(app.cur.transport.pending_play.is_some(), "Bounce を待っている間も再生は頼める (読み込み後に走る)");
    assert!(!drain(&mut audio_rx).iter().any(|m| matches!(m, AudioCommand::BounceClipFxOnline { .. })));

    app.handle_event(AppEvent::Undo);
    assert!(app.cur.pipc.pending_plugin_loads.is_empty(), "前提: undo で読み込み中の plugin が消えた");
    let msgs = drain(&mut audio_rx);
    let play = position(&msgs, |m| matches!(m, AudioCommand::Play { .. })).expect("預かった再生が出る");
    let bounce = position(&msgs, |m| matches!(m, AudioCommand::BounceClipFxOnline { .. })).expect("Bounce が始まる");
    assert!(play < bounce, "預かった順に出す: {msgs:?}");
    assert!(app.cur.transport.pending_render.is_none());
    assert!(app.cur.pipc.pending_clip_fx_bounce.is_some(), "焼いている");
    assert_eq!(app.cur.pipc.bounce_batch.as_ref().expect("Bounce の途中").label, "バウンス", "完了は Bounce を押した操作の名前で積む");
}

/// 読み込み待ちで預かった再生は、停止を押したら取り消す — 読み込みが後から確定しても (ここでは読み込み中の plugin を
/// 消す undo) 勝手に走り出さない。
#[test]
fn 読み込み待ちの再生は停止で取り消され_読み込みが確定しても走らない() {
    let (mut app, mut audio_rx, _plugin_rx, _d) = build_app();
    loading_plugin(&mut app, "test.fx");
    app.handle_event(AppEvent::Play);
    assert!(app.cur.transport.pending_play.is_some(), "前提: 読み込み待ちで再生を予約");
    app.handle_event(AppEvent::Stop);
    assert_eq!(app.cur.transport.pending_play, None, "停止しても再生の予約が残った");
    drain(&mut audio_rx);

    app.handle_event(AppEvent::Undo);
    assert!(app.cur.pipc.pending_plugin_loads.is_empty(), "前提: undo で読み込み中の plugin が消えた");
    assert!(!drain(&mut audio_rx).iter().any(|m| matches!(m, AudioCommand::Play { .. })), "停止した再生が走った");
}

/// Bounce / Glue が読み込み待ちで開始を待っている間も編集は続けられる。audio の無い `J` は engine を使わない編集
/// なので、待っている描画があっても断らずに結合する。
#[test]
fn bounce_の開始待ちでも_audio_の無い結合は断らない() {
    let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
    let track_id = app.cur.song_doc.song().tracks[0].id;
    midi_clip(&mut app, track_id, 0.0);
    midi_clip(&mut app, track_id, 4.0);
    let bounced = midi_clip(&mut app, track_id, 12.0);
    loading_plugin(&mut app, "test.fx");
    app.handle_event(AppEvent::BounceClipInPlace(ClipKey { track_id, clip_id: bounced }));
    assert!(matches!(app.cur.transport.pending_render, Some(PendingRender::Bounce { .. })), "前提: Bounce を預かる");

    app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 8.0, lanes: vec![LaneRef::Track(track_id)] });
    app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips }));
    let clips = app.cur.song_doc.song().track_by_id(track_id).expect("track").clips.len();
    assert_eq!(clips, 2, "Bounce の開始待ちで MIDI の結合を断った: {}", app.ui_ephemeral.status_message);
    assert!(matches!(app.cur.transport.pending_render, Some(PendingRender::Bounce { .. })), "Bounce の開始待ちは残る");
}

/// plugin state の取り寄せ (Save など) が応答待ちの間に押した解析は、取り寄せが済むまで始めない。解析の間は state の
/// 応答を捨てるので、先に始めると保存が終われず、watchdog に「プラグインが応答しない」として中止される
/// (Save の直後に解析を始めると起きていた)。済んだら保存も解析も行われる。
#[test]
fn 保存の取り寄せ中に押した解析は取り寄せが済んでから始まり_保存も済む() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("proj.daw");
    let track_id = app.cur.song_doc.song().tracks[0].id;
    loading_plugin(&mut app, "test.synth");
    fake_plugin_loaded(&mut app, track_id, 0, "test.synth");
    // 読み込み後の基準の取り寄せなど、先に走っている往復を済ませておく。
    while !app.cur.pipc.pending_state_queue.is_empty() {
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates {
            project: app.pk(),
            request: app.awaited_state_request(),
            entries: Vec::new(),
        }));
    }
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Save);
    assert!(!app.cur.pipc.pending_state_queue.is_empty(), "前提: 保存が plugin state を取り寄せている");
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::AnalyzeLoudness);
    app.handle_event(AppEvent::ConfirmExportRange);
    assert!(matches!(app.cur.transport.pending_render, Some(PendingRender::Loudness { .. })), "解析を預かる");
    assert_eq!(app.cur.loudness.phase, LoudnessPhase::Idle, "取り寄せ中に解析を始めた");
    assert_eq!(reinits(&mut plugin_rx), 0, "取り寄せ中に plugin の再初期化を始めた");
    assert_eq!(app.render_wait_label(), "プラグインの状態の取得を待っています...");

    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates {
        project: app.pk(),
        request: app.awaited_state_request(),
        entries: Vec::new(),
    }));
    assert!(path.exists(), "応答で保存が済む");
    assert!(app.cur.transport.pending_render.is_none());
    assert!(matches!(app.cur.loudness.phase, LoudnessPhase::AwaitingReinit { .. }), "取り寄せが済んだら解析を始める");
    assert_eq!(reinits(&mut plugin_rx), 1);
}

/// Bounce (画面を塞がない) の間に押した device の削除は、往復が戻っても実行しない — 削除は host から plugin を
/// 降ろしてから Song を編集するので、Song が凍っている間に走ると host だけ降りて Song は拒否され、食い違う
/// (焼いている途中の plugin も抜かれる)。
#[test]
fn bounce_中に押した_device_の削除は_host_にも_song_にも効かない() {
    let (mut app, _audio_rx, mut plugin_rx, _d) = build_app();
    let dir = tempfile::tempdir().expect("tempdir");
    app.cur.song_doc.file_path = Some(dir.path().join("proj.daw"));
    let track_id = app.cur.song_doc.song().tracks[0].id;
    let clip_id = midi_clip(&mut app, track_id, 0.0);
    let (_, device_id) = loading_plugin(&mut app, "test.fx");
    fake_plugin_loaded(&mut app, track_id, 0, "test.fx");
    while !app.cur.pipc.pending_state_queue.is_empty() {
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates {
            project: app.pk(),
            request: app.awaited_state_request(),
            entries: Vec::new(),
        }));
    }
    app.handle_event(AppEvent::BounceClipInPlace(ClipKey { track_id, clip_id }));
    assert!(app.cur.pipc.pending_clip_fx_bounce.is_some(), "前提: 焼いている");
    drain(&mut plugin_rx);

    app.handle_event(AppEvent::Device(daw_gui::event_device::DeviceEvent::RemoveDevices { device_ids: vec![device_id] }));
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates {
        project: app.pk(),
        request: app.awaited_state_request(),
        entries: Vec::new(),
    }));
    assert!(app.cur.song_doc.song().plugin_by_id(device_id).is_some(), "Song は凍っているので消えない");
    assert!(
        !drain(&mut plugin_rx).iter().any(|m| matches!(m, PluginCommand::RemoveSlotPlugin { .. })),
        "host からも降ろさない (Song と食い違う)"
    );
    assert_eq!(app.ui_ephemeral.status_message, "書き出し中は編集できません");
}

/// engine の描画も host の読み込みも全タブで 1 本なので、別のタブの読み込みが残っていれば Bounce はそれも待ち、
/// 走っている間は別のタブの描画を断る (断った側が、走っている焼き込みを `CancelExport` で止めない)。
#[test]
fn bounce_は別のタブの読み込みも待ち_走っている間は別のタブの描画を断る() {
    let (mut app, mut audio_rx, _plugin_rx, _d) = build_app();
    let dir = tempfile::tempdir().expect("tempdir");
    app.cur.song_doc.file_path = Some(dir.path().join("proj.daw"));
    let track_id = app.cur.song_doc.song().tracks[0].id;
    let clip_id = midi_clip(&mut app, track_id, 0.0);
    let a = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let b = app.pk();
    let (_, device_id) = loading_plugin(&mut app, "test.synth");
    app.handle_event(AppEvent::Tab(TabEvent::Switch(a)));

    app.handle_event(AppEvent::BounceClipInPlace(ClipKey { track_id, clip_id }));
    assert!(app.cur.transport.pending_render.is_some(), "別のタブの読み込みを待つ");
    assert!(app.cur.pipc.pending_clip_fx_bounce.is_none());

    app.handle_event(AppEvent::Tab(TabEvent::Switch(b)));
    fake_plugin_load_failed(&mut app, device_id, "test.synth", "boom");
    assert_eq!(app.pk(), b, "見ているタブは変わらない");
    let bakes = |msgs: &[AudioCommand]| position(msgs, |m| matches!(m, AudioCommand::BounceClipFxOnline { .. })).is_some();
    assert!(bakes(&drain(&mut audio_rx)), "読み込みが済んだら、裏のタブの Bounce が始まる");

    let track_id = app.cur.song_doc.song().tracks[0].id;
    let clip_id = midi_clip(&mut app, track_id, 0.0);
    app.handle_event(AppEvent::BounceClipInPlace(ClipKey { track_id, clip_id }));
    assert!(app.ui_ephemeral.status_message.contains("別のタブ"), "{}", app.ui_ephemeral.status_message);
    let msgs = drain(&mut audio_rx);
    assert!(!bakes(&msgs) && !msgs.iter().any(|m| matches!(m, AudioCommand::CancelExport)), "{msgs:?}");
}

/// `track_id` の `start` 拍に 4 拍の MIDI クリップ (音 1 つ) を置く。clip id を返す。
fn midi_clip(app: &mut AppData, track_id: u32, start: f64) -> u32 {
    app.edit_song(|song| {
        let note = Note { id: 1, start_beat: 0.0, duration_beats: 1.0, pitch: 60, velocity: 100, muted: false, probability: 100, feel: Default::default() };
        let content_id =
            song.alloc_content(ClipContent::Midi(MidiContent { notes: vec![note], next_note_id: 2, ..Default::default() }), "phrase".into());
        song.place_clip(track_id, Clip { start_beat: start, length_beats: 4.0, content_id, ..Clip::default() })
    })
    .flatten()
    .expect("track")
}

/// 動画の保存先の選択が開いたままでも、知らせた次は範囲の選択からやり直せる。前の画面の答えでは書き出さない。
#[test]
fn 動画の保存先の選択が開いたままでも押し直せて_前の答えでは書き出さない() {
    let (mut app, _audio_rx, _plugin_rx, _proxy) = build_app();
    let press = |app: &mut AppData| app.ui_ephemeral.export_dialog.press((), &mut app.ui_ephemeral.status_message);
    let first = press(&mut app).unwrap();

    app.handle_event(AppEvent::OpenExportMp4Dialog);
    assert_eq!(app.ui_ephemeral.status_message, STILL_OPEN);
    assert!(app.ui_ephemeral.export_range_picker.is_none());
    app.handle_event(AppEvent::OpenExportMp4Dialog);
    let picker = app.ui_ephemeral.export_range_picker.take().expect("もう一度押すと範囲の選択が開く");

    let second = press(&mut app).expect("書き出すを押すと開き直せる");
    let opts = VideoExportOpts { resolution: picker.resolution, framerate: picker.framerate, screen: picker.screen };
    app.handle_event(AppEvent::FileDialogResult {
        owner: app.dialog_owner(),
        kind: FileDialogKind::ExportMp4 { request: first, range_beats: None, opts },
        paths: vec!["/nonexistent/old.mp4".into()],
    });
    assert!(app.ui_ephemeral.status_message.contains("書き出していません"));
    assert!(app.cur.transport.export_stage.is_none() && app.cur.transport.pending_render.is_none());
    assert_eq!(app.ui_ephemeral.export_dialog.answer(second), Some(()), "新しい方はまだ待っている");
}

/// 動画の形 (fps と解像度) と、選んだ保存先のフォルダは、次の書き出しと次の起動へ持ち越す。フォルダは種類ごと。
#[test]
fn 前の書き出しの設定と保存先を覚えている() {
    let (mut app, _audio_rx, _plugin_rx, _proxy) = build_app();
    let dir = tempfile::tempdir().unwrap();
    let dirs = common::app_dirs::AppDirs::under(dir.path());
    app.ui_prefs.app_dirs = Some(dirs.clone());
    app.handle_event(AppEvent::OpenExportMp4Dialog);
    let picker = app.ui_ephemeral.export_range_picker.expect("範囲の選択");
    assert_eq!((picker.resolution, picker.framerate), ((1920, 1080), 30.0), "はじめは曲の値");
    app.handle_event(AppEvent::SetExportFramerate(60.0));
    app.handle_event(AppEvent::SetExportResolution(1080, 1920));
    // 保存先の選択が開いている印を立てておく (検査で OS の窓を開かない)。
    let request = app.ui_ephemeral.export_dialog.press((), &mut app.ui_ephemeral.status_message).unwrap();
    app.handle_event(AppEvent::ConfirmExportRange);

    let opts = VideoExportOpts { resolution: (1080, 1920), framerate: 60.0, screen: true };
    for (kind, path) in [
        (FileDialogKind::ExportMp4 { request, range_beats: None, opts }, "/videos/a.mp4"),
        (FileDialogKind::ExportMidi, "/nonexistent/midi/a.mid"),
    ] {
        app.handle_event(AppEvent::FileDialogResult { owner: app.dialog_owner(), kind, paths: vec![path.into()] });
    }
    let saved = daw_gui::app_config::load(dirs.app_config()).export;
    assert_eq!(saved, app.ui_prefs.export);
    assert_eq!(saved.video_dir.as_deref(), Some(std::path::Path::new("/videos")));
    assert_eq!(saved.midi_dir.as_deref(), Some(std::path::Path::new("/nonexistent/midi")));
    assert_eq!(saved.wav_dir, None);

    let (mut next, _audio_rx, _plugin_rx, _proxy) = build_app();
    next.ui_prefs.export = saved;
    next.handle_event(AppEvent::OpenExportMp4Dialog);
    let picker = next.ui_ephemeral.export_range_picker.expect("範囲の選択");
    assert_eq!((picker.resolution, picker.framerate), ((1080, 1920), 60.0));
}

/// plugin が 1 つでも初期化し直せずに外れたら、その音が抜けた書き出し・解析を作らない。外れた plugin はインスペクタに
/// 理由を出し、同じ plugin の載せ直しを頼めば消える。plugin host ごと落ちたときも、描いている途中の書き出しを止める。
#[test]
fn plugin_が外れたら書き出しも解析も止め_理由を出す() {
    let (mut app, mut audio_rx, mut plugin_rx, _d) = build_app();
    let (track, device_id) = loading_plugin(&mut app, "test.synth");
    fake_plugin_loaded(&mut app, track, 0, "test.synth");
    let lost = |app: &mut AppData| {
        let device = app.dev(device_id);
        app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLost { device, reason: "activate failed".into() }));
    };
    let reinit_done = |app: &mut AppData| {
        app.handle_event(AppEvent::Plugin(PluginEvent::PluginsReinitDone { project: Some(app.pk()), request: app.cur.pipc.reinit_request }));
    };
    let started = |m: &AudioCommand| matches!(m, AudioCommand::ExportWav { .. } | AudioCommand::AnalyzeLoudness { .. });

    export_wav(&mut app);
    drain(&mut audio_rx);
    lost(&mut app);
    reinit_done(&mut app);
    assert!(app.cur.transport.export_stage.is_none(), "画面のロックを解く");
    assert_eq!(position(&drain(&mut audio_rx), started), None, "描き始めない");
    assert!(app.ui_ephemeral.status_message.contains("中止しました"), "{}", app.ui_ephemeral.status_message);
    assert!(app.cur.pipc.failed_plugin_loads.contains_key(&device_id), "インスペクタに出す");
    reload(&mut app, device_id);
    assert!(!app.cur.pipc.failed_plugin_loads.contains_key(&device_id));
    fake_plugin_loaded(&mut app, track, 0, "test.synth");

    app.handle_event(AppEvent::AnalyzeLoudness);
    app.handle_event(AppEvent::ConfirmExportRange);
    let stale = app.cur.pipc.reinit_request;
    lost(&mut app);
    lost(&mut app);
    assert!(app.ui_ephemeral.status_message.contains("中止しました"), "続けて外れても残す: {}", app.ui_ephemeral.status_message);
    reinit_done(&mut app);
    assert_eq!(app.cur.loudness.phase, LoudnessPhase::Idle);
    assert!(app.cur.loudness.error.is_some(), "窓に理由を出す");
    assert_eq!(position(&drain(&mut audio_rx), started), None, "描き始めない");

    reload(&mut app, device_id);
    fake_plugin_loaded(&mut app, track, 0, "test.synth");
    export_wav(&mut app);
    app.handle_event(AppEvent::Plugin(PluginEvent::PluginsReinitDone { project: Some(app.pk()), request: stale }));
    assert_eq!(position(&drain(&mut audio_rx), started), None, "やめた解析への返事では始めない");
    // 返事は書き出し中 (export_stage あり) に届く。編集を止める gate がこれも捨てると、書き出しが永遠に始まらない。
    reinit_done(&mut app);
    let sent = drain(&mut audio_rx);
    assert!(position(&sent, |m| matches!(m, AudioCommand::ExportWav { .. })).is_some(), "書き出しが始まる: {sent:?}");
    assert!(app.cur.transport.pending_export.is_none(), "控えていた書き出しは使い終わる");
    let device = app.dev(device_id);
    app.handle_event(AppEvent::Audio(common::protocol::AudioEvent::PluginUnresponsive { device, token: common::protocol::InstanceToken(device_id) }));
    assert!(app.cur.transport.export_stage.is_none(), "応答しなくなった");

    reload(&mut app, device_id);
    fake_plugin_loaded(&mut app, track, 0, "test.synth");
    export_wav(&mut app);
    reinit_done(&mut app);
    drain(&mut audio_rx);
    app.handle_event(AppEvent::Plugin(PluginEvent::ChildDisconnected));
    assert!(app.cur.transport.export_stage.is_none(), "host が落ちた");
    assert!(position(&drain(&mut audio_rx), |m| matches!(m, AudioCommand::CancelExport)).is_some());
    drain(&mut plugin_rx);
}

/// 音が出なくなった plugin が残っている間は、書き出し・解析・Bounce を始めずに名前と戻し方を出す (もう一度押すと、その音が
/// 抜けたものが出来上がる)。再読込の返事を待ち、失敗したら断ったまま、戻ったら始まる。オフにしてある plugin では断らない。
#[test]
fn 外れた_plugin_が残る間は描画を断り_再読込で戻れば始まる() {
    for unresponsive in [false, true] {
        let (mut app, _audio_rx, _plugin_rx, _d) = build_app();
        let (track, device_id) = loading_plugin(&mut app, "test.synth");
        fake_plugin_loaded(&mut app, track, 0, "test.synth");
        let device = app.dev(device_id);
        app.handle_event(if unresponsive {
            AppEvent::Audio(common::protocol::AudioEvent::PluginUnresponsive { device, token: common::protocol::InstanceToken(device_id) })
        } else {
            AppEvent::Plugin(PluginEvent::SlotPluginLost { device, reason: "activate failed".into() })
        });
        let clip_id = midi_clip(&mut app, track, 0.0);
        let idle = |app: &AppData| {
            app.cur.transport.export_stage.is_none()
                && app.cur.transport.pending_render.is_none()
                && app.cur.loudness.phase == LoudnessPhase::Idle
                && app.cur.pipc.pending_clip_fx_bounce.is_none()
        };
        let refused = |app: &mut AppData| {
            for press in [export_wav as fn(&mut AppData), |app| app.handle_event(AppEvent::AnalyzeLoudness)] {
                press(app);
                assert!(idle(app) && app.ui_ephemeral.export_range_picker.is_none());
                assert!(app.ui_ephemeral.status_message.contains("再読込"), "{}", app.ui_ephemeral.status_message);
            }
        };
        refused(&mut app);
        app.handle_event(AppEvent::BounceClipInPlace(ClipKey { track_id: track, clip_id }));
        assert!(idle(&app) && app.ui_ephemeral.status_message.contains("再読込"), "{}", app.ui_ephemeral.status_message);

        reload(&mut app, device_id);
        export_wav(&mut app);
        assert!(app.cur.transport.pending_render.is_some(), "再読込の返事を待つ");
        fake_plugin_load_failed(&mut app, device_id, "test.synth", "boom");
        refused(&mut app);

        let bypass = |app: &mut AppData, on: bool| {
            app.edit_song(|song| song.plugin_by_id_mut(device_id).expect("plugin").bypassed = on);
        };
        bypass(&mut app, true);
        export_wav(&mut app);
        assert!(app.cur.transport.export_stage.is_some(), "オフの plugin の音は、もともと入らない");
        app.handle_event(AppEvent::Audio(common::protocol::AudioEvent::ExportWavComplete {
            project: app.pk(),
            error: None,
            cancelled: true,
        }));
        bypass(&mut app, false);
        refused(&mut app);

        reload(&mut app, device_id);
        fake_plugin_loaded(&mut app, track, 0, "test.synth");
        export_wav(&mut app);
        assert!(app.cur.transport.export_stage.is_some(), "戻れば始まる");
    }
}
