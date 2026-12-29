//! 立ち上がりを探す編集 (Slice への切り替え・Slice の逆再生・Auto-Warp) は、聞こえている音の立ち上がりを使う。

use std::sync::Arc;

use common::audio_render::{TempoMap, event_wave_spans, source_frame_at_beat};
use common::model::{
    AudioContent, AudioEvent, AudioSource, AudioSourcePath, AutomationClip, AutomationContent, AutomationCurve,
    AutomationLane, AutomationPoint, AutomationTarget, Clip, ClipContent, ClipKey, StretchMode,
};
use daw_gui::app::{AppData, AppEvent};
use daw_gui::audio_source_cache::AudioSourceBuffer;
use daw_gui::event::DiscreteClipEdit;

use super::support::build_app;

const SR: u32 = 48_000;
const FRAMES: u64 = 192_000;
const CLIP: ClipKey = ClipKey { track_id: 1, clip_id: 1 };

/// 拍 0 から 8 拍の Raw のクリップ 1 つ。素材 (4 秒) は `bursts` (始まり, 終わり) の間だけ鳴る。`tempo` は (拍, BPM) を直線でつなぐ。
fn app(bursts: &[(u64, u64)], tempo: &[(f64, f64)]) -> AppData {
    let (mut app, _audio, _plugin, _d) = build_app();
    #[allow(clippy::cast_precision_loss)]
    let wave = (0..FRAMES)
        .map(|i| if bursts.iter().any(|&(a, b)| (a..b).contains(&i)) { (i as f32 * 0.3).sin() } else { 0.0 })
        .collect();
    let lod = daw_ui_core::WaveformLod::default();
    let source = AudioSourceBuffer { origin: "x".into(), sample_rate: SR, channels: 1, frames: FRAMES, samples: vec![wave], lod };
    app.cur.media.audio_source_cache.insert(1, Arc::new(source));
    app.edit_song(|song| {
        song.bpm = 120.0;
        let path = AudioSourcePath::Absolute("/onsets/a.wav".into());
        let source = AudioSource { path, sample_rate: SR, channels: 1, frames: FRAMES, original_bpm: None, root_key: None };
        song.media.audio_sources.insert(1, source);
        let event = AudioEvent { id: 1, source_id: 1, event_length_beats: 8.0, source_end_frames: FRAMES, stretch_mode: StretchMode::Raw, ..AudioEvent::default() };
        let content_id = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), String::new());
        song.tracks[0].clips = vec![Clip { id: 1, length_beats: 8.0, content_id, ..Clip::default() }];
        song.tracks[0].next_clip_id = 100;
        if !tempo.is_empty() {
            let point = |(id, &(time_beat, value)): (u32, &(f64, f64))| AutomationPoint { id, time_beat, value, curve: AutomationCurve::Linear };
            let points = (1..).zip(tempo).map(point).collect();
            let content_id = song.alloc_content(ClipContent::Automation(AutomationContent { points, next_point_id: 100 }), String::new());
            let mut lane = AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) };
            lane.clips.push(AutomationClip { id: 1, length_beats: 64.0, content_id, ..AutomationClip::default() });
            song.song_lanes.push(lane);
        }
    });
    app
}

fn event(app: &AppData) -> AudioEvent {
    let song = app.cur.song_doc.song();
    song.clip_contents[&song.clip_by_key(CLIP).expect("クリップ").content_id].audio_events().expect("audio")[0].clone()
}

fn set_mode(app: &mut AppData, mode: StretchMode) {
    app.handle_event(AppEvent::BroadcastDiscreteClipEdit { targets: vec![CLIP], edit: DiscreteClipEdit::StretchMode(mode) });
}

/// 切れ目 (先頭を除く) の素材の位置が `want` と、検出の刻み (約 5 ms) の範囲で合うか。
fn assert_cuts(what: &str, e: &AudioEvent, want: &[u64]) {
    let frame = |&o: &u64| if e.reversed { e.source_end_frames - 1 - o } else { e.source_start_frames + o };
    let got: Vec<u64> = e.onsets.iter().filter(|&&o| o > 0).map(frame).collect();
    assert!(got.len() == want.len() && got.iter().zip(want).all(|(&g, &w)| g.abs_diff(w) < 500), "{what}: {got:?} / {want:?}");
}

