//! テンポに付いて来るクリップ (Stretch) は、元のテンポで鳴っている間は音に手を加えない: Raw と 1 サンプルも違わない。テンポが
//! 元から外れる・戻る所は、途切れずにつながる。

use super::split_fidelity_tests::{ENGINE_SR, ORIGIN, Player, Scene, render};
use super::*;
use common::model::{AudioEvent, AutomationCurve, AutomationPoint, BeatMarker};

/// 1 周がきりのよいサンプル数にならない正弦波 (2 つの channel で高さが違う)。
fn tone(sample_rate: u32, secs: u32) -> Arc<AudioSourceBuffer> {
    let frames = u64::from(sample_rate * secs);
    let plane = |hz: f64| (0..frames).map(|i| (std::f64::consts::TAU * hz * i as f64 / f64::from(sample_rate)).sin() as f32 * 0.5).collect();
    Arc::new(AudioSourceBuffer { origin: ORIGIN.into(), sample_rate, channels: 2, frames, samples: vec![plane(311.3), plane(457.7)] })
}

/// `src` の全体を、120 BPM の曲に元の長さで置いた event。
fn whole(src: &AudioSourceBuffer, mode: StretchMode) -> AudioEvent {
    let beats = src.frames as f64 / f64::from(src.sample_rate) * 2.0;
    AudioEvent { source_end_frames: src.frames, event_length_beats: beats, stretch_mode: mode, ..AudioEvent::default() }
}

/// 曲のテンポを、点を結ぶカーブにする (曲には坂が 1 本ある)。
fn set_tempo(song: &mut Song, points: &[(f64, f64, AutomationCurve)]) {
    for content in song.clip_contents.values_mut() {
        if let ClipContent::Automation(a) = content {
            a.points = points.iter().zip(1..).map(|(&(time_beat, value, curve), id)| AutomationPoint { id, time_beat, value, curve }).collect();
        }
    }
}

fn event_of(song: &mut Song) -> &mut AudioEvent {
    let content_id = song.tracks[0].clips[0].content_id;
    let Some(ClipContent::Audio(a)) = song.clip_contents.get_mut(&content_id) else { panic!("audio") };
    &mut a.events[0]
}

/// 拍 `from` から鳴らした音。
fn play_from(song: &Song, src: &Arc<AudioSourceBuffer>, from: f64, blocks: usize) -> Vec<f32> {
    let mut player = Player::new(song, src);
    player.edit_and_seek(song, src, from, common::tempo_map::TempoMap::from_song(song).beat_to_samples(from, ENGINE_SR));
    (0..blocks).flat_map(|_| player.next(song, 512, 0, None)).collect()
}

#[test]
fn 元のテンポで鳴る間は_raw_と_1_サンプルも違わない() {
    for sample_rate in [ENGINE_SR, 44_100] {
        let src = tone(sample_rate, 4);
        for (reversed, after_split) in [(false, false), (true, false), (false, true)] {
            let song = |mode| {
                let mut song = Scene::new(AudioEvent { reversed, ..whole(&src, mode) }, Arc::clone(&src)).song();
                if after_split {
                    song.split_clip(super::split_fidelity_tests::CLIP, &[1.37, 4.0]);
                }
                song
            };
            let (raw, stretch) = (song(StretchMode::Raw), song(StretchMode::Stretch));
            for from in [0.0, 2.3] {
                assert!(
                    play_from(&raw, &src, from, 200) == play_from(&stretch, &src, from, 200),
                    "{sample_rate} Hz 逆 {reversed} 分割 {after_split} 拍 {from} から"
                );
            }
        }
    }
}

/// テンポのカーブの上で録った音 (拍の印付き) も、カーブがそのままなら、頭からでも途中からでも Raw と同じ。カーブを変えれば、
/// 印の拍に付いて行く。
#[test]
fn テンポのカーブの上で録った音は_そのままなら_raw_と違わない() {
    use AutomationCurve::{Hold, Linear};
    let src = tone(ENGINE_SR, 6);
    let curve = [(0.0, 90.0, Linear), (4.0, 150.0, Linear), (6.3, 150.0, Linear), (6.3, 100.0, Hold), (16.0, 100.0, Linear)];
    let mut raw = Scene { tempo: Some((90.0, 150.0)), ..Scene::new(whole(&src, StretchMode::Raw), Arc::clone(&src)) }.song();
    set_tempo(&mut raw, &curve);
    let span = raw.natural_span(Some(0.0), ENGINE_SR, 0, src.frames);
    assert!(span.markers.len() >= 3, "前提: カーブの上なので印が付く");
    let clip = &mut raw.tracks[0].clips[0];
    clip.length_beats = span.length_beats;
    event_of(&mut raw).event_length_beats = span.length_beats;
    let mut stretch = raw.clone();
    let event = event_of(&mut stretch);
    (event.stretch_mode, event.beat_markers) = (StretchMode::Stretch, span.markers.clone());
    for from in [0.0, 3.1, 7.0] {
        assert!(play_from(&raw, &src, from, 300) == play_from(&stretch, &src, from, 300), "拍 {from} から");
    }
    let blocks = 100;
    set_tempo(&mut stretch, &[(0.0, 100.0, Linear), (16.0, 100.0, Linear)]);
    set_tempo(&mut raw, &[(0.0, 100.0, Linear), (16.0, 100.0, Linear)]);
    assert!(play_from(&raw, &src, 0.0, blocks) != play_from(&stretch, &src, 0.0, blocks), "カーブを変えれば伸び縮みする");
}

