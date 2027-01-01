//! r.md #51: 録音とトランスポートの一本化 — AppData 側 headless 回帰。
//!
//! 検証するのは「Rec を押してから止めるまで」の状態遷移と IPC で、
//! いずれも実機でしか出ない症状 (プレイヘッド凍結 / Rec 点きっぱなし /
//! 止めたのに鳴り続ける) の再発を型と assert で塞ぐためのもの。
//!
//! 前提として、`transport.is_playing` と `recording.live` は **engine の観測値**
//! なので、テストは `AppEvent::Tick` を組み立てて engine の応答を模す。
//! production の poller (`daw_gui/src/main.rs::spawn_playhead_poller`) が
//! `AudioBridge` から読んで送るのと同じ内容。

use std::sync::Arc;

use common::protocol::{AudioCommand, PluginCommand, RowRecording};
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
        None,
        48_000,
    );
    (app, audio_rx, plugin_rx)
}

fn drain(rx: &mut UnboundedReceiver<AudioCommand>) -> Vec<AudioCommand> {
    let mut v = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        v.push(msg);
    }
    v
}

/// 先頭トラックを録音待機にする。
fn arm_first_track(app: &mut AppData) -> u32 {
    let track_id = app.cur.song_doc.song().tracks[0].id;
    app.handle_event(AppEvent::ToggleTrackArmed(track_id));
    assert!(
        app.cur.song_doc.song().tracks[0].armed,
        "arm_first_track: armed にならなかった"
    );
    track_id
}

/// engine からの Tick を 1 回模す (playhead は拍でなくサンプル)。
fn tick(app: &mut AppData, playing: bool, recording_live: bool, samples: u64) {
    app.handle_event(AppEvent::Tick {
        project: app.pk(),
        samples,
        // engine は sample と一緒にその位置の拍を publish する (120 BPM / 48kHz)。
        beat: samples as f64 / 24_000.0,
        preroll: 0,
        playing,
        recording_live,
    });
}

/// 120 BPM / 48kHz で `beat` 拍に相当するサンプル位置。
fn samples_at_beat(beat: f64) -> u64 {
    (beat * 60.0 / 120.0 * 48_000.0) as u64
}

/// 先頭トラックの先頭クリップに録音されたノート。
fn recorded_notes(app: &AppData) -> Vec<common::model::Note> {
    let song = app.cur.song_doc.song();
    let Some(clip) = song.tracks[0].clips.first() else {
        return Vec::new();
    };
    song.clip_notes(clip).to_vec()
}

/// Rec 単独の録音開始は `play()` と同じ経路を通り、count-in → Play の順で
/// engine へ届く。旧実装は生の `Play` だけを送っていたため、GUI が「再生中」を
/// 知らずプレイヘッドが凍っていた (r.md #51 の本体)。
#[test]
fn rec_単独開始は_count_in_の後に_play_を送る() {
    let (mut app, mut audio_rx, _p) = build_app();
    arm_first_track(&mut app);
    app.handle_event(AppEvent::SetCountInBars(1));
    let _ = drain(&mut audio_rx);

    app.handle_event(AppEvent::ToggleMidiRecording);

    let sent = drain(&mut audio_rx);
    let start_at = sent
        .iter()
        .position(|c| matches!(c, AudioCommand::StartRecording { .. }))
        .expect("StartRecording が送られていない");
    let play_at = sent
        .iter()
        .position(|c| matches!(c, AudioCommand::Play { .. }))
        .expect("Play が送られていない");
    assert!(
        start_at < play_at,
        "録音の開始は Play より先に届く必要がある (逆だと 1 バッファぶん曲が進んでから録音に入る): {sent:?}"
    );
    // 4/4 の 1 小節 = 4 拍 = 120BPM/48kHz で 96000 samples。
    assert_eq!(
        sent[play_at],
        AudioCommand::Play {
            project: app.pk(),
            preroll_samples: 96_000
        }
    );
    assert!(app.cur.recording.requested, "Rec ボタンは点灯する");
    assert!(
        !app.cur.recording.live,
        "engine の観測前に録音実体が立ってはいけない (count-in を飛ばす)"
    );
}

/// count-in の長さは拍子の 1 小節 (6/8 は 4 分音符 3 つ分)。
#[test]
fn count_in_の長さは拍子の_1_小節() {
    for ((num, den), samples) in [((3, 4), 72_000), ((5, 4), 120_000), ((6, 8), 72_000), ((7, 8), 84_000), ((2, 2), 96_000)] {
        let (mut app, mut audio_rx, _p) = build_app();
        arm_first_track(&mut app);
        app.edit_song(|song| song.time_sig = (num, den));
        app.handle_event(AppEvent::SetCountInBars(1));
        app.handle_event(AppEvent::ToggleMidiRecording);
        let sent = drain(&mut audio_rx);
        let preroll = sent.iter().find_map(|c| if let AudioCommand::Play { preroll_samples, .. } = c { Some(*preroll_samples) } else { None });
        assert_eq!(preroll, Some(samples), "{num}/{den}");
    }
}

/// count-in 無し (既定) の録音開始でも、engine に「録音中」を伝える。
/// これを送らないと engine は `recording_live` を立てず、曲末 auto-stop も
/// 抑止しない = **1 音も記録されないのに再生だけ始まる**。
#[test]
fn count_in_無しでも_start_recording_を送る() {
    let (mut app, mut audio_rx, _p) = build_app();
    arm_first_track(&mut app);
    assert_eq!(app.cur.recording.count_in_bars, 0, "前提: 既定は count-in 無し");
    let _ = drain(&mut audio_rx);

    app.handle_event(AppEvent::ToggleMidiRecording);

    let sent = drain(&mut audio_rx);
    let start_at = sent
        .iter()
        .position(|c| matches!(c, AudioCommand::StartRecording { .. }))
        .unwrap_or_else(|| panic!("count-in 0 でも StartRecording を送る: {sent:?}"));
    let play_at = sent
        .iter()
        .position(|c| matches!(c, AudioCommand::Play { .. }))
        .expect("Play が送られていない");
    assert!(start_at < play_at, "録音の開始は Play より先: {sent:?}");
}

/// 録音待機のトラックが無ければ、録音も再生も始めない。
#[test]
fn 録音待機が無ければ何も始まらない() {
    let (mut app, mut audio_rx, _p) = build_app();
    for t in app.cur.song_doc.song().tracks.iter() {
        assert!(!t.armed, "前提: 初期状態は arm されていない");
    }
    let _ = drain(&mut audio_rx);

    app.handle_event(AppEvent::ToggleMidiRecording);

    assert!(!app.cur.recording.requested);
    let sent = drain(&mut audio_rx);
    assert!(
        !sent.iter().any(|c| matches!(c, AudioCommand::Play { .. })),
        "録音先が無いのに再生だけ始めない: {sent:?}"
    );
    assert!(app.ui_ephemeral.status_message.contains("録音待機"));
}

/// 再生中の Rec (パンチイン) は count-in を使わず、停止で戻る位置も動かさない。
#[test]
fn 再生中の_rec_はパンチインで_count_in_を使わない() {
    let (mut app, mut audio_rx, _p) = build_app();
    arm_first_track(&mut app);
    app.handle_event(AppEvent::SetCountInBars(2));
    // ruler をクリックして beat 8 から再生した状態 (= 停止ホームは 8)。
    app.handle_event(AppEvent::PlayFromCursor { beat: 8.0 });
    tick(&mut app, true, false, samples_at_beat(12.0));
    let home_before = app.cur.transport.home_beat;
    let _ = drain(&mut audio_rx);

    app.handle_event(AppEvent::ToggleMidiRecording);

    let sent = drain(&mut audio_rx);
    assert_eq!(
        sent.iter()
            .filter(|c| matches!(c, AudioCommand::Play { .. }))
            .count(),
        0,
        "既に走っている transport へ Play を再送しない: {sent:?}"
    );
    assert!(
        sent.contains(&AudioCommand::StartRecording { project: app.pk() }),
        "パンチインは count-in 無しで録音を開始する: {sent:?}"
    );
    assert_eq!(app.cur.transport.home_beat, home_before, "パンチインはホームを動かさない");
}

