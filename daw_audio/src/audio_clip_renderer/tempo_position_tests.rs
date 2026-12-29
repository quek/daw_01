//! テンポが動く曲で、描いた波形の位置・鳴る位置・鳴り始めが揃うこと。素材の値 = 読んでいる位置なので、出力から位置が分かる。

use super::split_fidelity_tests::{CLIP, ENGINE_SR, ORIGIN, Player, Scene, render};
use super::*;
use crate::launcher::{RowPhase, RowTimeSource};
use common::audio_render::{event_wave_spans, source_frame_at_beat};
use common::model::{AudioEvent, AutomationCurve, SessionClip};
use common::tempo_map::TempoMap;

const FRAMES: u64 = 720_000;

fn long_source() -> Arc<AudioSourceBuffer> {
    long_source_at(ENGINE_SR)
}

fn long_source_at(sample_rate: u32) -> Arc<AudioSourceBuffer> {
    let plane = (0..FRAMES).map(|i| i as f32 / FRAMES as f32).collect();
    let ones = vec![1.0; FRAMES as usize];
    Arc::new(AudioSourceBuffer { origin: ORIGIN.into(), sample_rate, channels: 2, frames: FRAMES, samples: vec![plane, ones] })
}

/// 読んでいる素材の位置 (左 = 位置、右 = 1 なので、fade によらない)。鳴っていなければ 0。
fn positions(out: &[f32]) -> Vec<f64> {
    out.chunks(2).map(|c| if c[1] > 1e-3 { f64::from(c[0] / c[1]) * FRAMES as f64 } else { 0.0 }).collect()
}

fn long_event(mode: StretchMode) -> AudioEvent {
    AudioEvent { source_end_frames: FRAMES, event_length_beats: 10.0, stretch_mode: mode, ..AudioEvent::default() }
}

/// テンポが `(頭, 尻)` へ坂で動く曲、または 5.3 拍目で跳ぶ曲。
fn song(event: &AudioEvent, src: &Arc<AudioSourceBuffer>, tempo: (f64, f64), step: bool) -> Song {
    let mut song = Scene { tempo: Some(tempo), ..Scene::new(event.clone(), Arc::clone(src)) }.song();
    if step {
        for content in song.clip_contents.values_mut() {
            if let ClipContent::Automation(a) = content {
                a.points[1].curve = AutomationCurve::Hold;
                a.points[1].time_beat = 5.3;
            }
        }
    }
    song
}

#[test]
fn 描いた波形の位置と鳴る位置は_長い素材でも一致する() {
    let src = long_source();
    let raw = long_event(StretchMode::Raw);
    let events = [
        ("raw", raw.clone()),
        ("raw -3", AudioEvent { pitch_semitones: -3.0, ..raw.clone() }),
        ("印の無い slice", long_event(StretchMode::Slice)),
        ("slice", AudioEvent { onsets: vec![0, 150_000, 290_000, 480_000], ..long_event(StretchMode::Slice) }),
        ("raw の後ろの片", AudioEvent { take_head_beats: 4.0, event_length_beats: 6.0, event_start_in_clip_beats: 0.0, ..raw }),
    ];
    for (label, event) in &events {
        for (tempo, step) in [((60.0, 120.0), false), ((170.0, 80.0), false), ((60.0, 120.0), true), ((150.0, 90.0), true)] {
            let song = song(event, &src, tempo, step);
            let heard = positions(&render(&song, &src, event.event_length_beats, 512, 0));
            let map = TempoMap::from_song(&song);
            let mut spans = Vec::new();
            event_wave_spans(event, ENGINE_SR, &common::audio_render::TempoMap::from_song(&song), 0.0, None, &mut spans);
            let mut compared = 0;
            for i in 1..100 {
                let beat = event.event_length_beats * f64::from(i) / 100.0;
                let at = map.beat_to_samples(beat, ENGINE_SR) as usize;
                let (Some(drawn), Some(&heard)) = (source_frame_at_beat(&spans, beat), heard.get(at)) else { continue };
                // 鳴り終わり・スライスの切れ目のすぐそばは、どちらかだけが無音になる。
                let edge = spans.iter().any(|s| (s.start_beat - beat).abs() < 0.02 || (s.end_beat - beat).abs() < 0.02 && s.source_end >= FRAMES);
                if edge {
                    continue;
                }
                compared += 1;
                assert!((drawn - heard).abs() < 100.0, "{label} {tempo:?} 段差 {step} 拍 {beat}: 描く {drawn} / 鳴る {heard}");
            }
            assert!(compared > 40, "{label} {tempo:?}: 比べた所が {compared} しか無い");
        }
    }
}

/// 前に再生したとき止めた所を、次の再生で通っても、前の位置を拾わない。
#[test]
fn 止めた後に音程や長さを変えて再生し直しても_前の位置は残らない() {
    let src = long_source();
    for mode in [StretchMode::Raw, StretchMode::Repitch] {
        let before = Scene::new(long_event(mode), Arc::clone(&src)).song();
        let after = Scene::new(AudioEvent { pitch_semitones: 12.0, ..long_event(mode) }, Arc::clone(&src)).song();
        let mut player = Player::new(&before, &src);
        for _ in 0..40 {
            player.next(&before, 512, 0, None);
        }
        player.edit_and_seek(&after, &src, 0.0, 0);
        let again: Vec<f32> = (0..80).flat_map(|_| player.next(&after, 512, 0, None)).collect();
        let fresh = render(&after, &src, 2.0, 512, 0);
        let n = again.len().min(fresh.len());
        assert!(again[..n] == fresh[..n], "{mode:?}");
    }
}

