//! テンポが動く曲で、描いた波形の位置・鳴る位置・鳴り始めが揃うこと。素材の値 = 読んでいる位置なので、出力から位置が分かる。

use super::split_fidelity_tests::{CLIP, ENGINE_SR, ORIGIN, Player, Scene, render};
use super::*;
use crate::launcher::{RowPhase, RowTimeSource};
use common::audio_render::{event_wave_spans, source_frame_at_beat};
use common::model::{AudioEvent, AutomationCurve, SessionClip};
use common::tempo_map::TempoMap;

const FRAMES: u64 = 720_000;

fn long_source() -> Arc<AudioSourceBuffer> {
    let plane = (0..FRAMES).map(|i| i as f32 / FRAMES as f32).collect();
    let ones = vec![1.0; FRAMES as usize];
    Arc::new(AudioSourceBuffer { origin: ORIGIN.into(), sample_rate: ENGINE_SR, channels: 2, frames: FRAMES, samples: vec![plane, ones] })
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
            event_wave_spans(event, ENGINE_SR, &common::audio_render::TempoMap::from_song(&song), 0.0, &mut spans);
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

/// `out` の `from` サンプル目から先が、`want` (同じ曲を頭から通した音) と 2 frame 以内で同じ所を読んでいる。
fn assert_same_place(what: &str, out: &[f64], want: &[f64]) {
    let off = out.iter().zip(want).position(|(a, b)| (a - b).abs() > 2.0);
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
            let slack = if to.stretch_mode == StretchMode::Repitch && tempo.is_some() { 60.0 } else { 2.0 };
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
        assert_same_place(&format!("{:?}", event.stretch_mode), &positions(&out), &positions(&render(&after, &src, 9.0, 512, 0))[at..]);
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
        assert_same_place(&format!("拍 {beat} から"), &positions(&out), &through[at as usize..]);
    }
    let mut pieces = whole.clone();
    let keys = pieces.split_clip(CLIP, &[5.0]);
    assert!(pieces.crossfade_adjacent(keys[0], keys[1], 0.5).applied);
    assert_same_place("割った 2 片", &positions(&render(&pieces, &src, 9.0, 512, 0)), &through);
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
        for launch_beat in [0.0, 0.299, 0.29] {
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