/// Rec 再押下はパンチアウト — 録音だけ終わり、transport は止めない。
#[test]
fn rec_再押下は録音だけ終えて再生を続ける() {
    let (mut app, mut audio_rx, _p) = build_app();
    arm_first_track(&mut app);
    app.handle_event(AppEvent::ToggleMidiRecording);
    tick(&mut app, true, true, samples_at_beat(4.0));
    assert!(app.cur.recording.live, "前提: 録音実体が走っている");
    let _ = drain(&mut audio_rx);

    app.handle_event(AppEvent::ToggleMidiRecording);

    assert!(!app.cur.recording.requested, "Rec は消灯する");
    let sent = drain(&mut audio_rx);
    assert!(
        sent.contains(&AudioCommand::StopRecording { project: app.pk() })
            && sent.contains(&AudioCommand::CancelCountIn { project: app.pk() }),
        "engine の録音セッションを閉じ、数えている途中なら打ち切る: {sent:?}"
    );
    assert!(
        !sent.contains(&AudioCommand::Stop { project: app.pk() }),
        "パンチアウトで transport を止めない: {sent:?}"
    );
    assert!(
        app.cur.transport.is_playing,
        "観測値は再生中のまま (engine は走り続けている)"
    );
}

/// engine が止まったのを観測したら、どんな止まり方でも録音セッションが閉じる。
/// プレイヘッドは止まった位置に留まり (r.md #121)、ホーム (録音を始めた位置) は
/// 次の Space が使う。曲末 auto-stop / crash / 書き出しがすべてこの合流点を通る。
#[test]
fn 停止の観測で録音が閉じプレイヘッドは停止位置に留まる() {
    let (mut app, mut audio_rx, _p) = build_app();
    arm_first_track(&mut app);
    // beat 4 から再生 → そこでパンチイン (= 停止ホームは 4)。
    app.handle_event(AppEvent::PlayFromCursor { beat: 4.0 });
    tick(&mut app, true, false, samples_at_beat(4.0));
    app.handle_event(AppEvent::ToggleMidiRecording);
    tick(&mut app, true, true, samples_at_beat(9.0));
    assert_eq!(app.cur.transport.playhead_beat, Some(9.0));
    let _ = drain(&mut audio_rx);

    // engine が (曲末なり Stop なりで) 止まったことを観測する。
    tick(&mut app, false, false, samples_at_beat(9.0));

    assert!(!app.cur.recording.requested, "停止したら録音は閉じる");
    assert!(!app.cur.recording.live);
    assert_eq!(app.cur.transport.playhead_beat, Some(9.0), "止まった位置に留まる");
    assert_eq!(app.cur.transport.home_beat, Some(4.0), "ホーム (録音を始めた位置) は残る");
    let sent = drain(&mut audio_rx);
    assert!(
        !sent.iter().any(|c| matches!(c, AudioCommand::SeekTo { .. })),
        "停止で engine のカーソルを動かさない: {sent:?}"
    );
    assert!(
        sent.iter().any(|c| matches!(c, AudioCommand::StopRecording { project: _ })),
        "engine 側の録音セッションも閉じる: {sent:?}"
    );
}

/// 録音実体が走っていない間 (count-in / 読み込み待ち / 停止中) の入力は
/// 記録しない。凍ったプレイヘッドへノートが積み上がるのを構造的に防ぐ。
#[test]
fn count_in_中の入力は記録されない() {
    let (mut app, _a, _p) = build_app();
    arm_first_track(&mut app);
    app.handle_event(AppEvent::SetCountInBars(1));
    app.handle_event(AppEvent::ToggleMidiRecording);
    // engine は走り出したが count-in 中 (recording_live=false)。
    tick(&mut app, true, false, 0);

    app.handle_event(AppEvent::MidiNoteOn {
        at_ns: 0,
        channel: 0,
        pitch: 60,
        velocity: 100,
    });
    assert_eq!(
        app.cur.song_doc.song().tracks[0].clips.len(),
        0,
        "count-in 中はクリップも作らない"
    );

    // count-in 明け。
    tick(&mut app, true, true, samples_at_beat(4.0));
    app.handle_event(AppEvent::MidiNoteOn {
        at_ns: 0,
        channel: 0,
        pitch: 60,
        velocity: 100,
    });
    assert_eq!(
        app.cur.song_doc.song().tracks[0].clips.len(),
        1,
        "count-in 明けの入力は記録される"
    );
}

/// 同じ位置・同じ高さのノートが 2 本あっても、note_off は正しい方の長さを
/// 確定する (安定 id で引く)。値照合で探し直していた旧実装は常に 1 本目に
/// 当たり、2 本目が仮の長さ 0.05 拍のまま残っていた。
#[test]
fn 同位置同ピッチでも_note_off_は正しいノートを確定する() {
    let (mut app, _a, _p) = build_app();
    let track_id = arm_first_track(&mut app);
    app.handle_event(AppEvent::ToggleMidiRecording);
    tick(&mut app, true, true, samples_at_beat(0.0));

    // 1 本目: beat 0 で on → beat 1 で off。
    app.handle_event(AppEvent::MidiNoteOn {
        at_ns: 0,
        channel: 0,
        pitch: 60,
        velocity: 100,
    });
    tick(&mut app, true, true, samples_at_beat(1.0));
    app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 60 });

    // 2 本目: 同じ beat 0 へ戻して on → beat 3 で off (= オーバーダブ)。
    // 再生中はプレイヘッドが Tick 追従なので、巻き戻した Tick を届ければよい。
    tick(&mut app, true, true, samples_at_beat(0.0));
    app.handle_event(AppEvent::MidiNoteOn {
        at_ns: 0,
        channel: 0,
        pitch: 60,
        velocity: 100,
    });
    tick(&mut app, true, true, samples_at_beat(3.0));
    app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 60 });

    let notes = recorded_notes(&app);
    assert_eq!(notes.len(), 2, "オーバーダブは重ねたまま残す");
    let mut lengths: Vec<f64> = notes.iter().map(|n| n.duration_beats).collect();
    lengths.sort_by(f64::total_cmp);
    assert_eq!(lengths, vec![1.0, 3.0], "2 本とも実際の長さで確定する");
    let _ = track_id;
}

/// 録音 take の最中に触ったツマミ / インスペクタの数値欄 / カラーピッカーの bracket は take の step に入り、
/// それらを閉じても take は割れない (以後のノートも同じ step)。take を閉じた後の操作は別 step。
#[test]
fn take_の最中のツマミと数値欄は_take_を割らない() {
    use common::model::{AutomationTarget, TrackBuiltinParam};
    use daw_gui::app::{ColorPickerTarget, ParamSurface};
    let (mut app, _a, _p) = build_app();
    let track_id = arm_first_track(&mut app);
    let before = app.cur.song_doc.history_current();
    let base_volume = app.cur.song_doc.song().tracks[0].volume;
    let note = |app: &mut AppData, pitch: u8, from: f64, to: f64| {
        tick(app, true, true, samples_at_beat(from));
        app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch, velocity: 100 });
        tick(app, true, true, samples_at_beat(to));
        app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch });
    };
    let volume = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);

    app.handle_event(AppEvent::ToggleMidiRecording);
    note(&mut app, 60, 0.0, 1.0);
    let surface = ParamSurface::MixerStrip;
    app.handle_event(AppEvent::ParamGestureBegin { surface, track_id, target: volume.clone() });
    app.handle_event(AppEvent::SetTrackVolume { track: track_id, amp: 0.5 });
    app.handle_event(AppEvent::ParamGestureEnd { surface, track_id, target: volume });
    note(&mut app, 62, 1.0, 2.0);
    app.handle_event(AppEvent::BeginInspectorScrub);
    app.handle_event(AppEvent::SetTrackVolume { track: track_id, amp: 0.25 });
    app.handle_event(AppEvent::EndInspectorScrub);
    let rect = daw_ui_renderer::Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0 };
    app.open_color_picker(ColorPickerTarget::Track(track_id), rect);
    app.close_color_picker();
    note(&mut app, 64, 2.0, 3.0);
    assert!(app.cur.song_doc.gesture_active(), "内側の bracket を閉じても take は開いたまま");
    app.handle_event(AppEvent::ToggleMidiRecording);

    assert_eq!(recorded_notes(&app).len(), 3);
    assert_eq!(app.cur.song_doc.history_current(), before + 1, "take は 1 step: {:?}", app.cur.song_doc.history_labels());
    app.handle_event(AppEvent::SetTrackVolume { track: track_id, amp: 0.75 });
    assert_eq!(app.cur.song_doc.history_current(), before + 2, "take の後の操作は別 step");
    app.handle_event(AppEvent::Undo);
    assert_eq!(recorded_notes(&app).len(), 3, "take の後の操作だけ戻る");
    app.handle_event(AppEvent::Undo);
    assert!(recorded_notes(&app).is_empty(), "もう 1 回で take がノートもツマミも数値欄もまとめて戻る");
    assert_eq!(app.cur.song_doc.song().tracks[0].volume, base_volume);
}

