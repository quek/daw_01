//! 元の速さで読む音声の隠れた頭: 動かしても、テンポを変えても、見えている頭の素材は変わらず、そこから先はその場所のテンポで進む。

use super::*;
use crate::audio_render::{event_wave_spans, source_frame_at_beat};

const A: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
const FRAMES: u64 = 2_000_000;

fn raw_event() -> AudioEvent {
    AudioEvent {
        id: 1,
        source_id: 1,
        event_length_beats: 8.0,
        source_start_frames: 100_000,
        source_end_frames: 900_000,
        stretch_mode: StretchMode::Raw,
        ..AudioEvent::default()
    }
}

/// 拍 0 から 8 拍のクリップ 1 つの、120 BPM の曲。
fn song(event: AudioEvent, sample_rate: u32) -> Song {
    let mut song = Song { bpm: 120.0, ..Song::default() };
    let path = AudioSourcePath::Absolute("/raw-marks/a.wav".into());
    song.media.audio_sources.insert(
        1,
        AudioSource { path, sample_rate, channels: 2, frames: FRAMES, original_bpm: None, root_key: None },
    );
    let length_beats = event.event_length_beats;
    let content = ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 });
    let content_id = song.alloc_content(content, String::new());
    let clip = Clip { id: 1, length_beats, content_id, ..Clip::default() };
    song.tracks.push(Track { id: 1, clips: vec![clip], next_clip_id: 2, ..Track::default() });
    song
}

/// `(拍, BPM)` の折れ線のテンポ (`Hold` なら段)。
fn with_tempo(mut song: Song, points: &[(f64, f64)], curve: AutomationCurve) -> Song {
    let points: Vec<_> =
        (1..).zip(points).map(|(id, &(time_beat, value))| AutomationPoint { id, time_beat, value, curve }).collect();
    let content = ClipContent::Automation(AutomationContent { points, next_point_id: 100 });
    let content_id = song.alloc_content(content, String::new());
    let mut lane = AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) };
    lane.clips.push(AutomationClip {
        id: 1,
        name: String::new(),
        start_beat: 0.0,
        length_beats: 64.0,
        content_id,
        content_offset_beats: 0.0,
        color: None,
    });
    song.song_lanes = vec![lane];
    song
}

/// 拍 16 から先だけ 90 BPM。
fn slower_from_16(song: Song) -> Song {
    with_tempo(song, &[(0.0, 120.0), (16.0, 90.0)], AutomationCurve::Hold)
}

/// クリップが、窓の頭から `beat` 拍後に鳴らす素材の frame。
fn heard(song: &Song, clip: &Clip, beat: f64) -> Option<f64> {
    let tempo = crate::audio_render::TempoMap::from_song(song);
    let (start, _) = clip.content_window();
    song.clip_contents[&clip.content_id].audio_events().expect("audio").iter().find_map(|e| {
        let at = start + beat - e.event_start_in_clip_beats;
        let mut spans = Vec::new();
        let rate = song.media.audio_sources[&e.source_id].sample_rate;
        let visible = clip.content_to_song_beat(e.event_start_in_clip_beats);
        event_wave_spans(e, rate, &tempo, visible, start - e.event_start_in_clip_beats, &mut spans);
        (at >= 0.0 && at < e.event_length_beats).then(|| source_frame_at_beat(&spans, at)).flatten()
    })
}

fn clip(song: &Song, key: ClipKey) -> &Clip {
    song.clip_by_key(key).expect("clip")
}

fn close(what: &str, got: Option<f64>, want: Option<f64>) {
    let (Some(got), Some(want)) = (got, want) else { panic!("{what}: {got:?} / {want:?}") };
    assert!((got - want).abs() <= 40.0, "{what}: {got} / {want}");
}

/// 移調・逆再生・素材のサンプルレート・切れ目の無い Slice。
fn variants() -> Vec<(&'static str, AudioEvent, u32)> {
    let raw = raw_event();
    vec![
        ("raw", raw.clone(), 48_000),
        ("移調", AudioEvent { pitch_semitones: 5.0, ..raw.clone() }, 48_000),
        ("逆再生", AudioEvent { reversed: true, ..raw.clone() }, 48_000),
        ("逆再生 + 移調", AudioEvent { reversed: true, pitch_semitones: -4.0, ..raw.clone() }, 48_000),
        ("44.1 kHz", raw.clone(), 44_100),
        ("slice", AudioEvent { stretch_mode: StretchMode::Slice, ..raw }, 48_000),
    ]
}