/// 割ってクロスフェードを掛けた 2 片は、テンポが動く曲でも同じ所を読む。
#[test]
fn クロスフェードで重なる_2_片は同じ所を読む() {
    let src = long_source();
    let whole = song(&long_event(StretchMode::Raw), &src, (70.0, 160.0), true);
    let mut pieces = whole.clone();
    let keys = pieces.split_clip(CLIP, &[7.0]);
    assert!(pieces.crossfade_adjacent(keys[0], keys[1], 0.5).applied);
    for clip in &pieces.tracks[0].clips.clone() {
        let Some(ClipContent::Audio(a)) = pieces.clip_contents.get_mut(&clip.content_id) else { panic!("audio") };
        for e in &mut a.events {
            (e.fade_in_curve, e.fade_out_curve) = (FadeCurve::Linear, FadeCurve::Linear);
        }
    }
    let (a, b) = (positions(&render(&whole, &src, 9.0, 512, 0)), positions(&render(&pieces, &src, 9.0, 512, 0)));
    let off = a.iter().zip(&b).position(|(a, b)| (a - b).abs() > 2.0);
    assert_eq!(off.map(|i| (i, a[i], b[i])), None);
}

/// テンポの段差の拍から始まるクリップは、buffer の長さによらず、段差の所で鳴り始める。
#[test]
fn 段差の拍から始まるクリップの鳴り始めは_buffer_の長さで変わらない() {
    let src = long_source();
    let onset = |tempo, block| {
        let mut song = song(&long_event(StretchMode::Raw), &src, tempo, true);
        song.tracks[0].clips[0].start_beat = 5.3;
        let heard = positions(&render(&song, &src, 7.0, block, 0));
        let first = heard.iter().position(|p| *p > 0.0).expect("鳴る");
        assert!((heard[first] - 1.0).abs() < 0.1, "頭から鳴る: {}", heard[first]);
        assert!((heard[first + 20_000] - 20_001.0).abs() < 1.0, "ずれずに続く: {}", heard[first + 20_000]);
        (first, TempoMap::from_song(&song).beat_to_samples(5.3, ENGINE_SR) as usize)
    };
    for tempo in [(60.0, 120.0), (120.0, 60.0)] {
        let (at, want) = onset(tempo, 1024);
        // テンポは刻み (64 sample) ごとに変わる。
        assert!(at.abs_diff(want) < 100, "{tempo:?}: {at} / {want}");
        for block in [64, 256, 512] {
            assert_eq!(onset(tempo, block).0, at, "{tempo:?} {block}");
        }
    }
}

/// テンポが動く buffer で撃ったセルは、撃った frame から頭どおりに、途切れず鳴る。
#[test]
fn テンポが動く間に撃ったセルは_頭が欠けず途切れない() {
    let src = long_source();
    for (tempo, step) in [((140.0, 60.0), false), ((60.0, 170.0), false), ((120.0, 60.0), true), ((90.0, 180.0), true)] {
        let mut song = song(&long_event(StretchMode::Raw), &src, tempo, step);
        let mut clip = song.tracks[0].clips.remove(0);
        (clip.id, clip.start_beat) = (7, 0.0);
        song.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip, launch: common::model::LaunchSettings::default() }];
        for launch_beat in [2.0, 5.3, 6.0] {
            let mut player = Player::new(&song, &src);
            let cell = RowPhase::Cell { clip_id: 7, launch_beat, loop_len: 10.0, cell_start_beat: 0.0, looping: true };
            let (mut out, mut fired) = (Vec::new(), None);
            while player.playhead < 8.0 {
                let head_bpm = player.tempo(&song, 1024).head_bpm();
                // セルを撃つ frame は、頭のテンポで決まる (`launcher::runtime` の `frame_of`)。
                let at = common::timing::boundary_frame(launch_beat - player.playhead, f64::from(ENGINE_SR) * 60.0 / f64::from(head_bpm));
                let row = match fired {
                    Some(_) => RowTimeSource { head: cell, tail: cell, switch_frame: 1024, ..RowTimeSource::default() },
                    None if at < 1024.0 => {
                        fired = Some(out.len() / 2 + at as usize);
                        RowTimeSource { head: RowPhase::Silent, tail: cell, switch_frame: at as u32, ..RowTimeSource::default() }
                    }
                    None => RowTimeSource { head: RowPhase::Silent, tail: RowPhase::Silent, switch_frame: 1024, ..RowTimeSource::default() },
                };
                out.extend(player.next(&song, 1024, 0, Some(row)));
            }
            let heard = &positions(&out)[fired.expect("撃った")..];
            let label = format!("{tempo:?} 段差 {step} 拍 {launch_beat}");
            assert!(heard.len() > 30_000, "{label}");
            let jump = heard.iter().enumerate().position(|(i, p)| (p - i as f64).abs() > 1.0);
            assert_eq!(jump.map(|i| (i, heard[i])), None, "{label}");
        }
    }
}

/// 切れ目のある Slice (2 つ目のスライスが長い)。
fn sliced() -> AudioEvent {
    AudioEvent { onsets: vec![0, 90_000, 600_000], ..long_event(StretchMode::Slice) }
}

/// 切れ目の拍から数えるスライスの、頭から通した音とのずれ。再生は 64 sample ごとのテンポで拍を進めるので、テンポの表とは数 sample
/// 違ってくる。
const SLICE_SLACK: f64 = 8.0;

/// `out` が、`want` (同じ曲を頭から通した音) と `slack` frame 以内で同じ所を読んでいる。
fn assert_same_place(what: &str, out: &[f64], want: &[f64], slack: f64) {
    let off = out.iter().zip(want).position(|(a, b)| (a - b).abs() > slack);
    assert_eq!(off.map(|i| (i, out[i], want[i])), None, "{what}");
}