/// 録音待機トラックは transport 状態に関わらず入力を発音する
/// (インプットモニター)。旧実装はこの経路が無く、弾いても音が鳴らなかった。
#[test]
fn 録音待機トラックは停止中でも弾いた音を鳴らす() {
    let (mut app, mut audio_rx, _p) = build_app();
    let track_id = arm_first_track(&mut app);
    let _ = drain(&mut audio_rx);

    app.handle_event(AppEvent::MidiNoteOn {
        at_ns: 0,
        channel: 0,
        pitch: 60,
        velocity: 90,
    });
    let sent = drain(&mut audio_rx);
    assert!(
        sent.contains(&AudioCommand::PreviewNoteOn {
            project: app.pk(),
            track_id,
            pitch: 60,
            velocity: 90,
        }),
        "停止中でもモニターへ流す: {sent:?}"
    );

    app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 60 });
    let sent = drain(&mut audio_rx);
    assert!(
        sent.contains(&AudioCommand::PreviewNoteOff {
            project: app.pk(),
            track_id,
            pitch: 60
        }),
        "note-off も届く: {sent:?}"
    );

    // arm を外したら、押しっぱなしでも消音する (note-off はもう届かない)。
    app.handle_event(AppEvent::MidiNoteOn {
        at_ns: 0,
        channel: 0,
        pitch: 62,
        velocity: 90,
    });
    let _ = drain(&mut audio_rx);
    app.handle_event(AppEvent::ToggleTrackArmed(track_id));
    let sent = drain(&mut audio_rx);
    assert!(
        sent.contains(&AudioCommand::PreviewNoteOff {
            project: app.pk(),
            track_id,
            pitch: 62
        }),
        "arm 解除で鳴らしていた音を止める: {sent:?}"
    );
}

/// `(始まり, 長さ)` の空の MIDI クリップを先頭トラックに並べて、録音を始める。
fn app_recording_over(clips: &[(f64, f64)]) -> AppData {
    let empty = common::model::MidiContent { next_note_id: 1, ..Default::default() };
    app_recording_into(clips.iter().map(|&(start, len)| (start, len, empty.clone())).collect())
}

/// `(始まり, 長さ, 中身)` の MIDI クリップを先頭トラックに並べて、録音を始める。
fn app_recording_into(clips: Vec<(f64, f64, common::model::MidiContent)>) -> AppData {
    use common::model::{Clip, ClipContent};
    let (mut app, _a, _p) = build_app();
    arm_first_track(&mut app);
    app.edit_song(|song| {
        song.tracks[0].clips.clear();
        for (id, (start_beat, length_beats, content)) in (1..).zip(clips) {
            let content_id = song.alloc_content(ClipContent::Midi(content), String::new());
            song.tracks[0].clips.push(Clip { id, start_beat, length_beats, content_id, ..Clip::default() });
        }
        song.tracks[0].next_clip_id = 100;
    });
    app.handle_event(AppEvent::ToggleMidiRecording);
    app
}

fn key_down(app: &mut AppData, at: f64, pitch: u8) {
    tick(app, true, true, samples_at_beat(at));
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch, velocity: 100 });
}

fn key_up(app: &mut AppData, at: f64, pitch: u8) {
    tick(app, true, true, samples_at_beat(at));
    app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch });
}

/// クリップごとの `(始まり, 長さ, (曲の拍, 長さ, 鳴る長さ) のノート)`。
#[allow(clippy::type_complexity)]
fn takes(app: &AppData) -> Vec<(f64, f64, Vec<(f64, f64, f64)>)> {
    let song = app.cur.song_doc.song();
    let mut clips: Vec<_> = song.tracks[0].clips.iter().collect();
    clips.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    let note = |c: &common::model::Clip, n: &common::model::Note| {
        (c.content_to_song_beat(n.start_beat), n.duration_beats, c.windowed_note_len(n).unwrap_or(0.0))
    };
    clips.into_iter().map(|c| (c.start_beat, c.length_beats, song.clip_notes(c).iter().map(|n| note(c, n)).collect())).collect()
}

/// 録音の動きは、ほかの置く操作 (`docs/plan_note_ownership.md` §0.4) と違う: 押したままクリップの終わりを越えると、
/// クリップは伸びず音が切れる。終わりから 1 拍以内で弾くとそこから 4 拍伸び、次のクリップの頭を削る。離れた所では新しくできる。
#[test]
fn 録音はクリップを終わりの近くだけで伸ばし_離れた所では新しく作る() {
    let mut app = app_recording_over(&[(0.0, 4.0), (8.0, 4.0)]);
    key_down(&mut app, 3.5, 60);
    key_up(&mut app, 5.5, 60);
    assert_eq!(takes(&app)[0], (0.0, 4.0, vec![(3.5, 2.0, 0.5)]), "押したまま越えると、境目で切れる");
    key_down(&mut app, 4.75, 62);
    key_up(&mut app, 5.75, 62);
    assert_eq!(
        takes(&app),
        [(0.0, 8.75, vec![(3.5, 2.0, 2.0), (4.75, 1.0, 1.0)]), (8.75, 3.25, vec![])],
        "弾いた所から 4 拍伸び、次のクリップの頭が削れる"
    );
    key_down(&mut app, 20.0, 64);
    key_up(&mut app, 20.5, 64);
    assert_eq!(takes(&app)[2], (20.0, 4.0, vec![(20.0, 0.5, 0.5)]));
}

/// 押している間に、弾いたクリップが別の所へ動いても、離したときの長さはそのノートに付く。
#[test]
fn 押している間にクリップが動いても離した長さが付く() {
    let mut app = app_recording_over(&[(0.0, 4.0)]);
    key_down(&mut app, 1.0, 60);
    app.edit_song(|song| song.tracks[0].clips[0].start_beat = 8.0);
    key_up(&mut app, 2.5, 60);
    assert_eq!(takes(&app), [(8.0, 4.0, vec![(9.0, 1.5, 1.5)])]);
}

/// 鍵盤を押したまま録っている間は、カーソルキーでノートを動かさない (録音中のノートに重ねたり、それを別のクリップへ移したりすると、
/// 離した長さが付かない)。離せば動かせる。
#[test]
fn 鍵盤を押している間はカーソルキーで動かさない() {
    use common::model::{ClipKey, Note};
    let mut app = app_recording_over(&[(0.0, 8.0)]);
    let clip = ClipKey { track_id: app.cur.song_doc.song().tracks[0].id, clip_id: 1 };
    app.edit_song(|song| {
        let notes = song.notes_in_clip_mut(clip).unwrap();
        notes.push(Note { id: 50, start_beat: 5.0, duration_beats: 1.0, pitch: 60, ..Note::default() });
    });
    app.handle_event(AppEvent::SetClipSelection(vec![clip]));
    app.handle_event(AppEvent::SetNoteSelection(vec![daw_gui::app::NoteKey { clip, note: 50 }]));
    let left = |app: &mut AppData| app.handle_event(AppEvent::NudgeSelectedNoteTime { step: daw_gui::event::NudgeStep::Bar, steps: -1 });
    key_down(&mut app, 1.0, 60);
    left(&mut app);
    key_up(&mut app, 2.5, 60);
    assert_eq!(takes(&app), [(0.0, 8.0, vec![(5.0, 1.0, 1.0), (1.0, 1.5, 1.5)])]);
    left(&mut app);
    assert!(takes(&app)[0].2.contains(&(1.0, 1.0, 1.0)), "離せば動く: {:?}", takes(&app));
}