/// 1 秒に進む frame (逆再生は負)。
fn rate(e: &AudioEvent, sample_rate: u32) -> f64 {
    let rate = f64::from(sample_rate) * crate::audio_render::pitch_factor(e.pitch_semitones);
    if e.reversed { -rate } else { rate }
}

#[test]
fn 割った後ろの片をテンポの違う所へ動かしても写しても_頭の素材は変わらない() {
    for (what, event, sample_rate) in variants() {
        let per_sec = rate(&event, sample_rate);
        let mut song = slower_from_16(song(event, sample_rate));
        song.settle_raw_marks();
        let back = song.split_clip(A, &[4.0])[1];
        song.settle_raw_marks();
        let head = heard(&song, clip(&song, back), 0.0);
        assert!(head.is_some(), "{what}");
        // セルと、同じ中身を見る写し。
        let cell = Clip { id: 50, start_beat: 0.0, ..clip(&song, back).clone() };
        let copy = Clip { id: 51, start_beat: 30.0, ..cell.clone() };
        song.tracks[0].clips.push(copy);
        song.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip: cell, launch: LaunchSettings::default() }];
        song.clip_by_key_mut(back).expect("片").start_beat = 20.0;
        song.settle_raw_marks();
        let moved = clip(&song, back).clone();
        close(&format!("{what}: 動かした頭"), heard(&song, &moved, 0.0), head);
        close(&format!("{what}: 90 BPM の 1.5 拍 = 1 秒"), heard(&song, &moved, 1.5), head.map(|h| h + per_sec));
        let copy = song.tracks[0].clips.iter().find(|c| c.id == 51).expect("写し");
        close(&format!("{what}: 写した頭"), heard(&song, copy, 0.0), head);
        let cell = &song.tracks[0].session_clips[0].clip;
        let marks = &song.clip_contents[&cell.content_id].audio_events().expect("audio")[1];
        let pos = marks.raw_pos(4.0).expect("印");
        assert!((pos - 2.0 * per_sec.abs()).abs() < 1.0, "{what}: セルの頭 {pos}");
        close(&format!("{what}: 前の片"), heard(&song, clip(&song, A), 2.0), heard(&song, clip(&song, A), 0.0).map(|h| h + per_sec));
    }
}

/// 窓だけで頭を隠したクリップと、同じ中身を別の頭・別のテンポで見る 2 つのクリップ。
#[test]
fn 同じ中身を別の頭から見るクリップは_それぞれの頭を保つ() {
    let mut song = slower_from_16(song(raw_event(), 48_000));
    song.settle_raw_marks();
    let first = Clip { id: 2, start_beat: 8.0, length_beats: 3.0, content_offset_beats: 2.0, ..clip(&song, A).clone() };
    let second = Clip { id: 3, start_beat: 12.0, content_offset_beats: 5.0, ..first.clone() };
    song.tracks[0].clips = vec![first, second];
    song.settle_raw_marks();
    let heads = |song: &Song| song.tracks[0].clips.iter().map(|c| heard(song, c, 0.0)).collect::<Vec<_>>();
    let before = heads(&song);
    // 1 つ目の take はテンポの変わり目をまたぎ、2 つ目は丸ごと遅い所に居る。
    song.tracks[0].clips[0].start_beat = 15.0;
    song.tracks[0].clips[1].start_beat = 40.0;
    for _ in 0..3 {
        song.settle_raw_marks();
    }
    for (i, (got, want)) in heads(&song).into_iter().zip(before.clone()).enumerate() {
        close(&format!("クリップ {i}"), got, want);
    }
    // 2 つ目を先頭のテンポの側に戻しても同じ。
    song.tracks[0].clips[1].start_beat = 0.0;
    song.settle_raw_marks();
    for (got, want) in heads(&song).into_iter().zip(before) {
        close("戻した後", got, want);
    }
}

/// 動かしてすぐ、同じ編集の中で切っても、切り口の素材は動かした先で鳴っている所。
#[test]
fn 動かした直後に切っても_切り口で素材が続く() {
    let mut song = slower_from_16(song(raw_event(), 48_000));
    song.settle_raw_marks();
    song.tracks[0].clips[0].start_beat = 13.0;
    let back = song.split_clip(A, &[18.0])[1];
    song.settle_raw_marks();
    let front = heard(&song, clip(&song, A), 4.9);
    close("0.1 拍後", heard(&song, clip(&song, back), 0.0), front.map(|f| f + 0.1 * 32_000.0));
}