/// 鳴らしたままモードを変えると、変えた後のモードを頭から通したときと同じ所を読む。
#[test]
fn 鳴らしたままモードを変えても_読む所は合う() {
    let src = long_source();
    let modes = [sliced(), long_event(StretchMode::Raw), long_event(StretchMode::Repitch)];
    for (from, to) in modes.iter().flat_map(|a| modes.iter().map(move |b| (a, b))) {
        for tempo in [None, Some((90.0, 130.0))] {
            let make = |e: &AudioEvent| Scene { tempo, ..Scene::new(e.clone(), Arc::clone(&src)) }.song();
            let (before, after) = (make(from), make(to));
            let mut player = Player::new(&before, &src);
            for _ in 0..150 {
                player.next(&before, 512, 0, None);
            }
            player.edit(&after, &src);
            let out: Vec<f32> = (0..60).flat_map(|_| player.next(&after, 512, 0, None)).collect();
            let through = positions(&render(&after, &src, 9.0, 512, 0));
            let label = format!("{:?} → {:?} {tempo:?}", from.stretch_mode, to.stretch_mode);
            // 伸び縮みする Repitch は、テンポが動く間の足し合わせの分だけ、拍から求め直した位置と違う。
            let out = positions(&out);
            let slack = match to.stretch_mode {
                StretchMode::Repitch if tempo.is_some() => 60.0,
                StretchMode::Slice => SLICE_SLACK,
                _ => 2.0,
            };
            let off = out.iter().zip(&through[150 * 512..]).position(|(a, b)| (a - b).abs() > slack);
            assert_eq!(off.map(|i| (i, out[i], through[150 * 512 + i])), None, "{label}");
        }
    }
}

/// 鳴らしたままテンポのカーブを変えると、変えた後のカーブでの位置へ移る。
#[test]
fn 鳴らしたままテンポを変えても_描いた位置と合う() {
    let src = long_source();
    for event in [long_event(StretchMode::Raw), sliced()] {
        let (before, after) = (song(&event, &src, (60.0, 120.0), false), song(&event, &src, (90.0, 120.0), false));
        let mut player = Player::new(&before, &src);
        for _ in 0..300 {
            player.next(&before, 512, 0, None);
        }
        let beat = player.playhead;
        player.edit(&after, &src);
        let out: Vec<f32> = (0..60).flat_map(|_| player.next(&after, 512, 0, None)).collect();
        let at = TempoMap::from_song(&after).beat_to_samples(beat, ENGINE_SR) as usize;
        assert_same_place(&format!("{:?}", event.stretch_mode), &positions(&out), &positions(&render(&after, &src, 9.0, 512, 0))[at..], SLICE_SLACK);
    }
}

/// テンポが動く曲の切れ目のある Slice は、スライスの途中から鳴らしても、通して鳴らしたときと同じ所を読む。割ってクロスフェードを
/// 掛けた 2 片も同じ所を読む。
#[test]
fn テンポが動く曲の_slice_は途中から鳴らしても同じ所を読む() {
    let src = long_source();
    let whole = song(&sliced(), &src, (60.0, 150.0), false);
    let through = positions(&render(&whole, &src, 9.0, 512, 0));
    for beat in [4.0, 6.5] {
        let at = TempoMap::from_song(&whole).beat_to_samples(beat, ENGINE_SR);
        let mut player = Player::new(&whole, &src);
        player.edit_and_seek(&whole, &src, beat, at);
        let out: Vec<f32> = (0..80).flat_map(|_| player.next(&whole, 512, 0, None)).collect();
        assert_same_place(&format!("拍 {beat} から"), &positions(&out), &through[at as usize..], SLICE_SLACK);
    }
    let mut pieces = whole.clone();
    let keys = pieces.split_clip(CLIP, &[5.0]);
    assert!(pieces.crossfade_adjacent(keys[0], keys[1], 0.5).applied);
    assert_same_place("割った 2 片", &positions(&render(&pieces, &src, 9.0, 512, 0)), &through, 2.0);
}

/// 切れ目 `onsets` のどれも、その拍に来た所で頭から鳴り出す。`beat_at` = サンプル位置の、take の頭からの拍。
fn assert_slices_start(what: &str, out: &[f64], onsets: &[(f64, u64)], beat_at: &[f64]) {
    for &(beat, onset) in onsets {
        let Some(i) = beat_at.iter().position(|b| *b >= beat) else { continue };
        let Some(&heard) = out.get(i + 4) else { continue };
        assert!((heard - onset as f64).abs() < 8.0, "{what}: 拍 {beat} の切れ目 {onset} で {heard}");
    }
}

/// 半拍ごとに切れ目のある Slice と、その (拍, 素材の位置)。
fn chopped() -> (AudioEvent, Vec<(f64, u64)>) {
    let mut event = long_event(StretchMode::Slice);
    let per_beat = (event.source_end_frames - event.source_start_frames) as f64 / event.event_length_beats;
    let at = |i: u32| (f64::from(i) * 0.5, (f64::from(i) * 0.5 * per_beat).ceil() as u64);
    let onsets: Vec<_> = (0..).map(at).take_while(|(beat, _)| *beat < event.event_length_beats).collect();
    event.onsets = onsets.iter().map(|(_, o)| *o).collect();
    (event, onsets)
}