/// 歌詞の本文のあるクリップへ録ったノートも、描いたノートと同じく本文を前から歌う。本文は変わらず、取り消しは 1 回で
/// 戻る。本文の無いクリップでは、歌詞なしのまま。
#[test]
fn 録ったノートも歌詞の本文を前から歌う() {
    use common::model::{ClipContent, ClipKey, MidiContent, Note};
    let kana = |app: &AppData| {
        let song = app.cur.song_doc.song();
        let ClipContent::Midi(c) = &song.clip_contents[&song.tracks[0].clips[0].content_id] else { panic!("midi") };
        let mut notes: Vec<&Note> = c.notes.iter().collect();
        notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
        let sung = al.sung();
        let kana = notes.iter().map(|n| match sung[&n.id] {
            common::lyric_text::Sung::Kana(kana) => kana,
            _ => "_",
        });
        (c.lyric_text.clone(), kana.collect::<Vec<_>>().join("・"))
    };
    let content = |text: &str| {
        let notes = (1..=3).map(|id| Note {
            id,
            start_beat: f64::from(id - 1),
            duration_beats: 1.0,
            pitch: 60,
            ..Note::default()
        });
        MidiContent { notes: notes.collect(), next_note_id: 4, lyric_text: text.into(), ..Default::default() }
    };
    for (text, during, after) in [("さくら", "さ・く・ら・_", "さ・く・ら・_・_"), ("", "_・_・_・_", "_・_・_・_・_")] {
        let mut app = app_recording_into(vec![(0.0, 8.0, content(text))]);
        let start = kana(&app);
        key_down(&mut app, 1.5, 64);
        assert_eq!(kana(&app).1, during, "弾いたときに変わる");
        key_up(&mut app, 1.75, 64);
        key_down(&mut app, 3.0, 64);
        tick(&mut app, true, true, samples_at_beat(3.5));
        app.handle_event(AppEvent::ToggleMidiRecording);
        assert_eq!(kana(&app), (text.to_string(), after.to_string()));
        assert_eq!(takes(&app)[0].2[3..], [(1.5, 0.25, 0.25), (3.0, 0.5, 0.5)]);
        app.handle_event(AppEvent::Undo);
        assert_eq!((kana(&app), takes(&app)[0].2.len()), (start, 3), "取り消しは 1 回");
    }

    // 録っている間に録った音を描いたノートで上書きしても、本文を直しても、そのまま正しい。
    let mut app = app_recording_into(vec![(0.0, 8.0, content("さくら"))]);
    let clip = ClipKey { track_id: app.cur.song_doc.song().tracks[0].id, clip_id: 1 };
    key_down(&mut app, 0.5, 64);
    key_up(&mut app, 0.75, 64);
    app.handle_event(AppEvent::PlaceNotes(daw_gui::app::NotePlacement::drawing(clip, 0.5, 0.25, 64, false)));
    assert_eq!(kana(&app).1, "さ・く・ら・_");
    app.handle_event(AppEvent::Lyrics(daw_gui::event_lyrics::LyricEvent::SetClipText { clip, text: "さくらさ".into() }));
    app.handle_event(AppEvent::ToggleMidiRecording);
    assert_eq!(kana(&app), ("さくらさ".into(), "さ・く・ら・さ".into()));
}

/// 焼き始め (Bounce / オーディオの Glue) で録音は終わり、再生は続く。押したままの音は焼き始めた所までの長さになり、焼くのは録り終えた
/// 曲。黙って終えず、焼いている間も焼き終わりも帯に出す。焼かないとき (断る・焼かない結合) は録音が続く。
#[test]
fn 焼き始めると録音を終え_押したままの音はそこまでの長さで残る() {
    use common::model::{AudioContent, AudioEvent, Clip, ClipContent, ClipKey, LaneRef, Track};
    use common::protocol::AudioEvent as Reply;
    use daw_gui::event_split::{SplitJoinEvent, SplitSurface};

    const NOTE: &str = "焼き始めたので録音を終えました";
    /// 録音先 (先頭) と、2 拍ずつのオーディオ・字幕・無効なオーディオのトラック (`[録音先, オーディオ, 字幕, 無効]` の id) で、
    /// 拍 1 から鍵を押したまま拍 3 まで録った所。
    fn holding(dir: &std::path::Path) -> (AppData, UnboundedReceiver<AudioCommand>, [u32; 4]) {
        let (mut app, mut audio_rx, _p) = build_app();
        app.cur.song_doc.file_path = Some(dir.join("proj.daw"));
        let rec = arm_first_track(&mut app);
        app.edit_song(|song| {
            song.tracks.truncate(1);
            let audio = || {
                let event = AudioEvent { id: 1, event_length_beats: 2.0, ..AudioEvent::default() };
                ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 })
            };
            for (id, content, enabled) in [(101, audio(), true), (102, ClipContent::Text(Default::default()), true), (103, audio(), false)] {
                let content_id = song.alloc_content(content, "音".into());
                let clip = Clip { id: 1, start_beat: 0.0, length_beats: 2.0, content_id, ..Clip::default() };
                song.tracks.push(Track { id, clips: vec![clip], next_clip_id: 2, enabled, ..Track::default() });
            }
        });
        app.handle_event(AppEvent::ToggleMidiRecording);
        key_down(&mut app, 1.0, 64);
        tick(&mut app, true, true, samples_at_beat(3.0));
        drain(&mut audio_rx);
        (app, audio_rx, [rec, 101, 102, 103])
    }
    let glue = |app: &mut AppData, track: u32| {
        app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 2.0, lanes: vec![LaneRef::Track(track)] });
        app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips }));
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let first = |track_id| ClipKey { track_id, clip_id: 1 };
    let held = |app: &AppData| takes(app)[0].2.clone();

    type Bake<'a> = (&'a str, &'a dyn Fn(&mut AppData, [u32; 4]));
    let bakes: [Bake; 4] = [
        ("In Place", &|app, [_, audio, ..]| app.handle_event(AppEvent::BounceClipInPlace(first(audio)))),
        ("With FX", &|app, [_, audio, ..]| app.handle_event(AppEvent::BounceClipWithFx(first(audio)))),
        ("Glue", &|app, [_, audio, ..]| glue(app, audio)),
        ("録っているクリップ", &|app, [rec, ..]| {
            let clip_id = app.cur.song_doc.song().tracks[0].clips[0].id;
            app.handle_event(AppEvent::BounceClipInPlace(ClipKey { track_id: rec, clip_id }));
        }),
    ];
    for (what, bake) in bakes {
        let (mut app, mut audio_rx, ids) = holding(dir.path());
        bake(&mut app, ids);
        assert!(!app.cur.recording.requested, "{what}: 録音は終わる: {}", app.ui_ephemeral.status_message);
        assert_eq!(held(&app), [(1.0, 2.0, 2.0)], "{what}: 焼き始めた所までの長さ");
        assert!(app.ui_ephemeral.status_message.contains(NOTE), "{what}: {}", app.ui_ephemeral.status_message);
        let sent = drain(&mut audio_rx);
        assert!(!sent.iter().any(|m| matches!(m, AudioCommand::Stop { .. })), "{what}: 再生は止めない");
        let stop = sent.iter().position(|m| matches!(m, AudioCommand::StopRecording { .. })).expect("録音を終える");
        let (at, request) = sent.iter().enumerate().find(|(_, m)| matches!(m, AudioCommand::BounceClipFxOnline { .. })).expect("焼き始める");
        assert!(stop < at, "{what}");
        // 焼く曲 (直前の LoadSong) にも、録り終えた長さが入っている。
        let baked = sent[..at].iter().rev().find_map(|m| if let AudioCommand::LoadSong { song, .. } = m { Some(song) } else { None });
        if what == "録っているクリップ" {
            let song = baked.expect("焼く曲");
            assert_eq!(song.clip_notes(&song.tracks[0].clips[0])[0].duration_beats, 2.0);
        }
        // 焼いている間に離しても変わらない。
        key_up(&mut app, 3.5, 64);
        assert_eq!(held(&app), [(1.0, 2.0, 2.0)], "{what}: 後から離しても変わらない");

        let AudioCommand::BounceClipFxOnline { path, source_track, source_clip, .. } = request.clone() else { unreachable!() };
        let error = Some("焼けない".to_string());
        app.handle_event(AppEvent::Audio(Reply::BounceClipFxComplete { project: app.pk(), path, source_track, source_clip, error, frames: 0 }));
        assert!(app.ui_ephemeral.status_message.contains(NOTE), "{what}: 終わりの文 {}", app.ui_ephemeral.status_message);

        // 弾き続けても、録っていたクリップを選んでいてもステップ入力にはならない。再生を止めたらステップ入力できる。
        app.cur.recording.step_input = true;
        let clip_id = app.cur.song_doc.song().tracks[0].clips[0].id;
        app.handle_event(AppEvent::SetClipSelection(vec![ClipKey { track_id: ids[0], clip_id }]));
        tick(&mut app, true, false, samples_at_beat(4.0));
        app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 65, velocity: 100 });
        assert_eq!(held(&app), [(1.0, 2.0, 2.0)], "{what}: 弾き続けても書かない");
        tick(&mut app, false, false, samples_at_beat(5.0));
        app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 67, velocity: 100 });
        assert_eq!(held(&app).len(), 2, "{what}: 止めたらステップ入力");
        app.handle_event(AppEvent::Undo);
        app.handle_event(AppEvent::Undo);
        assert!(takes(&app).is_empty(), "{what}: 録音は取り消し 1 回: {:?}", takes(&app));
    }

    let refused: [Bake; 7] = [
        ("字幕の Bounce", &|app, [_, _, text, _]| app.handle_event(AppEvent::BounceClipInPlace(first(text)))),
        ("無効なトラックの Bounce", &|app, [.., off]| app.handle_event(AppEvent::BounceClipInPlace(first(off)))),
        ("無効なトラックの Glue", &|app, [.., off]| glue(app, off)),
        ("解析中の Bounce", &|app, [_, audio, ..]| {
            app.cur.loudness.phase = daw_gui::state::LoudnessPhase::Running;
            app.handle_event(AppEvent::BounceClipInPlace(first(audio)));
            app.cur.loudness.phase = daw_gui::state::LoudnessPhase::Idle;
        }),
        ("置き場の無い Bounce", &|app, [_, audio, ..]| {
            app.cur.song_doc.file_path = None;
            app.handle_event(AppEvent::BounceClipInPlace(first(audio)));
        }),
        ("置き場の無い Glue", &|app, [_, audio, ..]| {
            app.cur.song_doc.file_path = None;
            glue(app, audio);
        }),
        ("字幕の結合 (焼かない)", &|app, [_, _, text, _]| glue(app, text)),
    ];
    for (what, bake) in refused {
        let (mut app, mut audio_rx, ids) = holding(dir.path());
        bake(&mut app, ids);
        assert!(app.cur.recording.requested, "{what}: 録音は続く");
        let ended = |m: &AudioCommand| matches!(m, AudioCommand::StopRecording { .. } | AudioCommand::BounceClipFxOnline { .. });
        assert!(!drain(&mut audio_rx).iter().any(ended), "{what}");
        assert!(!app.ui_ephemeral.status_message.contains(NOTE), "{what}: {}", app.ui_ephemeral.status_message);
        key_up(&mut app, 3.5, 64);
        assert_eq!(held(&app), [(1.0, 2.5, 2.5)], "{what}: 離した所までの長さ");
    }

    // 2 本のトラックを続けて焼く間に Rec を押しても、次を焼き始めるときにまた終える。
    let (mut app, mut audio_rx, [_, audio, _, off]) = holding(dir.path());
    app.edit_song(|song| song.track_by_id_mut(off).unwrap().enabled = true);
    app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 2.0, lanes: [audio, off].map(LaneRef::Track).to_vec() });
    app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips }));
    app.handle_event(AppEvent::ToggleMidiRecording);
    assert!(app.cur.recording.requested, "前提: 焼いている間に録り始めた");
    let bake = |m: AudioCommand| if let AudioCommand::BounceClipFxOnline { path, source_track, .. } = m { Some((path, source_track)) } else { None };
    let (path, source_track) = drain(&mut audio_rx).into_iter().find_map(bake).expect("1 本目");
    app.handle_event(AppEvent::Audio(Reply::BounceClipFxComplete { project: app.pk(), path, source_track, source_clip: 0, error: None, frames: 1 }));
    assert!(drain(&mut audio_rx).into_iter().find_map(bake).is_some_and(|(_, next)| next != source_track), "2 本目");
    assert!(!app.cur.recording.requested);
}

