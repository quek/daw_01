//! 境目の判定: 3 連符のような割り切れない位置は、足し引きの順が違うだけで 1 ulp ずれる。それでも、同じ位置にいる
//! ものは境目の同じ側に落ち、割った片と縮めたクリップは頭のノートを鳴らす。

use super::*;
use crate::scale::{Scale, ScaleChange};

/// 3 連符 1 つぶん。
const T: f64 = 1.0 / 3.0;

/// 拍 4 のはずの位置。3 連符 1 つぶん後ろに置いてから、手前の 3 連符 1 つを時間ごと消すとここへ来る。
fn four_from_triplets() -> f64 {
    let at = (4.0 + T) - T;
    assert!(at < 4.0 && 4.0 - at < 1e-15, "前提: 丸めで 1 ulp 手前へずれる ({at:?})");
    at
}

/// 拍 `at` から 4 拍ぶん、時間に置くものを全種類持つ曲。
fn song_with_everything_at(at: f64) -> Song {
    let mut song = Song { length_beats: 16.0, ..Song::default() };
    let midi = song.alloc_content(ClipContent::Midi(MidiContent::default()), String::new());
    let curve = song.alloc_content(ClipContent::Automation(AutomationContent::default()), String::new());
    let auto_clip = AutomationClip { id: 1, start_beat: at, length_beats: 4.0, content_id: curve, ..AutomationClip::default() };
    let lane = |target, clip: &AutomationClip| AutomationLane {
        id: 1,
        clips: vec![clip.clone()],
        next_clip_id: 2,
        ..AutomationLane::new(target, 0.0)
    };
    song.tracks = vec![Track {
        id: 1,
        clips: vec![Clip { id: 1, start_beat: at, length_beats: 4.0, content_id: midi, ..Clip::default() }],
        next_clip_id: 2,
        automation_lanes: vec![lane(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), &auto_clip)],
        ..Track::default()
    }];
    song.song_lanes = vec![lane(AutomationTarget::SongTempo, &auto_clip)];
    song.scale_changes = vec![ScaleChange { beat: at, root: 0, scale: Scale::Major }];
    song.sections = vec![Section { id: 1, name: "A".into(), color: [0.5; 3], start_beat: at, len_beats: 4.0 }];
    song.chords = vec![ChordEvent { id: 1, ..ChordEvent::new(at, 4.0, Chord::default()) }];
    song.camera.shots = vec![Shot { id: 1, start_beat: at, name: String::new(), look: ShotLook::default() }];
    song.ids.next_shot_id = 10;
    song
}