#[test]
fn slice_の切れ目は_聞こえている向きの立ち上がりに来る() {
    let bursts = [(20_000, 32_000), (70_000, 90_000), (150_000, 160_000)];
    let (starts, ends_reversed) = ([20_000, 70_000, 150_000], [160_000, 90_000, 32_000]);

    let mut reversed_first = app(&bursts, &[]);
    reversed_first.handle_event(AppEvent::ToggleClipReversed(CLIP));
    set_mode(&mut reversed_first, StretchMode::Slice);
    assert_cuts("逆再生してから Slice", &event(&reversed_first), &ends_reversed);

    let mut app = app(&bursts, &[]);
    set_mode(&mut app, StretchMode::Slice);
    assert_cuts("Slice", &event(&app), &starts);
    app.handle_event(AppEvent::ToggleClipReversed(CLIP));
    assert_cuts("Slice を逆再生", &event(&app), &ends_reversed);
    app.handle_event(AppEvent::Undo);
    assert_cuts("戻した", &event(&app), &starts);
    assert!(!event(&app).reversed, "1 回の Undo で両方戻る");
    app.handle_event(AppEvent::Redo);
    app.handle_event(AppEvent::ToggleClipReversed(CLIP));
    assert_cuts("もう一度逆再生", &event(&app), &starts);
}

/// `frame` の音が鳴る拍。
fn beat_of(app: &AppData, frame: u64) -> f64 {
    let song = app.cur.song_doc.song();
    let (clip, e) = (song.clip_by_key(CLIP).expect("クリップ"), event(app));
    let mut spans = Vec::new();
    event_wave_spans(&e, SR, &TempoMap::from_song(song), clip.start_beat, clip.raw_anchor(&e), &mut spans);
    #[allow(clippy::cast_precision_loss)]
    let far = |beat: f64| source_frame_at_beat(&spans, beat).map_or(f64::INFINITY, |f| (f - frame as f64).abs());
    (0..8_000).map(|i| f64::from(i) / 1_000.0).min_by(|a, b| far(*a).total_cmp(&far(*b))).expect("拍")
}

#[test]
fn auto_warp_は_いま鳴っている拍から寄せる() {
    // テンポカーブの上で録った、拍 1・3・5 ちょうどの音。
    let tempo = [(0.0, 90.0), (8.0, 180.0)];
    let at = {
        let app = app(&[], &tempo);
        let map = TempoMap::from_song(app.cur.song_doc.song());
        [1.0, 3.0, 5.0].map(|beat| (beat, (map.seconds_between(0.0, beat) * f64::from(SR)).round() as u64))
    };
    let mut on_curve = app(&at.map(|(_, f)| (f, f + 6_000)), &tempo);
    on_curve.handle_event(AppEvent::SelectClip { target: CLIP, additive: false });
    on_curve.handle_event(AppEvent::OpenAudioEditor(CLIP));
    on_curve.handle_event(AppEvent::AutoWarpSelectedClip);
    assert_eq!(event(&on_curve).stretch_mode, StretchMode::Stretch, "前提: 掛かった");
    for (beat, frame) in at {
        let got = beat_of(&on_curve, frame);
        assert!((got - beat).abs() < 0.03, "拍 {beat} の音が {got} へ動いた");
    }

    // 逆再生は、聞こえている立ち上がり (音の終わり) を格子へ寄せる。拍 1.05 と 3.95 で鳴る 2 つ。
    let ends = [FRAMES - 1 - 25_200, FRAMES - 1 - 94_800];
    let mut reversed = app(&ends.map(|f| (f - 9_000, f)), &[]);
    reversed.handle_event(AppEvent::ToggleClipReversed(CLIP));
    reversed.handle_event(AppEvent::SelectClip { target: CLIP, additive: false });
    reversed.handle_event(AppEvent::OpenAudioEditor(CLIP));
    reversed.handle_event(AppEvent::AutoWarpSelectedClip);
    for (frame, beat) in ends.into_iter().zip([1.0, 4.0]) {
        let got = beat_of(&reversed, frame);
        assert!((got - beat).abs() < 0.03, "拍 {beat} へ寄るはずの音が {got}");
    }
}