/// カーブの上で録った音を鳴らしたままカーブを変えると、エンジンへ替わる間の素通しも、いま鳴っている素材から続く。
#[test]
fn 鳴らしたままカーブを変えても_続きの素材から替わる() {
    use AutomationCurve::Linear;
    // 左 = 素材の位置、右 = 1。
    let frames = u64::from(ENGINE_SR) * 6;
    let plane = (0..frames).map(|i| i as f32 / frames as f32).collect();
    let samples = vec![plane, vec![1.0; frames as usize]];
    let src = Arc::new(AudioSourceBuffer { origin: ORIGIN.into(), sample_rate: ENGINE_SR, channels: 2, frames, samples });
    let mut song = Scene { tempo: Some((90.0, 150.0)), ..Scene::new(whole(&src, StretchMode::Raw), Arc::clone(&src)) }.song();
    set_tempo(&mut song, &[(0.0, 90.0, Linear), (8.0, 150.0, Linear)]);
    let span = song.natural_span(Some(0.0), ENGINE_SR, 0, src.frames);
    song.tracks[0].clips[0].length_beats = span.length_beats;
    let event = event_of(&mut song);
    (event.stretch_mode, event.beat_markers, event.event_length_beats) = (StretchMode::Stretch, span.markers, span.length_beats);
    let mut edited = song.clone();
    set_tempo(&mut edited, &[(0.0, 90.0, Linear), (8.0, 120.0, Linear)]);
    let mut player = Player::new(&song, &src);
    (0..200).for_each(|_| drop(player.next(&song, 512, 0, None)));
    player.edit(&edited, &src);
    let out = player.next(&edited, 512, 0, None);
    let at = f64::from(out[0] / out[1]) * frames as f64;
    assert!((at - 200.0 * 512.0).abs() < 100.0, "替わり始めに {at} を鳴らした (続きは {})", 200 * 512);
}

/// ゆるい坂の上で録った短い音は、直線とほとんど変わらないので印が付かない。それでも、テンポがそのままなら Raw と同じ。
#[test]
fn ゆるい坂の上で録った印の無い音も_raw_と違わない() {
    use AutomationCurve::Linear;
    let src = tone(ENGINE_SR, 1);
    let mut raw = Scene { tempo: Some((120.0, 124.0)), ..Scene::new(whole(&src, StretchMode::Raw), Arc::clone(&src)) }.song();
    set_tempo(&mut raw, &[(0.0, 120.0, Linear), (64.0, 124.0, Linear)]);
    let clip = &mut raw.tracks[0].clips[0];
    clip.start_beat = 8.0;
    let span = raw.natural_span(Some(8.0), ENGINE_SR, 0, src.frames);
    assert!(span.markers.is_empty() && span.stretch_mode == StretchMode::Stretch, "前提: 印は付かない {span:?}");
    raw.tracks[0].clips[0].length_beats = span.length_beats;
    event_of(&mut raw).event_length_beats = span.length_beats;
    let mut stretch = raw.clone();
    event_of(&mut stretch).stretch_mode = StretchMode::Stretch;
    for from in [8.0, 9.2] {
        assert!(play_from(&raw, &src, from, 60) == play_from(&stretch, &src, from, 60), "拍 {from} から");
    }
}

/// 正弦波なので、隣のサンプルとの差には上限がある。それを大きく越える差は、途切れか跳び。
fn assert_no_click(what: &str, out: &[f32]) {
    let steepest = 0.5 * (std::f64::consts::TAU * 457.7 / f64::from(ENGINE_SR)) as f32;
    let jump = |ch: usize| {
        let x: Vec<f32> = out.iter().skip(ch).step_by(2).copied().collect();
        x.windows(2).map(|w| (w[1] - w[0]).abs()).enumerate().fold((0, 0.0), |a, b| if b.1 > a.1 { b } else { a })
    };
    for ch in [0, 1] {
        let (at, by) = jump(ch);
        assert!(by < steepest * 1.6, "{what}: {at} サンプル目で {by} 跳んだ (正弦波の傾きは {steepest} まで)");
    }
}