/// 鳴るテンポがテンポの表と違っても (変調)、曲がループで戻ってセルが鳴り続けても、スライスは切れ目の頭から鳴る。
#[test]
fn スライスは_表と違うテンポで鳴っても頭から鳴る() {
    let src = long_source();
    let (event, onsets) = chopped();
    let source_start = event.source_start_frames;
    let onsets: Vec<_> = onsets.iter().map(|(b, o)| (*b, o + source_start)).collect();
    // 変調で、曲のカーブの 0.8 倍で鳴る。
    let whole = song(&event, &src, (120.0, 110.0), false);
    let mut player = Player::new(&whole, &src);
    player.speed = 0.8;
    let (mut out, mut beats) = (Vec::new(), Vec::new());
    while player.playhead < 8.0 {
        let tempo = player.tempo(&whole, 512);
        beats.extend((0..512).map(|i| player.playhead + tempo.beats(f64::from(i), ENGINE_SR)));
        out.extend(player.next(&whole, 512, 0, None));
    }
    assert_slices_start("変調", &positions(&out), &onsets, &beats);

    // 拍 5 で撃ったセルが鳴っている間に、曲が拍 9 から拍 1 へ戻る (撃った拍もずれる)。
    let mut looped = song(&event, &src, (60.0, 170.0), false);
    let mut clip = looped.tracks[0].clips.remove(0);
    (clip.id, clip.start_beat) = (7, 0.0);
    looped.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip, launch: common::model::LaunchSettings::default() }];
    let mut player = Player::new(&looped, &src);
    player.edit_and_seek(&looped, &src, 5.0, 0);
    let (mut out, mut beats, mut launch_beat) = (Vec::new(), Vec::new(), 5.0);
    while player.playhead - launch_beat < 8.0 {
        if player.playhead >= 9.0 {
            (player.playhead, launch_beat) = (player.playhead - 8.0, launch_beat - 8.0);
        }
        let cell = RowPhase::Cell { clip_id: 7, launch_beat, loop_len: 8.0, cell_start_beat: 0.0, looping: true };
        let row = RowTimeSource { head: cell, tail: cell, switch_frame: 512, ..RowTimeSource::default() };
        let tempo = player.tempo(&looped, 512);
        beats.extend((0..512).map(|i| player.playhead - launch_beat + tempo.beats(f64::from(i), ENGINE_SR)));
        out.extend(player.next(&looped, 512, 0, Some(row)));
    }
    let onsets: Vec<_> = onsets.into_iter().filter(|(beat, _)| *beat < 8.0).collect();
    assert_slices_start("ループで戻ったセル", &positions(&out), &onsets, &beats);
}

/// テンポが上がっている間にセルがループで折り返しても、継ぎ目に無音が入らない。
#[test]
fn テンポが動く間のセルのループの継ぎ目は途切れない() {
    let src = long_source();
    for (tempo, step) in [((60.0, 170.0), false), ((90.0, 180.0), true), ((170.0, 60.0), false)] {
        let mut song = song(&long_event(StretchMode::Raw), &src, tempo, step);
        let mut clip = song.tracks[0].clips.remove(0);
        (clip.id, clip.start_beat, clip.length_beats) = (7, 0.0, 1.0);
        song.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip, launch: common::model::LaunchSettings::default() }];
        // 段差 (5.3 拍目) は、折り返しと同じ buffer に落ちる。
        // 後ろの 40 通りは、折り返しが段差の buffer の終わりのすぐ先に来る所を含む。
        for launch_beat in [0.0, 0.299, 0.29].into_iter().chain((0..40).map(|i| 0.3 + f64::from(i) * 0.001)) {
            let cell = RowPhase::Cell { clip_id: 7, launch_beat, loop_len: 1.0, cell_start_beat: 0.0, looping: true };
            let mut player = Player::new(&song, &src);
            player.edit_and_seek(&song, &src, 1.0, 0);
            let mut out = Vec::new();
            while player.playhead < 8.0 {
                let row = RowTimeSource { head: cell, tail: cell, switch_frame: 1024, ..RowTimeSource::default() };
                out.extend(player.next(&song, 1024, 0, Some(row)));
            }
            let silent = out.chunks(2).position(|c| c[1] == 0.0);
            assert_eq!(silent, None, "{tempo:?} 段差 {step} 拍 {launch_beat}");
        }
    }
}

/// 元の速さで読む event の組: 移調・逆再生・切れ目の無い Slice。
fn raw_variants() -> Vec<(&'static str, AudioEvent)> {
    let raw = long_event(StretchMode::Raw);
    vec![
        ("raw", raw.clone()),
        ("raw +3", AudioEvent { pitch_semitones: 3.0, ..raw.clone() }),
        ("逆再生", AudioEvent { reversed: true, ..raw.clone() }),
        ("逆再生 -5", AudioEvent { reversed: true, pitch_semitones: -5.0, ..raw }),
        ("印の無い slice", long_event(StretchMode::Slice)),
    ]
}

/// 編集した後の、頭の素材の合わせ直し (テンポは変えていない)。
fn settle(song: &mut Song) {
    song.settle_raw_heads(&mut common::model::RawHeadsWatch::default());
}

/// クリップ `clip` の event のうち窓の頭に見えているものが、描いている素材の位置 (拍は窓の頭から)。
fn drawn(song: &Song, clip: &Clip, sample_rate: u32) -> impl Fn(f64) -> Option<f64> {
    let (start, _) = clip.content_window();
    let events = song.clip_contents[&clip.content_id].audio_events().expect("audio");
    let event = events.iter().find(|e| e.event_start_in_clip_beats + e.event_length_beats > start).expect("見えている片");
    let mut spans = Vec::new();
    let visible = clip.content_to_song_beat(event.event_start_in_clip_beats);
    let seen_from = start - event.event_start_in_clip_beats;
    event_wave_spans(event, sample_rate, &common::audio_render::TempoMap::from_song(song), visible, clip.raw_anchor(event), &mut spans);
    let offset = seen_from.max(0.0);
    move |beat| source_frame_at_beat(&spans, beat + offset)
}