/// 読み込み待ちで再生を預かっている間に録音をやめたら、読み込みの後は録音なしで再生する (Rec が消えたまま録音が始まらない)。
#[test]
fn 読み込み待ちの録音をやめたら_後から録音は始まらない() {
    let (mut app, mut audio_rx, _p) = build_app();
    arm_first_track(&mut app);
    app.handle_event(AppEvent::ToggleMidiRecording);
    // 読み込み待ちの形にする。
    app.cur.transport.pending_play =
        Some(daw_gui::state::PlayRequest { from: daw_gui::state::PlayFrom::Home, record: true, count_in: 48_000, cell_home: false });
    drain(&mut audio_rx);
    app.handle_event(AppEvent::ToggleMidiRecording);
    let sent = drain(&mut audio_rx);
    assert!(sent.iter().any(|m| matches!(m, AudioCommand::Play { preroll_samples: 0, .. })), "預かった再生は数えずに走る: {sent:?}");
    assert!(!sent.iter().any(|m| matches!(m, AudioCommand::StartRecording { .. })), "{sent:?}");
}

/// 読み込み待ちで録音を預かっている間に Space を押しても、読み込みの後は録音として走り出す (Rec だけが点いて何も録れない、に
/// ならない)。
#[test]
fn 読み込み待ちの録音は_space_を押しても録音のまま() {
    let (mut app, mut audio_rx, _p) = build_app();
    arm_first_track(&mut app);
    app.cur.pipc.pending_plugin_loads.insert(1, daw_gui::state::PendingLoad::undecided(1));
    app.handle_event(AppEvent::ToggleMidiRecording);
    app.handle_event(AppEvent::PlayToggle);
    assert!(app.cur.recording.requested);
    assert!(app.cur.transport.waits_to_record());
    drain(&mut audio_rx);
}