/// クリップの途中でテンポが外れて戻ると、外れている間だけ伸び縮みし、つなぎ目は途切れない。戻った後はまた素通しになる。
#[test]
fn テンポが元から外れて戻る所は途切れない() {
    use AutomationCurve::{Hold, Linear};
    let src = tone(ENGINE_SR, 8);
    let mut song = Scene { tempo: Some((120.0, 120.0)), ..Scene::new(whole(&src, StretchMode::Stretch), Arc::clone(&src)) }.song();
    let same = render(&song, &src, 3.9, 512, 0);
    for away in [126.0, 150.0, 90.0] {
        set_tempo(&mut song, &[(0.0, 120.0, Hold), (4.0, away, Hold), (8.0, 120.0, Hold), (16.0, 120.0, Linear)]);
        let out = render(&song, &src, 14.0, 512, 0);
        assert!(out[..same.len()] == same[..], "外れるまでは素通し ({away})");
        // 立ち上がりと、素材の終わりは見ない。
        assert_no_click(&format!("{away} BPM"), &out[2_000..]);
        // 戻って落ち着いた後: 素材のサンプルそのもの (位置の端数も無い)。
        let at = common::tempo_map::TempoMap::from_song(&song).beat_to_samples(10.0, ENGINE_SR) as usize;
        let heard = &out[at * 2..at * 2 + 2_000];
        let want = (10.0 * 24_000.0) as usize;
        let plain = |i: usize| heard.iter().step_by(2).enumerate().all(|(k, v)| (src.samples[0][i + k] - v).abs() < 1e-6);
        assert!((want - 100..want + 100).any(plain), "戻った後は素通し ({away})");
    }
}

/// 鳴らしたまま曲のテンポを変えても、つなぎ目は途切れない。
#[test]
fn 鳴らしたまま曲のテンポを変えても途切れない() {
    let src = tone(ENGINE_SR, 8);
    let at_120 = Scene::new(whole(&src, StretchMode::Stretch), Arc::clone(&src)).song();
    let faster = Song { bpm: 133.0, ..at_120.clone() };
    let mut player = Player::new(&at_120, &src);
    let mut out = Vec::new();
    for (song, blocks) in [(&at_120, 60), (&faster, 60), (&at_120, 60)] {
        player.edit(song, &src);
        out.extend((0..blocks).flat_map(|_| player.next(song, 512, 0, None)));
    }
    assert_no_click("編集", &out[2_000..]);
}

/// 音程・フォルマントを変えたクリップと、拍の印で中身を動かしたクリップは、元のテンポでも今までどおりエンジンを通る。
#[test]
fn 音を変えるクリップは元のテンポでもエンジンを通る() {
    let src = tone(ENGINE_SR, 4);
    let base = whole(&src, StretchMode::Stretch);
    let plain = render(&Scene::new(base.clone(), Arc::clone(&src)).song(), &src, 6.0, 512, 0);
    let mark = |source_frame, locked_beat| BeatMarker { source_frame, locked_beat };
    for (what, event) in [
        ("音程", AudioEvent { pitch_semitones: 2.0, ..base.clone() }),
        ("フォルマント", AudioEvent { formant_semitones: 2.0, ..base.clone() }),
        ("印", AudioEvent { beat_markers: vec![mark(0, 0.0), mark(60_000, 2.0), mark(src.frames, 8.0)], ..base }),
    ] {
        assert!(render(&Scene::new(event, Arc::clone(&src)).song(), &src, 6.0, 512, 0) != plain, "{what}");
    }
}

/// 移調した曲で録ったクリップは逆の音程を持つ。打ち消し合っている間は素材のまま鳴り、移調を外せば音程が変わる。
#[test]
fn 音程と移調が打ち消し合えば_素材のまま鳴る() {
    let src = tone(ENGINE_SR, 4);
    let plain = render(&Scene::new(whole(&src, StretchMode::Raw), Arc::clone(&src)).song(), &src, 6.0, 512, 0);
    let recorded = AudioEvent { pitch_semitones: -2.0, ..whole(&src, StretchMode::Stretch) };
    let play = |transpose, event: &AudioEvent| {
        let mut scene = Scene::new(event.clone(), Arc::clone(&src));
        scene.transpose = transpose;
        render(&scene.song(), &src, 6.0, 512, transpose)
    };
    assert!(play(2, &recorded) == plain, "打ち消し合う");
    assert!(play(0, &recorded) != plain, "移調なし");
    assert!(play(2, &AudioEvent { formant_semitones: 1.0, ..recorded }) != plain, "フォルマント");
}