/// 割った後ろの片をテンポの違う所へ動かすと、割った所の素材から鳴り、描いた波形とも合う。素材とデバイスのサンプルレートが
/// 違っても、途中から鳴らしても同じ。
#[test]
fn 動かした後ろの片は_割った所の素材から_描いたとおりに鳴る() {
    for sample_rate in [ENGINE_SR, 44_100] {
        let src = long_source_at(sample_rate);
        for (label, event) in raw_variants() {
            for (tempo, step) in [((150.0, 90.0), true), ((60.0, 140.0), false)] {
                let label = format!("{label} {sample_rate} {tempo:?}");
                let mut song = song(&event, &src, tempo, step);
                let back = song.split_clip(CLIP, &[3.0])[1];
                settle(&mut song);
                let at_split = drawn(&song, song.clip_by_key(back).expect("片"), sample_rate)(0.0).expect("描く");
                song.tracks[0].clips.retain(|c| c.id == back.clip_id);
                song.clip_by_key_mut(back).expect("片").start_beat = 4.5;
                settle(&mut song);
                let clip = song.clip_by_key(back).expect("片").clone();
                let place = drawn(&song, &clip, sample_rate);
                assert!((place(0.0).expect("描く") - at_split).abs() < 64.0, "{label}: 描いた頭 {:?} / {at_split}", place(0.0));

                let map = TempoMap::from_song(&song);
                let through = positions(&render(&song, &src, 9.0, 512, 0));
                let mut player = Player::new(&song, &src);
                let from = map.beat_to_samples(6.0, ENGINE_SR);
                player.edit_and_seek(&song, &src, 6.0, from);
                let middle = positions(&(0..100).flat_map(|_| player.next(&song, 512, 0, None)).collect::<Vec<_>>());
                for i in 1..80 {
                    let beat = 0.01 + 4.0 * f64::from(i) / 80.0;
                    let at = map.beat_to_samples(4.5 + beat, ENGINE_SR) as usize;
                    let want = place(beat).expect("描く");
                    assert!((through[at] - want).abs() < 100.0, "{label} 拍 {beat}: 鳴る {} / 描く {want}", through[at]);
                    if let Some(heard) = at.checked_sub(from as usize).and_then(|i| middle.get(i)) {
                        assert!((heard - want).abs() < 100.0, "{label} 途中から 拍 {beat}: 鳴る {heard} / 描く {want}");
                    }
                }
            }
        }
    }
}

/// 頭を窓で隠したセルは、テンポの動く曲のどこで撃っても、隠した所の素材から鳴る。
#[test]
fn 頭の隠れたセルは_どこで撃っても同じ素材から鳴る() {
    let src = long_source();
    let cases = raw_variants().into_iter().flat_map(|(label, event)| [(label, event.clone(), true), (label, event, false)]);
    for (label, event, cut) in cases {
        let mut song = song(&event, &src, (150.0, 70.0), false);
        settle(&mut song);
        let back = if cut {
            song.split_clip(CLIP, &[4.0])[1]
        } else {
            // 中身は切らずに、窓だけで頭を隠す。
            let clip = song.clip_by_key_mut(CLIP).expect("クリップ");
            (clip.start_beat, clip.content_offset_beats) = (4.0, 4.0);
            CLIP
        };
        settle(&mut song);
        let head = drawn(&song, song.clip_by_key(back).expect("片"), ENGINE_SR)(0.0).expect("描く");
        let clip = Clip { id: 7, start_beat: 0.0, length_beats: 4.0, ..song.clip_by_key(back).expect("片").clone() };
        song.tracks[0].clips.clear();
        song.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip, launch: common::model::LaunchSettings::default() }];
        settle(&mut song);
        for launch_beat in [0.0, 5.0] {
            let cell = RowPhase::Cell { clip_id: 7, launch_beat, loop_len: 4.0, cell_start_beat: 0.0, looping: true };
            let mut player = Player::new(&song, &src);
            player.edit_and_seek(&song, &src, launch_beat, 0);
            let row = RowTimeSource { head: cell, tail: cell, switch_frame: 512, ..RowTimeSource::default() };
            let out: Vec<f32> = (0..40).flat_map(|_| player.next(&song, 512, 0, Some(row))).collect();
            let heard = positions(&out);
            assert!((heard[0] - head).abs() < 3.0, "{label} 拍 {launch_beat}: {} / {head}", heard[0]);
            let step = (heard[20_000] - heard[0]) / 20_000.0;
            let want = common::audio_render::pitch_factor(event.pitch_semitones) * if event.reversed { -1.0 } else { 1.0 };
            assert!((step - want).abs() < 1e-3, "{label} 拍 {launch_beat}: 1 sample に {step} / {want}");
        }
    }
}

/// 拍の上では続いていても素材の続いていない 2 片は、後ろの片の頭で、描いた素材へ移る。
#[test]
fn 素材の続いていない隣の片は_描いた所から鳴る() {
    let src = long_source();
    for tempo in [None, Some((90.0, 140.0))] {
        for mode in [StretchMode::Raw, StretchMode::Slice] {
            let mut song = Scene { tempo, ..Scene::new(long_event(mode), Arc::clone(&src)) }.song();
            let back = song.split_clip(CLIP, &[3.0])[1];
            settle(&mut song);
            song.clip_by_key_mut(back).expect("片").raw_heads[0].frame += 5_000.0;
            settle(&mut song);
            let heard = positions(&render(&song, &src, 6.0, 512, 0));
            let place = drawn(&song, song.clip_by_key(back).expect("片"), ENGINE_SR);
            let map = TempoMap::from_song(&song);
            for beat in [0.01, 0.5, 2.0] {
                let at = map.beat_to_samples(3.0 + beat, ENGINE_SR) as usize;
                let want = place(beat).expect("描く");
                assert!((heard[at] - want).abs() < 50.0, "{mode:?} {tempo:?} 拍 {beat}: {} / {want}", heard[at]);
            }
        }
    }
}