/// 拍の軸を伸ばすと、同じ素材が、伸ばした後の対応する拍に来る。
#[test]
fn 拍の軸を伸ばすと印も付いてくる() {
    let mut song = slower_from_16(song(raw_event(), 48_000));
    song.tracks[0].clips[0].start_beat = 13.0;
    song.settle_raw_marks();
    let content = clip(&song, A).content_id;
    let before = song.clip_contents[&content].audio_events().expect("audio")[0].clone();
    let mut after = before.clone();
    after.scale_beats(0.6);
    for beat in [0.0, 1.0, 2.9, 3.1, 5.0, 8.0] {
        let (a, b) = (before.raw_pos(beat).expect("印"), after.raw_pos(beat * 0.6).expect("印"));
        assert!((a - b).abs() < 0.01, "拍 {beat}: {a} / {b}");
    }
}

#[test]
fn 曲のテンポを変えても_カーブを描いても_頭の素材は変わらない() {
    for (what, event, sample_rate) in variants() {
        let mut song = song(event, sample_rate);
        song.settle_raw_marks();
        let back = song.split_clip(A, &[4.0])[1];
        song.settle_raw_marks();
        let head = heard(&song, clip(&song, back), 0.0);
        song.bpm = 77.0;
        song.rescale_raw_clips_for_bpm(120.0, 77.0);
        song.settle_raw_marks();
        close(&format!("{what}: 曲のテンポ"), heard(&song, clip(&song, back), 0.0), head);
        let mut song = with_tempo(song, &[(0.0, 60.0), (5.0, 170.0), (9.0, 80.0)], AutomationCurve::Linear);
        song.settle_raw_marks();
        close(&format!("{what}: カーブ"), heard(&song, clip(&song, back), 0.0), head);
    }
}

/// 端を take の外まで伸ばす・クロスフェードを掛けると、見えている音は動かず、伸ばした所は素材の続きになる。
#[test]
fn 端を_take_の外まで伸ばしても見えている音は動かない() {
    for (what, event, sample_rate) in variants() {
        let per_sec = rate(&event, sample_rate);
        let ramp = [(0.0, 90.0), (4.0, 150.0), (20.0, 70.0)];
        let mut song = with_tempo(song(event, sample_rate), &ramp, AutomationCurve::Linear);
        song.tracks[0].clips[0].start_beat = 4.0;
        song.settle_raw_marks();
        let content = clip(&song, A).content_id;
        let sound = |song: &Song| [0.5, 3.0, 7.5].map(|b| heard(song, clip(song, A), b));
        let before = sound(&song);
        let Some(ClipContent::Audio(a)) = song.clip_contents.get_mut(&content) else { panic!("audio") };
        let e = &mut a.events[0];
        e.trim_left(-1.0, 0.0, FRAMES, 1e-4, -4.0);
        e.trim_right(1.0, 0.0, FRAMES, 1e-4);
        assert!((e.event_length_beats - 10.0).abs() < 1e-9, "{what}: {}", e.event_length_beats);
        let wide = Clip { start_beat: 3.0, length_beats: 10.0, content_offset_beats: -1.0, ..clip(&song, A).clone() };
        song.tracks[0].clips.push(Clip { id: 9, ..wide });
        for ((got, want), b) in sound(&song).into_iter().zip(before).zip([0.5, 3.0, 7.5]) {
            close(&format!("{what}: 拍 {b}"), got, want);
        }
        let wide = song.tracks[0].clips[1].clone();
        let map = crate::tempo_map::TempoMap::from_song(&song);
        let head = heard(&song, &wide, 0.01);
        close(&format!("{what}: 左の続き"), heard(&song, &wide, 1.5), head.map(|h| h + per_sec * map.seconds_between(3.01, 4.5)));
        close(&format!("{what}: 右の続き"), heard(&song, &wide, 9.9), head.map(|h| h + per_sec * map.seconds_between(3.01, 12.9)));
    }
}