/// 描き始める (焼く / 書き出す / 解析する) と、engine はほかのタブの曲も止め、オーディオの録音を閉じる。録音中のタブの録音もそこで
/// 終える: 押したままの音は止まった所までの長さで残り、そのタブの再生は止めず、取り消しはそのタブに 1 段だけ積む。どの曲の録音を
/// 終えたかを、始めた文と終わりの文に出す。始められないなら、録音は続く。
#[test]
fn 描き始めると_ほかのタブの録音も終える() {
    use common::model::{AudioContent, AudioEvent, Clip, ClipContent, ClipKey, LaneRef};
    use common::protocol::{AudioEvent as Reply, ProjectKey};
    use daw_gui::app::FileDialogKind;
    use daw_gui::event_split::{SplitJoinEvent, SplitSurface};
    use daw_gui::event_tabs::TabEvent;

    /// タブ「歌」で拍 1 から鍵を押したまま拍 3 まで録り、2 拍のクリップのある別のタブへ移った所。`content` = そのクリップの中身。
    fn recording_elsewhere(dir: &std::path::Path, content: ClipContent) -> (AppData, UnboundedReceiver<AudioCommand>, ProjectKey, ClipKey) {
        let (mut app, mut audio_rx, _p) = build_app();
        app.cur.song_doc.file_path = Some(dir.join("歌.daw"));
        arm_first_track(&mut app);
        app.handle_event(AppEvent::ToggleMidiRecording);
        key_down(&mut app, 1.0, 64);
        tick(&mut app, true, true, samples_at_beat(3.0));
        let song_tab = app.pk();
        app.handle_event(AppEvent::Tab(TabEvent::New));
        app.cur.song_doc.file_path = Some(dir.join("伴奏.daw"));
        let clip = app.edit_song(|song| {
            let content_id = song.alloc_content(content, "音".into());
            let track_id = song.tracks[0].id;
            let clip_id = song.place_clip(track_id, Clip { length_beats: 2.0, content_id, ..Clip::default() }).unwrap();
            ClipKey { track_id, clip_id }
        });
        drain(&mut audio_rx);
        (app, audio_rx, song_tab, clip.expect("clip"))
    }
    fn audio() -> ClipContent {
        let event = AudioEvent { id: 1, event_length_beats: 2.0, ..AudioEvent::default() };
        ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 })
    }
    let bounce = |app: &mut AppData, clip| app.handle_event(AppEvent::BounceClipInPlace(clip));
    let dir = tempfile::tempdir().expect("tempdir");
    let wav = dir.path().join("out.wav");

    type Start<'a> = (&'a str, &'a str, &'a dyn Fn(&mut AppData, ClipKey));
    let starts: [Start; 4] = [
        ("Bounce", "焼き始めた", &bounce),
        ("Glue", "焼き始めた", &|app, clip| {
            app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 2.0, lanes: vec![LaneRef::Track(clip.track_id)] });
            app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips }));
        }),
        ("書き出し", "書き出しを始めた", &|app, _| {
            let (owner, kind) = (app.dialog_owner(), FileDialogKind::ExportWav { range: None });
            app.handle_event(AppEvent::FileDialogResult { owner, kind, paths: vec![wav.clone()] });
        }),
        ("解析", "解析を始めた", &|app, _| {
            app.handle_event(AppEvent::AnalyzeLoudness);
            app.handle_event(AppEvent::ConfirmExportRange);
        }),
    ];
    for (what, why, start) in starts {
        let (mut app, mut audio_rx, song_tab, clip) = recording_elsewhere(dir.path(), audio());
        let steps = app.cur.song_doc.history_current();
        start(&mut app, clip);
        let note = format!("({why}ので「歌」の録音を終えました)");
        assert!(app.cur.holds_offline_render(), "前提: {what} を始めた: {}", app.ui_ephemeral.status_message);
        assert!(app.ui_ephemeral.status_message.ends_with(&note), "{what}: {}", app.ui_ephemeral.status_message);
        assert_eq!(app.cur.song_doc.history_current(), steps, "{what}: 描く側の取り消しは増えない");
        let sent = drain(&mut audio_rx);
        assert!(sent.contains(&AudioCommand::StopRecording { project: song_tab }), "{what}: {sent:?}");
        assert!(!sent.contains(&AudioCommand::Stop { project: song_tab }), "{what}: 再生は止めない");

        // 終わりの文にも出る。
        match sent.into_iter().find(|m| matches!(m, AudioCommand::BounceClipFxOnline { .. })) {
            Some(AudioCommand::BounceClipFxOnline { path, source_track, source_clip, .. }) => {
                let error = Some("焼けない".to_string());
                app.handle_event(AppEvent::Audio(Reply::BounceClipFxComplete { project: app.pk(), path, source_track, source_clip, error, frames: 0 }));
            }
            _ if what == "解析" => app.handle_event(AppEvent::CancelLoudnessAnalysis),
            _ => app.handle_event(AppEvent::Audio(Reply::ExportWavComplete { project: app.pk(), error: None, cancelled: true })),
        }
        assert!(!app.cur.holds_offline_render(), "{what}");
        assert!(app.ui_ephemeral.status_message.ends_with(&note), "{what}: 終わりの文 {}", app.ui_ephemeral.status_message);
        app.handle_event(AppEvent::Tick { project: song_tab, samples: 0, beat: 0.0, preroll: 0, playing: true, recording_live: false });
        app.ui_ephemeral.status_message = "次の文".into();
        app.handle_event(AppEvent::Undo);
        assert!(!app.ui_ephemeral.status_message.contains(&note), "{what}: 知らせは 1 回だけ残る");

        app.handle_event(AppEvent::Tab(TabEvent::Switch(song_tab)));
        assert!(!app.cur.recording.requested, "{what}: Rec は消える");
        assert_eq!(takes(&app)[0].2, [(1.0, 2.0, 2.0)], "{what}: 止まった所までの長さ");
        app.handle_event(AppEvent::Undo);
        assert!(takes(&app).is_empty(), "{what}: 取り消しは 1 回");
    }

    // 焼いている間に録り直しても、名前も文も 1 回だけ。焼いているタブを閉じたら、中止の文に出る。
    let (mut app, _rx, song_tab, clip) = recording_elsewhere(dir.path(), audio());
    let second = app.edit_song(|song| {
        let content_id = song.alloc_content(audio(), "音".into());
        let track = common::model::Track { id: 50, ..Default::default() };
        song.tracks.push(track);
        song.place_clip(50, Clip { length_beats: 2.0, content_id, ..Clip::default() });
        50
    });
    let lanes = [Some(clip.track_id), second].into_iter().flatten().map(LaneRef::Track).collect();
    app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 2.0, lanes });
    app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips }));
    let bake_tab = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Switch(song_tab)));
    app.handle_event(AppEvent::ToggleMidiRecording);
    assert!(app.cur.recording.requested, "前提: 焼いている間に録り直した");
    let pending = app.tab(bake_tab).unwrap().pipc.pending_glue_bake.as_ref().expect("前提: 焼いている");
    let (path, source_track) = (pending.jobs[0].out_path.clone(), pending.jobs[0].track_id);
    app.handle_event(AppEvent::Audio(Reply::BounceClipFxComplete { project: bake_tab, path, source_track, source_clip: 0, error: None, frames: 1 }));
    assert!(!app.cur.recording.requested, "2 本目の焼き始めで終える");
    assert_eq!(app.ui_ephemeral.status_message, "Glue: 2 トラックを焼き込み中... (焼き始めたので録音を終えました)", "見えている曲なので名前は省く");

    let (mut app, _rx, _, clip) = recording_elsewhere(dir.path(), audio());
    bounce(&mut app, clip);
    app.ui_ephemeral.status_message = "ほかの操作の文".into();
    app.cur.song_doc.mark_saved();
    let bake_tab = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Close(bake_tab)));
    assert_eq!(app.ui_ephemeral.status_message, "Bounce を中止しました (焼き始めたので録音を終えました)");

    // 始められないなら、録音は続く。
    type Refused<'a> = (&'a str, ClipContent, &'a dyn Fn(&mut AppData, ClipKey));
    let refused: [Refused; 2] = [
        ("字幕の Bounce", ClipContent::Text(Default::default()), &bounce),
        ("置き場の無い Bounce", audio(), &|app, clip| {
            app.cur.song_doc.file_path = None;
            app.handle_event(AppEvent::BounceClipInPlace(clip));
        }),
    ];
    for (what, content, start) in refused {
        let (mut app, _rx, song_tab, clip) = recording_elsewhere(dir.path(), content);
        start(&mut app, clip);
        assert!(!app.cur.holds_offline_render(), "前提: {what} は断る");
        assert!(app.tab(song_tab).unwrap().recording.requested, "{what}: 録音は続く");
        assert!(!app.ui_ephemeral.status_message.contains("録音を終えました"), "{what}");
    }
}

/// engine が走り出したと知らせる前に焼き始めても、その後の再生で弾いた音をステップ入力に回さない。止めた後は、いつもどおりステップ
/// 入力になる。音の読み込み待ちでまだ始まっていない録音は、再生ごとやめる (録音なしの再生だけが後から走り出さない)。
#[test]
fn 走り出す前に焼き始めても_弾いた音をステップ入力に回さない() {
    use common::model::{AudioContent, AudioEvent, Clip, ClipContent, ClipKey};
    use common::protocol::AudioEvent as Reply;

    for waiting in [true, false] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut app, mut audio_rx, _p) = build_app();
        app.cur.song_doc.file_path = Some(dir.path().join("proj.daw"));
        let track_id = arm_first_track(&mut app);
        let clips = app.edit_song(|song| {
            let event = AudioEvent { id: 1, event_length_beats: 2.0, ..AudioEvent::default() };
            let audio = ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 });
            [audio, ClipContent::Midi(Default::default())].map(|content| {
                let content_id = song.alloc_content(content, "音".into());
                let start_beat = f64::from(content_id) * 8.0;
                let clip_id = song.place_clip(track_id, Clip { start_beat, length_beats: 2.0, content_id, ..Clip::default() }).unwrap();
                ClipKey { track_id, clip_id }
            })
        });
        let [audio, midi] = clips.expect("clips");
        app.cur.recording.step_input = true;
        app.handle_event(AppEvent::SetClipSelection(vec![midi]));
        let staging = waiting.then(|| std::sync::Arc::new(std::sync::Mutex::new(daw_gui::app_types::AssetDecodeStaging { audio_remaining: 1, ..Default::default() })));
        app.cur.media.asset_decode = staging;
        app.handle_event(AppEvent::ToggleMidiRecording);
        assert_eq!((app.cur.recording.requested, app.cur.transport.pending_play.is_some()), (true, waiting), "前提");
        app.handle_event(AppEvent::BounceClipInPlace(audio));
        let sent = drain(&mut audio_rx);
        let Some(AudioCommand::BounceClipFxOnline { path, source_track, source_clip, .. }) =
            sent.into_iter().find(|m| matches!(m, AudioCommand::BounceClipFxOnline { .. }))
        else {
            panic!("焼けない: {}", app.ui_ephemeral.status_message);
        };
        tick(&mut app, false, false, 0);
        let error = Some("焼けない".to_string());
        app.handle_event(AppEvent::Audio(Reply::BounceClipFxComplete { project: app.pk(), path, source_track, source_clip, error, frames: 0 }));
        drain(&mut audio_rx);
        app.cur.media.asset_decode = None;
        tick(&mut app, false, false, 0);
        assert!(!drain(&mut audio_rx).iter().any(|m| matches!(m, AudioCommand::Play { .. })), "読み込みが済んでも走り出さない");
        assert!(app.ui_ephemeral.status_message.contains("録音を終えました"), "{}", app.ui_ephemeral.status_message);
        if waiting {
            continue;
        }

        let play_note = |app: &mut AppData| {
            app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 64, velocity: 100 });
            app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 64 });
            let song = app.cur.song_doc.song();
            song.clip_notes(song.clip_by_key(midi).unwrap()).len()
        };
        tick(&mut app, true, false, 0);
        assert_eq!(play_note(&mut app), 0, "再生の間");
        app.handle_event(AppEvent::Stop);
        tick(&mut app, false, false, 0);
        assert_eq!(play_note(&mut app), 1, "止めた後");
    }
}