/// セルの中で割って片方だけを動かした素材は、テンポの動く曲で鳴らしても、継ぎ目で後ろの片の素材へ移る。割っただけなら続く。
#[test]
fn セルの中の継ぎ目は_続きなら続き_違う素材なら移る() {
    let src = long_source();
    for tempo in [None, Some((150.0, 70.0))] {
        for shift in [0.0, 90_000.0] {
            let mut song = Scene { tempo, ..Scene::new(long_event(StretchMode::Raw), Arc::clone(&src)) }.song();
            let mut clip = song.tracks[0].clips.remove(0);
            (clip.id, clip.start_beat, clip.length_beats) = (7, 0.0, 4.0);
            song.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip, launch: common::model::LaunchSettings::default() }];
            let cell = common::model::ClipKey { clip_id: 7, ..CLIP };
            song.cut_clip_contents(&[(cell, vec![1.0])]);
            settle(&mut song);
            let clip = &mut song.tracks[0].session_clips[0].clip;
            assert_eq!(clip.raw_heads.len(), 2);
            clip.raw_heads[1].frame += shift;
            settle(&mut song);
            let phase = RowPhase::Cell { clip_id: 7, launch_beat: 0.0, loop_len: 4.0, cell_start_beat: 0.0, looping: true };
            let row = RowTimeSource { head: phase, tail: phase, switch_frame: 512, ..RowTimeSource::default() };
            let mut player = Player::new(&song, &src);
            let heard = positions(&(0..150).flat_map(|_| player.next(&song, 512, 0, Some(row))).collect::<Vec<_>>());
            let seam = TempoMap::from_song(&song).beat_to_samples(1.0, ENGINE_SR) as usize;
            assert!((heard[seam - 200] - (seam as f64 - 200.0)).abs() < 3.0, "{tempo:?}");
            let jump = heard[seam + 200] - heard[seam - 200] - 400.0;
            // セルは曲の基本のテンポで測ってあるので、違う素材へ移る先は測った値。
            let want = if shift == 0.0 { 0.0 } else { song.tracks[0].session_clips[0].clip.raw_heads[1].frame - seam as f64 };
            assert!((jump - want).abs() < 100.0, "{tempo:?} {shift}: {jump} / {want}");
        }
    }
}

/// 割る・動かす・テンポを変えるを重ねた曲は、頭から書き出しても、途中から鳴らしても、どの buffer の長さでも、描いた波形の位置で
/// 鳴る (種を固定した乱数)。
#[test]
fn 編集を重ねた曲は_書き出しでも途中からの再生でも_描いた位置で鳴る() {
    let src = long_source();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move |lo: f64, hi: f64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        lo + (hi - lo) * (seed >> 11) as f64 / (1_u64 << 53) as f64
    };
    for case in 0..24 {
        let (label, event) = raw_variants().swap_remove(case % 5);
        let mut song = song(&event, &src, (random(70.0, 170.0), random(70.0, 170.0)), case % 2 == 0);
        let mut watch = common::model::RawHeadsWatch::default();
        song.settle_raw_heads(&mut watch);
        for _ in 0..4 {
            let clips = &song.tracks[0].clips;
            let clip = clips[(random(0.0, clips.len() as f64) as usize).min(clips.len() - 1)].clone();
            let key = common::model::ClipKey { clip_id: clip.id, ..CLIP };
            match random(0.0, 4.0) as u32 {
                0 | 1 => {
                    song.split_clip(key, &[clip.start_beat + clip.length_beats * random(0.2, 0.8)]);
                }
                2 => {
                    let to = random(0.0, 8.0);
                    song.tracks[0].clips.retain(|c| c.id != clip.id);
                    song.place_clip(CLIP.track_id, Clip { start_beat: to, ..clip });
                }
                _ => {
                    let bpm = random(70.0, 170.0);
                    song.clip_contents.values_mut().for_each(|c| {
                        if let ClipContent::Automation(a) = c {
                            a.points[1].value = bpm;
                        }
                    });
                }
            }
            song.settle_raw_heads(&mut watch);
        }
        let map = TempoMap::from_song(&song);
        let places: Vec<_> = song.tracks[0].clips.iter().map(|c| (c.song_window(), drawn(&song, c, ENGINE_SR))).collect();
        let starts = [0.0, random(0.5, 9.0), random(0.5, 9.0)];
        for (from, block) in starts.into_iter().zip([1024, 256, 512]) {
            let at = map.beat_to_samples(from, ENGINE_SR);
            let mut player = Player::new(&song, &src);
            player.edit_and_seek(&song, &src, from, at);
            let mut out = Vec::new();
            while player.playhead < 16.0 {
                out.extend(player.next(&song, block, 0, None));
            }
            let heard = positions(&out);
            for ((start, end), place) in &places {
                for i in 0..12 {
                    let beat = start + (end - start) * (f64::from(i) + 0.5) / 12.0;
                    let Some(&heard) = map.beat_to_samples(beat, ENGINE_SR).checked_sub(at).and_then(|i| heard.get(i as usize)) else { continue };
                    let want = place(beat - start).unwrap_or(0.0);
                    if want > 200.0 && want < FRAMES as f64 - 200.0 {
                        assert!((heard - want).abs() < 100.0, "{case} {label} {from} から 拍 {beat}: 鳴る {heard} / 描く {want}\n{:?}", song.tracks[0].clips);
                    }
                }
            }
        }
    }
}

/// クリップを 1 つ、セル `id` (窓 `[from, to)`) にして足す。
fn add_cell(song: &mut Song, clip: &Clip, id: u32, (from, to): (f64, f64)) {
    let clip = Clip { id, start_beat: 0.0, content_offset_beats: from, length_beats: to - from, ..clip.clone() };
    let launch = common::model::LaunchSettings::default();
    song.tracks[0].session_clips.push(SessionClip { scene_id: id, clip, launch });
}

fn cell_phase(clip_id: u32, launch_beat: f64) -> RowPhase {
    RowPhase::Cell { clip_id, launch_beat, loop_len: 4.0, cell_start_beat: 0.0, looping: true }
}

