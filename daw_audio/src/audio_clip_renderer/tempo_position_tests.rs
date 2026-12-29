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
            event_wave_spans(event, ENGINE_SR, &common::audio_render::TempoMap::from_song(&song), 0.0, 0.0, &mut spans);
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

/// クリップ `clip` の event のうち窓の頭に見えているものが、描いている素材の位置 (拍は窓の頭から)。
fn drawn(song: &Song, clip: &Clip, sample_rate: u32) -> impl Fn(f64) -> Option<f64> {
    let (start, _) = clip.content_window();
    let events = song.clip_contents[&clip.content_id].audio_events().expect("audio");
    let event = events.iter().find(|e| e.event_start_in_clip_beats + e.event_length_beats > start).expect("見えている片");
    let mut spans = Vec::new();
    let visible = clip.content_to_song_beat(event.event_start_in_clip_beats);
    let seen_from = start - event.event_start_in_clip_beats;
    event_wave_spans(event, sample_rate, &common::audio_render::TempoMap::from_song(song), visible, seen_from, &mut spans);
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
                song.settle_raw_marks();
                let at_split = drawn(&song, song.clip_by_key(back).expect("片"), sample_rate)(0.0).expect("描く");
                song.tracks[0].clips.retain(|c| c.id == back.clip_id);
                song.clip_by_key_mut(back).expect("片").start_beat = 4.5;
                song.settle_raw_marks();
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
        song.settle_raw_marks();
        let back = if cut {
            song.split_clip(CLIP, &[4.0])[1]
        } else {
            // 中身は切らずに、窓だけで頭を隠す。
            let clip = song.clip_by_key_mut(CLIP).expect("クリップ");
            (clip.start_beat, clip.content_offset_beats) = (4.0, 4.0);
            CLIP
        };
        song.settle_raw_marks();
        let head = drawn(&song, song.clip_by_key(back).expect("片"), ENGINE_SR)(0.0).expect("描く");
        let clip = Clip { id: 7, start_beat: 0.0, length_beats: 4.0, ..song.clip_by_key(back).expect("片").clone() };
        song.tracks[0].clips.clear();
        song.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip, launch: common::model::LaunchSettings::default() }];
        song.settle_raw_marks();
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
            song.settle_raw_marks();
            let content_id = song.clip_by_key(back).expect("片").content_id;
            let Some(ClipContent::Audio(a)) = song.clip_contents.get_mut(&content_id) else { panic!("audio") };
            a.events[1].raw_marks.iter_mut().for_each(|m| m.pos += 5_000.0);
            song.settle_raw_marks();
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