/// 録音ボタンもステップ入力のスイッチも入れずに弾いた音は、録音待機のトラックで鳴るだけで、止まっていても再生中でも曲を変えない。
/// スイッチを入れたら、止まっている間だけ書く。MIDI デバイスも仮想鍵盤も同じ。
#[test]
fn 弾いただけでは曲を変えず_ステップ入力は入れて止まっている間だけ書く() {
    use common::model::{Clip, ClipContent, ClipKey};
    use daw_gui::event_virtual_keyboard::VirtualKeyboardEvent;

    type Play = fn(bool) -> AppEvent;
    let inputs: [(&str, Play); 2] = [
        ("MIDI デバイス", |on| match on {
            true => AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 64, velocity: 100 },
            false => AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 64 },
        }),
        ("仮想鍵盤", |on| AppEvent::VirtualKeyboard(VirtualKeyboardEvent::MousePitch(on.then_some(64)))),
    ];
    for (name, play) in inputs {
        let (mut app, mut audio_rx, _p) = build_app();
        let track_id = arm_first_track(&mut app);
        let clip = app.edit_song(|song| {
            let content_id = song.alloc_content(ClipContent::Midi(Default::default()), "空".into());
            let clip_id = song.place_clip(track_id, Clip { length_beats: 4.0, content_id, ..Clip::default() }).unwrap();
            ClipKey { track_id, clip_id }
        });
        app.handle_event(AppEvent::SetClipSelection(vec![clip.expect("clip")]));
        let mut played = |app: &mut AppData| {
            drain(&mut audio_rx);
            let before = app.cur.song_doc.edit_epoch();
            app.handle_event(play(true));
            app.handle_event(play(false));
            let rang = drain(&mut audio_rx).iter().any(|m| matches!(m, AudioCommand::PreviewNoteOn { .. }));
            assert!(rang, "{name}: いつでも鳴る");
            app.cur.song_doc.edit_epoch() != before
        };
        assert!(!played(&mut app), "{name}: 切・停止中");
        tick(&mut app, true, false, 0);
        assert!(!played(&mut app), "{name}: 切・再生中");
        app.handle_event(AppEvent::ToggleStepInput);
        assert!(!played(&mut app), "{name}: 入・再生中");
        tick(&mut app, false, false, 0);
        assert!(played(&mut app), "{name}: 入・停止中");
        app.handle_event(AppEvent::ToggleMidiRecording);
        assert!(app.cur.recording.requested && !app.cur.recording.live, "前提: 録音の始まりを待っている");
        assert!(!played(&mut app), "{name}: 入・録音待ち");
        app.handle_event(AppEvent::Stop);
        app.handle_event(AppEvent::ToggleStepInput);
        assert!(!played(&mut app), "{name}: 切に戻した");
        app.handle_event(AppEvent::ToggleStepInput);
        app.handle_event(AppEvent::New);
        assert!(!app.cur.recording.step_input, "新しいタブは切から");
    }
}

/// トラックの行を録るかを伝える command の (トラック, どう録るか)。
fn row_recordings(sent: &[AudioCommand]) -> Vec<(u32, RowRecording)> {
    let of = |c: &AudioCommand| match c {
        AudioCommand::SetRowRecording { track_id, recording, .. } => Some((*track_id, *recording)),
        _ => None,
    };
    sent.iter().filter_map(of).collect()
}

/// 録るトラックだけが、録音の始まりでアレンジへ返る。count-in の間は `Song` もそのままで、明けたのを見てから書く。止めても戻らない。
/// 編集ではないので、undo にも `*` にも入らない。
#[test]
fn 録るトラックは録音の始まりでアレンジへ返る() {
    use common::model::{RowPlayback, Track};
    for bars in [0, 1] {
        let (mut app, mut audio_rx, _p) = build_app();
        app.edit_song(|song| {
            let id = song.alloc_track_id();
            song.tracks.push(Track { id, ..Track::default() });
            song.tracks.iter_mut().for_each(|t| t.launcher = RowPlayback::LauncherStopped);
        });
        let armed = arm_first_track(&mut app);
        app.handle_event(AppEvent::SetCountInBars(bars));
        let rows = |app: &AppData| -> Vec<bool> {
            app.cur.song_doc.song().tracks.iter().map(|t| t.launcher == RowPlayback::Arranger).collect()
        };
        let mut want = vec![false; app.cur.song_doc.song().tracks.len()];
        let _ = drain(&mut audio_rx);

        app.handle_event(AppEvent::ToggleMidiRecording);

        let sent = drain(&mut audio_rx);
        assert_eq!(row_recordings(&sent), [(armed, RowRecording::Return)], "{bars} 小節");
        // 再生していない間に届いた「返す」は engine が捨てるので、`Play` と同じ括りに入っている。
        let at = |f: fn(&AudioCommand) -> bool| sent.iter().position(f).unwrap();
        let begin = at(|c| matches!(c, AudioCommand::BeginAtomic { .. }));
        let back = at(|c| matches!(c, AudioCommand::SetRowRecording { .. }));
        let play = at(|c| matches!(c, AudioCommand::Play { .. }));
        let end = at(|c| matches!(c, AudioCommand::EndAtomic { .. }));
        assert!(begin < back && back < play && play < end, "{sent:?}");
        if bars > 0 {
            tick(&mut app, true, false, 0);
            assert_eq!(rows(&app), want, "count-in の間に変わった");
        }
        tick(&mut app, true, true, 1_000);
        want[0] = true;
        assert_eq!(rows(&app), want, "{bars} 小節: 録音が始まった");
        app.handle_event(AppEvent::Stop);
        tick(&mut app, false, false, 2_000);
        assert_eq!(rows(&app), want, "{bars} 小節: 止めた後");
    }
}

/// count-in を取り消したら、返さない。
#[test]
fn count_in_で止めたら受け持ちは変わらない() {
    use common::model::RowPlayback;
    let (mut app, _audio_rx, _p) = build_app();
    app.edit_song(|song| song.tracks[0].launcher = RowPlayback::LauncherStopped);
    arm_first_track(&mut app);
    app.handle_event(AppEvent::SetCountInBars(1));
    app.handle_event(AppEvent::ToggleMidiRecording);
    tick(&mut app, true, false, 0);
    app.handle_event(AppEvent::Stop);
    tick(&mut app, false, false, 0);
    assert_eq!(app.cur.song_doc.song().tracks[0].launcher, RowPlayback::LauncherStopped);
    assert!(app.cur.recording.recorded_rows.is_empty());
}

/// count-in の間に撃ったセルと、録音中に撃ったセルは、自動で返すのより優先する。
#[test]
fn 録音の始まりを待つ間に撃ったセルは鳴らしたままにする() {
    use common::model::{Clip, ClipContent, LaunchSettings, MidiContent, RowPlayback, SessionClip};
    use daw_gui::event_launcher::{LauncherCellKey, LauncherEvent};
    let (mut app, mut audio_rx, _p) = build_app();
    let track_id = arm_first_track(&mut app);
    let scene_id = app
        .edit_song(|song| {
            let scene_id = song.push_scene();
            let content_id = song.alloc_content(ClipContent::Midi(MidiContent::default()), String::new());
            let clip = Clip { id: 77, length_beats: 4.0, content_id, ..Clip::default() };
            song.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
            song.tracks[0].launcher = RowPlayback::LauncherStopped;
            scene_id
        })
        .unwrap();
    assert!(scene_id > 0);
    app.handle_event(AppEvent::SetCountInBars(1));
    app.handle_event(AppEvent::ToggleMidiRecording);
    tick(&mut app, true, false, 0);
    let _ = drain(&mut audio_rx);
    let cell = LauncherCellKey::Track(common::model::ClipKey { track_id, clip_id: 77 });
    let fire = AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false });
    let playing = RowPlayback::Launcher { clip_id: 77 };
    app.handle_event(fire.clone());
    let sent = drain(&mut audio_rx);
    assert_eq!(row_recordings(&sent), [(track_id, RowRecording::Stay)]);
    tick(&mut app, true, true, 1_000);
    assert_eq!(app.cur.song_doc.song().tracks[0].launcher, playing, "count-in の間に撃った");
    tick(&mut app, true, true, 2_000);
    assert!(app.cur.recording.requested, "録音は続く");
    assert_eq!(app.cur.song_doc.song().tracks[0].launcher, playing);
}