/// 素材の残りより先へは伸びない。
#[test]
fn 伸ばせるのは素材のある所まで() {
    for reversed in [false, true] {
        let mut song = song(AudioEvent { reversed, ..raw_event() }, 48_000);
        song.settle_raw_marks();
        let content = clip(&song, A).content_id;
        let Some(ClipContent::Audio(a)) = song.clip_contents.get_mut(&content) else { panic!("audio") };
        let e = &mut a.events[0];
        let before_head = if reversed { FRAMES - 900_000 } else { 100_000 };
        let room = e.room_before(0.0, FRAMES);
        assert!((room - before_head as f64 / 24_000.0).abs() < 1e-3, "{room}");
        e.trim_left(-1_000.0, 0.0, FRAMES, 1e-4, -1_000.0);
        assert!((e.event_length_beats - 8.0 - room).abs() < 1e-3);
        e.trim_right(1_000.0, 0.0, FRAMES, 1e-4);
        assert_eq!((e.source_start_frames, e.source_end_frames), (0, FRAMES));
        assert!((e.event_length_beats - FRAMES as f64 / 24_000.0).abs() < 1e-3, "{}", e.event_length_beats);
    }
}

/// 同じ所を何度割っても、動かしても、引き直しても、印は増えない。割ったままの 2 片は 1 つに戻る。
#[test]
fn 編集を重ねても印は増えない() {
    let ramp = [(0.0, 60.0), (20.0, 180.0), (40.0, 70.0)];
    let mut song = with_tempo(song(raw_event(), 48_000), &ramp, AutomationCurve::Linear);
    song.settle_raw_marks();
    let marks = |song: &Song| {
        let contents = song.clip_contents.values().filter_map(ClipContent::audio_events);
        contents.flatten().map(|e| e.raw_marks.len()).max().unwrap_or(0)
    };
    let few = marks(&song);
    assert!((2..40).contains(&few), "{few}");
    let head = |song: &Song, key| heard(song, clip(song, key), 0.0);
    let back = song.split_clip(A, &[3.0])[1];
    song.settle_raw_marks();
    let first = head(&song, back);
    for i in 0..200 {
        song.split_clip(A, &[3.0]);
        song.clip_by_key_mut(back).expect("片").start_beat = 3.0 + f64::from(i % 7) * 3.7;
        song.settle_raw_marks();
    }
    assert!(marks(&song) <= few + 12, "{} / {few}", marks(&song));
    close("200 回動かした頭", head(&song, back), first);
    assert!(!song.settle_raw_marks(), "合わせた後は変わらない");

    song.clip_by_key_mut(back).expect("片").start_beat = 3.0;
    song.settle_raw_marks();
    let mut events = song.clip_contents[&clip(&song, back).content_id].audio_events().expect("audio").to_vec();
    assert_eq!(events.len(), 2);
    join_pieces(&mut events);
    assert_eq!(events.len(), 1, "元の所に戻した 2 片は 1 つに戻る");
}

/// 隣に並んでいても素材の続いていない片は、1 つに戻さない。
#[test]
fn 違うテンポの所で割って並べた片はつながない() {
    let mut song = slower_from_16(song(raw_event(), 48_000));
    song.settle_raw_marks();
    let content = clip(&song, A).content_id;
    let mut events = song.clip_contents[&content].audio_events().expect("audio").to_vec();
    let mut pieces = split_pieces(&events.remove(0), [4.0], 0.0);
    pieces[1].raw_marks.iter_mut().for_each(|m| m.pos += 500.0);
    join_pieces(&mut pieces);
    assert_eq!(pieces.len(), 2);
}

/// 移調・逆再生・伸縮の前の詰め直しは、見えている頭の素材を変えない。
#[test]
fn 詰め直しても頭の素材は変わらない() {
    for (what, event, sample_rate) in variants() {
        let mut song = slower_from_16(song(event, sample_rate));
        song.settle_raw_marks();
        let back = song.split_clip(A, &[4.0])[1];
        song.clip_by_key_mut(back).expect("片").start_beat = 20.0;
        song.settle_raw_marks();
        let moved = clip(&song, back).clone();
        let (head, later) = (heard(&song, &moved, 0.0), heard(&song, &moved, 2.0));
        let Some(ClipContent::Audio(a)) = song.clip_contents.get_mut(&moved.content_id) else { panic!("audio") };
        let native = |a: f64, b: f64| (b - a) * 60.0 / 90.0 * f64::from(sample_rate);
        a.events[1].rebase_take(&native);
        assert_eq!(a.events[1].take_head_beats, 0.0);
        song.settle_raw_marks();
        close(&format!("{what}: 頭"), heard(&song, &moved, 0.0), head);
        close(&format!("{what}: 2 拍後"), heard(&song, &moved, 2.0), later);
    }
}