/// 片方だけ移調した隣の片は、拍が続いていても、描いた素材から鳴る (前の片が読み進めた先ではない)。
#[test]
fn 移調の違う隣の片は_描いた所から鳴る() {
    let src = long_source();
    for in_cell in [false, true] {
        let mut song = Scene::new(long_event(StretchMode::Raw), Arc::clone(&src)).song();
        song.cut_clip_contents(&[(CLIP, vec![4.0])]);
        settle(&mut song);
        let Some(ClipContent::Audio(a)) = song.clip_contents.values_mut().next() else { panic!("audio") };
        a.events[0].pitch_semitones = 12.0;
        settle(&mut song);
        let row = in_cell.then(|| {
            let clip = song.tracks[0].clips.remove(0);
            add_cell(&mut song, &clip, 7, (0.0, 8.0));
            settle(&mut song);
            let phase = RowPhase::Cell { clip_id: 7, launch_beat: 0.0, loop_len: 8.0, cell_start_beat: 0.0, looping: true };
            RowTimeSource { head: phase, tail: phase, switch_frame: 512, ..RowTimeSource::default() }
        });
        let mut player = Player::new(&song, &src);
        let heard = positions(&(0..220).flat_map(|_| player.next(&song, 512, 0, row)).collect::<Vec<_>>());
        assert!((heard[95_000] - 190_000.0).abs() < 3.0, "前の片は 2 倍の速さ: {}", heard[95_000]);
        assert!((heard[96_100] - 96_100.0).abs() < 100.0, "セル {in_cell}: 後ろの片は {}", heard[96_100]);
    }
}

/// エンジンを通して鳴らしても、素材の続いていない隣の片へ、前の片の先読みの残りを持ち込まない。
#[test]
fn エンジンを通す片も_素材の飛ぶ継ぎ目で前の音を引きずらない() {
    // 素材の 200,000 frame までは 500 Hz、その先は 2,000 Hz。
    let tone = |i: u64| {
        let hz = if i < 200_000 { 500.0 } else { 2_000.0 };
        (std::f64::consts::TAU * hz * i as f64 / f64::from(ENGINE_SR)).sin() as f32 * 0.5
    };
    let plane: Vec<f32> = (0..FRAMES).map(tone).collect();
    let src = Arc::new(AudioSourceBuffer { origin: ORIGIN.into(), sample_rate: ENGINE_SR, channels: 1, frames: FRAMES, samples: vec![plane] });
    let mut song = Scene::new(AudioEvent { formant_semitones: 3.0, ..long_event(StretchMode::Raw) }, Arc::clone(&src)).song();
    let back = song.split_clip(CLIP, &[4.0])[1];
    settle(&mut song);
    song.clip_by_key_mut(back).expect("片").raw_heads[0].frame += 120_000.0;
    settle(&mut song);
    let out: Vec<f32> = render(&song, &src, 6.0, 512, 0).chunks(2).map(|c| c[0]).collect();
    let hz = |range: std::ops::Range<usize>| {
        let secs = range.len() as f64 / f64::from(ENGINE_SR);
        out[range].windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64 / secs
    };
    assert!((hz(80_000..90_000) - 500.0).abs() < 30.0, "前の片: {}", hz(80_000..90_000));
    assert!((hz(97_500..101_000) - 2_000.0).abs() < 100.0, "後ろの片の頭: {}", hz(97_500..101_000));
}

/// テンポの動く曲で、別のセルやアレンジのクリップから take の拍が続いて見えるセルへ替えても、そのセルの描いた頭から鳴る。
#[test]
fn 別のセルから替えたセルは_自分の頭の素材から鳴る() {
    let src = long_source();
    let mut song = song(&long_event(StretchMode::Raw), &src, (120.0, 60.0), true);
    for content in song.clip_contents.values_mut() {
        if let ClipContent::Automation(a) = content {
            a.points[1].time_beat = 8.0;
        }
    }
    song.song_lanes[0].clips[0].length_beats = 64.0;
    settle(&mut song);
    let whole = song.tracks[0].clips.remove(0);
    for (id, window) in [(8, (0.0, 4.0)), (7, (4.0, 8.0))] {
        add_cell(&mut song, &whole, id, window);
    }
    // 頭を隠す前に鳴っていた素材 (120 BPM で 4 拍)。
    song.tracks[0].session_clips.iter_mut().for_each(|c| c.clip.raw_heads.clear());
    settle(&mut song);
    let head = drawn(&song, &song.tracks[0].session_clips[1].clip, ENGINE_SR)(0.0).expect("描く");
    let mut player = Player::new(&song, &src);
    player.edit_and_seek(&song, &src, 8.0, 0);
    let front = RowTimeSource { head: cell_phase(8, 8.0), tail: cell_phase(8, 8.0), switch_frame: 480, ..RowTimeSource::default() };
    // 60 BPM の 4 拍 = 192,000 sample = 400 buffer。
    for _ in 0..400 {
        player.next(&song, 480, 0, Some(front));
    }
    let back = RowTimeSource { head: cell_phase(7, 12.0), tail: cell_phase(7, 12.0), ..front };
    let heard = positions(&player.next(&song, 480, 0, Some(back)));
    assert!((heard[100] - head - 100.0).abs() < 3.0, "{} / {head}", heard[100]);
}

/// セルの中で重なった 2 片は、それぞれの速さで進む。
#[test]
fn セルの中で重なった_2_片は_倍の速さにならない() {
    let src = long_source();
    let mut song = Scene::new(long_event(StretchMode::Raw), Arc::clone(&src)).song();
    song.cut_clip_contents(&[(CLIP, vec![2.0, 4.0])]);
    let Some(ClipContent::Audio(a)) = song.clip_contents.values_mut().next() else { panic!("audio") };
    a.events.retain(|e| e.event_start_in_clip_beats < 4.0);
    a.events.iter_mut().filter(|e| e.event_start_in_clip_beats == 0.0).for_each(|e| e.event_length_beats = 2.5);
    let clip = song.tracks[0].clips.remove(0);
    add_cell(&mut song, &clip, 7, (0.0, 4.0));
    settle(&mut song);
    let row = RowTimeSource { head: cell_phase(7, 0.0), tail: cell_phase(7, 0.0), switch_frame: 64, ..RowTimeSource::default() };
    let mut player = Player::new(&song, &src);
    let heard = positions(&(0..1_200).flat_map(|_| player.next(&song, 64, 0, Some(row))).collect::<Vec<_>>());
    for at in [47_000, 50_000, 58_000, 72_000] {
        assert!((heard[at] - at as f64).abs() < 3.0, "{at}: {}", heard[at]);
    }
}