/// 読み込み待ちで録音を預かっている間に撃ったセルも、録音の始まりでアレンジへ返さない。撃っていない行は返す。
#[test]
fn 読み込み待ちの間に撃ったセルも鳴らしたままにする() {
    use common::model::{Clip, ClipContent, LaunchSettings, MidiContent, RowPlayback, SessionClip, Track};
    use daw_gui::event_launcher::LauncherEvent;
    let (mut app, mut audio_rx, _p) = build_app();
    let fired = arm_first_track(&mut app);
    let (scene_id, other) = app
        .edit_song(|song| {
            let scene_id = song.push_scene();
            let content_id = song.alloc_content(ClipContent::Midi(MidiContent::default()), String::new());
            let clip = Clip { id: 77, length_beats: 4.0, content_id, ..Clip::default() };
            song.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
            let other = song.alloc_track_id();
            song.tracks.push(Track { id: other, armed: true, ..Track::default() });
            (scene_id, other)
        })
        .unwrap();
    app.cur.pipc.pending_plugin_loads.insert(1, daw_gui::state::PendingLoad::undecided(1));
    app.handle_event(AppEvent::ToggleMidiRecording);
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchScene { scene_id, pressed: true, immediate: false }));
    drain(&mut audio_rx);
    app.cur.pipc.pending_plugin_loads.clear();
    tick(&mut app, false, false, 0);
    let sent = drain(&mut audio_rx);
    assert!(sent.iter().any(|m| matches!(m, AudioCommand::StartRecording { .. })), "前提: 録音が始まる: {sent:?}");
    assert_eq!(row_recordings(&sent), [(fired, RowRecording::Stay), (other, RowRecording::Return)]);
    tick(&mut app, true, true, 1_000);
    let rows: Vec<_> = app.cur.song_doc.song().tracks.iter().filter(|t| t.armed).map(|t| t.launcher).collect();
    assert_eq!(rows, [RowPlayback::Launcher { clip_id: 77 }, RowPlayback::Arranger]);
}

/// 録音の始まりを待つ間に撃ったセルを、始まる前に止めたら、行は録音の始まりでアレンジへ返る (録ったクリップが鳴る)。
#[test]
fn 待つ間に撃ってから止めた行は録音の始まりで返す() {
    use common::model::{Clip, ClipContent, LaunchSettings, MidiContent, RowPlayback, SessionClip};
    use daw_gui::event_launcher::{LauncherCellKey, LauncherEvent, LauncherRow};
    for loading in [true, false] {
        let (mut app, mut audio_rx, _p) = build_app();
        let track_id = arm_first_track(&mut app);
        app.edit_song(|song| {
            let scene_id = song.push_scene();
            let content_id = song.alloc_content(ClipContent::Midi(MidiContent::default()), String::new());
            let clip = Clip { id: 77, length_beats: 4.0, content_id, ..Clip::default() };
            song.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
        });
        app.handle_event(AppEvent::SetCountInBars(1));
        if loading {
            app.cur.pipc.pending_plugin_loads.insert(1, daw_gui::state::PendingLoad::undecided(1));
        }
        app.handle_event(AppEvent::ToggleMidiRecording);
        if !loading {
            tick(&mut app, true, false, 0);
        }
        drain(&mut audio_rx);
        let cell = LauncherCellKey::Track(common::model::ClipKey { track_id, clip_id: 77 });
        app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
        app.handle_event(AppEvent::Launcher(LauncherEvent::StopRow { row: LauncherRow::Track(track_id), immediate: false }));
        app.cur.pipc.pending_plugin_loads.clear();
        tick(&mut app, !loading, false, 0);
        let sent = row_recordings(&drain(&mut audio_rx));
        assert_eq!(sent.last(), Some(&(track_id, RowRecording::Return)), "読み込み待ち {loading}: {sent:?}");
        tick(&mut app, true, true, 1_000);
        assert_eq!(app.cur.song_doc.song().tracks[0].launcher, RowPlayback::Arranger, "読み込み待ち {loading}");
    }
}

/// カウントインの間はどのセルもまだ鳴っていないので、前の再生で鳴っていた Toggle のセルを撃っても「もう一度押した」にならない。
#[test]
fn カウントインの間に撃った_toggle_のセルは鳴らす() {
    use common::model::{Clip, ClipContent, LaunchMode, LaunchSettings, MidiContent, RowPlayback, SessionClip};
    use daw_gui::event_launcher::{LauncherCellKey, LauncherEvent};
    let (mut app, _audio_rx, _p) = build_app();
    let track_id = arm_first_track(&mut app);
    let playing = RowPlayback::Launcher { clip_id: 77 };
    app.edit_song(|song| {
        let scene_id = song.push_scene();
        let content_id = song.alloc_content(ClipContent::Midi(MidiContent::default()), String::new());
        let clip = Clip { id: 77, length_beats: 4.0, content_id, ..Clip::default() };
        let launch = LaunchSettings { mode: LaunchMode::Toggle, ..LaunchSettings::default() };
        song.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch });
        song.tracks[0].launcher = playing;
    });
    app.handle_event(AppEvent::SetCountInBars(1));
    app.handle_event(AppEvent::ToggleMidiRecording);
    tick(&mut app, true, false, 0);
    let fire = |app: &mut AppData, preroll: u64| {
        app.cur.transport.preroll_remaining = preroll;
        let cell = LauncherCellKey::Track(common::model::ClipKey { track_id, clip_id: 77 });
        app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
        app.cur.song_doc.song().tracks[0].launcher
    };
    assert_eq!(fire(&mut app, 24_000), playing);
    assert_eq!(fire(&mut app, 0), RowPlayback::LauncherStopped, "鳴っていれば止まる");
}

/// カウントインの間の待機の入り切りは、録音の始まりに返す行に効く。録音中に待機を入れたトラックは、その時点で返る。待機を外しても、
/// 返った行はそのまま。
#[test]
fn 録音待機の入り切りは返す行に効く() {
    use common::model::{RowPlayback, Track};
    let (mut app, mut audio_rx, _p) = build_app();
    let ids = app
        .edit_song(|song| {
            for _ in 0..2 {
                let id = song.alloc_track_id();
                song.tracks.push(Track { id, ..Track::default() });
            }
            song.tracks.iter_mut().for_each(|t| t.launcher = RowPlayback::LauncherStopped);
            song.tracks.iter().map(|t| t.id).collect::<Vec<_>>()
        })
        .unwrap();
    let [a, b, late] = ids[..3] else { panic!("3 本") };
    arm_first_track(&mut app);
    app.handle_event(AppEvent::SetCountInBars(1));
    app.handle_event(AppEvent::ToggleMidiRecording);
    let returned = |app: &AppData| -> Vec<bool> {
        ids.iter().map(|&id| app.cur.song_doc.song().track_by_id(id).unwrap().launcher == RowPlayback::Arranger).collect()
    };
    let mut step = |app: &mut AppData, toggled: &[u32], live: bool| {
        let _ = drain(&mut audio_rx);
        toggled.iter().for_each(|&id| app.handle_event(AppEvent::ToggleTrackArmed(id)));
        tick(app, true, live, if live { 1_000 } else { 0 });
        row_recordings(&drain(&mut audio_rx))
    };
    assert_eq!(step(&mut app, &[], false), [], "変わらなければ送らない");
    assert_eq!(step(&mut app, &[a, b], false), [(a, RowRecording::Off), (b, RowRecording::Return)], "count-in の間");
    assert_eq!(returned(&app)[..3], [false; 3], "まだ返さない");
    assert_eq!(step(&mut app, &[], true), []);
    assert_eq!(returned(&app)[..3], [false, true, false], "録音の始まり");
    assert_eq!(step(&mut app, &[late], true), [(late, RowRecording::Return)], "録音中");
    assert_eq!(returned(&app)[..3], [false, true, true]);
    assert_eq!(step(&mut app, &[late], true), [(late, RowRecording::Off)]);
    assert_eq!(returned(&app)[..3], [false, true, true], "外しても戻らない");
    let _ = drain(&mut audio_rx);
    app.handle_event(AppEvent::ToggleMidiRecording);
    assert_eq!(row_recordings(&drain(&mut audio_rx)), [(b, RowRecording::Off)], "録音を閉じた");
}