/// 版 59 のファイル (印の欄が無い) として保存し、読み込む。
fn reopened_from_v59(song: &Song) -> Song {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("old.daw");
    crate::project::save(&path, song).expect("保存");
    let mut file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("読む")).expect("JSON");
    file["version"] = 59.into();
    assert!(!file.to_string().contains("raw_marks"), "前提: 版 59 の形");
    std::fs::write(&path, file.to_string()).expect("書く");
    crate::project::load_project(&path).expect("開く").song
}

/// 版 59 のファイルは、隠れた頭を「隠れた拍 × 見えている頭でのテンポ」で読んでいた。開いても、その素材から鳴る。
#[test]
fn 前の版の曲を開いても_頭の素材は変わらない() {
    for (what, event, sample_rate) in variants() {
        let per_sec = rate(&event, sample_rate);
        let mut old = slower_from_16(song(event.clone(), sample_rate));
        // 12 拍目から始まる take を、テンポの変わる 16 拍目で割ってある (窓だけで隠したクリップと、片を見るクリップ)。
        let content = clip(&old, A).content_id;
        let ClipContent::Audio(a) = &old.clip_contents[&content] else { panic!("audio") };
        let mut pieces = split_pieces(&a.events[0], [4.0], 0.0);
        pieces[1].id = 2;
        let halves = old.alloc_content(ClipContent::Audio(AudioContent { events: pieces, next_event_id: 3 }), String::new());
        let base = Clip { length_beats: 4.0, ..clip(&old, A).clone() };
        old.tracks[0].clips = vec![
            Clip { id: 1, start_beat: 16.0, content_offset_beats: 4.0, ..base.clone() },
            Clip { id: 2, start_beat: 30.0, content_offset_beats: 4.0, content_id: halves, ..base.clone() },
            // 頭の隠れていないクリップ。
            Clip { id: 3, start_beat: 40.0, content_id: halves, ..base },
        ];
        let song = reopened_from_v59(&old);
        let start = if event.reversed { 900_000.0 } else { 100_000.0 };
        for (i, hidden_secs) in [(0, 4.0 * 60.0 / 90.0), (1, 4.0 * 60.0 / 90.0), (2, 0.0)] {
            let clip = &song.tracks[0].clips[i];
            close(&format!("{what} {i}"), heard(&song, clip, 0.0), Some(start + per_sec * hidden_secs));
            close(&format!("{what} {i} の 1 秒後"), heard(&song, clip, 1.5), Some(start + per_sec * (hidden_secs + 1.0)));
        }
        // 保存して開き直しても同じ。
        let dir = tempfile::tempdir().expect("tempdir");
        crate::project::save(dir.path().join("new.daw"), &song).expect("保存");
        let mut again = crate::project::load_project(dir.path().join("new.daw")).expect("開く").song;
        assert!(!again.settle_raw_marks(), "{what}");
        for (clip, was) in again.tracks[0].clips.iter().zip(&song.tracks[0].clips) {
            close(&format!("{what} 開き直した {}", clip.id), heard(&again, clip, 0.0), heard(&song, was, 0.0));
        }
    }
}

/// 同じ頭を違うテンポの所で見ている曲は、曲で先にある方に合わせ、数を数える。
#[test]
fn 前の版の曲で同じ頭が別の素材を鳴らしていたら_先にある方に合わせる() {
    let mut old = slower_from_16(song(raw_event(), 48_000));
    let hidden = Clip { length_beats: 2.0, content_offset_beats: 4.0, ..clip(&old, A).clone() };
    old.tracks[0].clips = vec![Clip { id: 2, start_beat: 20.0, ..hidden.clone() }, Clip { id: 1, start_beat: 5.0, ..hidden }];
    assert_eq!(old.clone().adopt_beat_counted_raw_heads(), (1, 1));
    let song = reopened_from_v59(&old);
    for clip in &song.tracks[0].clips {
        close("4 拍 × 120 BPM = 2 秒", heard(&song, clip, 0.0), Some(196_000.0));
    }
    let mut same_tempo = old;
    same_tempo.tracks[0].clips[0].start_beat = 10.0;
    assert_eq!(same_tempo.adopt_beat_counted_raw_heads(), (1, 0));
}