/// エンジンを通すスライスも、テンポの段のすぐ後ろの切れ目が、表のとおりの時刻で鳴り始める (先読みの中で段をまたぐ)。
#[test]
fn エンジンを通すスライスは_テンポの段をまたいで先読みしても遅れない() {
    let onset = 385_200_u64; // 拍 5.35
    let plane: Vec<f32> =
        (0..FRAMES).map(|i| if i < onset { 0.0 } else { (std::f64::consts::TAU * 1_000.0 * (i - onset) as f64 / 48_000.0).sin() as f32 }).collect();
    let src = Arc::new(AudioSourceBuffer { origin: ORIGIN.into(), sample_rate: ENGINE_SR, channels: 1, frames: FRAMES, samples: vec![plane] });
    let event = AudioEvent { onsets: vec![0, onset, 500_000], formant_semitones: 3.0, ..long_event(StretchMode::Slice) };
    let song = song(&event, &src, (60.0, 180.0), true);
    let map = TempoMap::from_song(&song);
    let start = |out: &[f32]| out.chunks(2).position(|c| c[0].abs() > 0.3).expect("鳴る") as f64;
    let through = start(&render(&song, &src, 6.5, 512, 0));
    let from = map.beat_to_samples(5.32, ENGINE_SR);
    let mut player = Player::new(&song, &src);
    player.edit_and_seek(&song, &src, 5.32, from);
    let middle = start(&(0..40).flat_map(|_| player.next(&song, 512, 0, None)).collect::<Vec<_>>()) + from as f64;
    let want = map.beat_to_samples(5.35, ENGINE_SR) as f64;
    assert!((through - middle).abs() < 200.0 && (through - want).abs() < 600.0, "頭から {through} / 途中から {middle} / 表 {want}");
}

/// 鳴っていない隣の片を移調しても消しても、鳴っている片の音は 1 sample も変わらない (エンジンを通す片も頭出しし直さない)。
#[test]
fn 鳴っていない隣の片を編集しても_鳴っている片は途切れない() {
    let src = long_source();
    for (label, event) in [
        ("素通し", long_event(StretchMode::Raw)),
        ("エンジン", AudioEvent { formant_semitones: 3.0, ..long_event(StretchMode::Raw) }),
    ] {
        let mut song = Scene::new(event, Arc::clone(&src)).song();
        let front = song.split_clip(CLIP, &[4.0])[0];
        settle(&mut song);
        let transposed = |song: &Song, semitones: f32| {
            let mut song = song.clone();
            let content = song.clip_by_key(front).expect("片").content_id;
            let mut own = song.clip_contents[&content].clone();
            let ClipContent::Audio(a) = &mut own else { panic!("audio") };
            a.events.iter_mut().for_each(|e| e.pitch_semitones = semitones);
            let own = song.alloc_content(own, String::new());
            song.clip_by_key_mut(front).expect("片").content_id = own;
            settle(&mut song);
            song
        };
        let removed = {
            let mut song = song.clone();
            song.tracks[0].clips.retain(|c| c.id != front.clip_id);
            settle(&mut song);
            song
        };
        let play = |edits: &[&Song]| {
            let mut player = Player::new(&song, &src);
            player.edit_and_seek(&song, &src, 4.5, 108_000);
            let mut out = Vec::new();
            for edit in std::iter::once(&&song).chain(edits) {
                player.edit(edit, &src);
                out.extend((0..20).flat_map(|_| player.next(edit, 512, 0, None)));
            }
            out
        };
        let want = play(&[&song, &song, &song]);
        assert!(want.iter().any(|v| v.abs() > 0.01), "{label}: 前提: 鳴っている");
        let (up, down) = (transposed(&song, 12.0), transposed(&song, -5.0));
        assert!(play(&[&up, &down, &song]) == want, "{label}: 隣を移調");
        assert!(play(&[&removed, &song, &removed]) == want, "{label}: 隣を消す");
    }
}

/// 位相を引き継いで (Legato) 移調の違う同じ素材のセルへ替えても、替えた先のセルの描いた所から鳴る。
#[test]
fn 移調の違うセルへ位相を引き継いで替えても_描いた所から鳴る() {
    let src = long_source();
    for tempo in [None, Some((120.0, 60.0))] {
        let mut song = Scene { tempo, ..Scene::new(long_event(StretchMode::Raw), Arc::clone(&src)) }.song();
        let clip = song.tracks[0].clips.remove(0);
        add_cell(&mut song, &clip, 8, (0.0, 4.0));
        let mut high = song.clip_contents[&clip.content_id].clone();
        let ClipContent::Audio(a) = &mut high else { panic!("audio") };
        a.events[0].pitch_semitones = 12.0;
        let content_id = song.alloc_content(high, String::new());
        add_cell(&mut song, &Clip { content_id, ..clip }, 7, (0.0, 4.0));
        settle(&mut song);
        let row = |id| RowTimeSource { head: cell_phase(id, 0.0), tail: cell_phase(id, 0.0), switch_frame: 480, ..RowTimeSource::default() };
        let mut player = Player::new(&song, &src);
        for _ in 0..100 {
            player.next(&song, 480, 0, Some(row(8)));
        }
        let heard = positions(&player.next(&song, 480, 0, Some(row(7))));
        // 48,000 sample 鳴らした所。2 倍の速さで読む素材は 96,000 から。
        assert!((heard[100] - 96_200.0).abs() < 300.0, "{tempo:?}: {}", heard[100]);
    }
}