/// 時間に置いたものの開始拍 (種類の名前つき)。
fn starts(song: &Song) -> Vec<(&'static str, f64)> {
    let t = &song.tracks[0];
    let mut all: Vec<(&'static str, f64)> = Vec::new();
    all.extend(t.clips.iter().map(|c| ("clip", c.start_beat)));
    all.extend(t.automation_lanes[0].clips.iter().map(|c| ("track automation", c.start_beat)));
    all.extend(song.song_lanes[0].clips.iter().map(|c| ("song automation", c.start_beat)));
    all.extend(song.scale_changes.iter().map(|s| ("scale", s.beat)));
    all.extend(song.sections.iter().map(|s| ("section", s.start_beat)));
    all.extend(song.chords.iter().map(|c| ("chord", c.start_beat)));
    all.extend(song.camera.shots.iter().map(|s| ("shot", s.start_beat)));
    all
}

fn assert_all_at(label: &str, song: &Song, want: f64) {
    let got = starts(song);
    assert_eq!(got.len(), 7, "{label}: 消えたものがある {got:?}");
    for (kind, at) in got {
        assert!((at - want).abs() < 1e-9, "{label}: {kind} が {at} に居る (期待 {want})");
    }
}

#[test]
fn 時間を消しても境目にいるものは消えず一緒に詰まる() {
    let mut song = song_with_everything_at(four_from_triplets());
    song.delete_time_range(0.0, 4.0).unwrap();
    assert_all_at("[0, 4) を消した", &song, 0.0);
}

#[test]
fn 時間を消すと境目から始まるものが全部消える() {
    let mut song = song_with_everything_at(four_from_triplets());
    song.camera.shots.insert(0, Shot { id: 2, start_beat: 0.0, name: String::new(), look: ShotLook::default() });
    song.delete_time_range(4.0, 8.0).unwrap();
    let left = starts(&song);
    assert_eq!(left, vec![("shot", 0.0)], "[4, 8) を消した");
}

#[test]
fn 時間を差し込むと境目から始まるものが全部後ろへ動く() {
    let mut song = song_with_everything_at(four_from_triplets());
    song.insert_time(4.0, 4.0).unwrap();
    assert_all_at("拍 4 に 4 拍差し込んだ", &song, 8.0);
}

#[test]
fn 時間の写しは境目から始まるものを持ち手前の範囲の写しは持たない() {
    let song = song_with_everything_at(four_from_triplets());
    let kinds = |c: &TimeRangeCopy| {
        [c.clips.len(), c.automation.len(), c.scale_changes.len(), c.sections.len(), c.chords.len()]
    };
    let copy = song.copy_time_range(4.0, 8.0).unwrap();
    assert_eq!(kinds(&copy), [1, 2, 1, 1, 1], "[4, 8)");
    assert_eq!(kinds(&copy.sanitized().unwrap()), [1, 2, 1, 1, 1], "クリップボードを通しても落ちない");
    assert_eq!(kinds(&song.copy_time_range(0.0, 4.0).unwrap()), [0, 0, 0, 0, 0], "[0, 4)");
}

#[test]
fn セクションを動かすと隣の帯と中身が一緒に詰まる() {
    // 帯 1 = [0, 4)、帯 2 = 拍 4 から (1 ulp 手前) に中身つき。帯 1 を後ろへ動かすと、帯 2 と中身は頭へ詰まる。
    let mut song = song_with_everything_at(four_from_triplets());
    song.camera.shots.clear();
    song.sections.insert(0, Section { id: 2, name: "B".into(), color: [0.5; 3], start_beat: 0.0, len_beats: 4.0 });
    assert!(!song.move_section(2, 4.0).is_empty(), "前提: 動いた");
    let moved = song.sections.iter().find(|s| s.id == 2).unwrap().start_beat;
    assert!((moved - 4.0).abs() < 1e-9, "動かした帯は拍 4 ({moved})");
    song.sections.retain(|s| s.id == 1);
    let got = starts(&song);
    assert_eq!(got.len(), 6, "消えたものがある {got:?}");
    for (kind, at) in got {
        assert!(at.abs() < 1e-9, "{kind} が {at} に居る (期待 0)");
    }
}

/// `at` から `len` 拍のノート 1 つを、窓 `offset` で見るクリップ 1 つの曲。
fn one_note_song(clip_start: f64, clip_len: f64, offset: f64, at: f64, len: f64) -> Song {
    let mut song = Song::default();
    let note = Note {
        id: 1,
        start_beat: at,
        duration_beats: len,
        pitch: 60,
        velocity: 100,
        lyric: None,
        muted: false,
        probability: 100,
    };
    let midi = MidiContent { notes: vec![note], next_note_id: 2, ..MidiContent::default() };
    let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
    let clip = Clip {
        id: 1,
        start_beat: clip_start,
        length_beats: clip_len,
        content_offset_beats: offset,
        content_id,
        ..Clip::default()
    };
    song.tracks = vec![Track { id: 1, clips: vec![clip], next_clip_id: 2, ..Track::default() }];
    song
}

/// 曲の中で鳴る `(開始拍, 長さ)` (開始拍順)。
fn sounding(song: &Song) -> Vec<(f64, f64)> {
    let mut all: Vec<(f64, f64)> = Vec::new();
    for clip in &song.tracks[0].clips {
        let notes = song.clip_contents[&clip.content_id].notes().unwrap();
        all.extend(notes.iter().filter_map(|n| Some((clip.content_to_song_beat(n.start_beat), clip.sounding_note_len(n)?))));
    }
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    all
}

#[test]
fn 三連符の線で割っても跨いだノートは切れ目なく鳴る() {
    for (start, offset, cut) in triplet_windows() {
        let mut song = one_note_song(start, 10.0, offset, offset, 10.0);
        song.split_clips_at(cut);
        let got = sounding(&song);
        let label = format!("clip {start} 窓 {offset} を {cut} で割った: {got:?}");
        assert_eq!(got.len(), 2, "{label}");
        assert!((got[0].0 - start).abs() < 1e-9 && (got[0].0 + got[0].1 - cut).abs() < 1e-9, "{label}");
        assert!((got[1].0 - cut).abs() < 1e-9 && (got[1].0 + got[1].1 - (start + 10.0)).abs() < 1e-9, "{label}");
    }
}

#[test]
fn 三連符の線まで縮めても頭のノートは鳴り手前のノートは鳴らない() {
    for (start, offset, cut) in triplet_windows() {
        // ノートは切り口ちょうど (3 連符の格子の上) から始まる。
        let steps = ((cut - start) / T).round();
        let at = ((offset / T).round() + steps) / 3.0;
        let label = format!("clip {start} 窓 {offset} の、拍 {cut} から始まるノート");

        let mut song = one_note_song(start, 10.0, offset, at, 1.0);
        song.tracks[0].clips[0].trim_to(cut, start + 10.0);
        assert_eq!(sounding(&song).len(), 1, "{label}: 左端を切り口まで縮めた");

        let mut song = one_note_song(start, 10.0, offset, at, 1.0);
        song.tracks[0].clips[0].trim_to(start, cut);
        assert_eq!(sounding(&song).len(), 0, "{label}: 右端を切り口まで縮めた");
    }
}

/// `(クリップの開始拍, 窓の頭, 切り口)`。どれも 3 連符の格子の上。
fn triplet_windows() -> impl Iterator<Item = (f64, f64, f64)> {
    (0..24).flat_map(|s| {
        (0..12).flat_map(move |o| {
            (1..24).map(move |c| {
                let start = f64::from(s) / 3.0;
                (start, f64::from(o) / 3.0, start + f64::from(c) / 3.0)
            })
        })
    })
}
