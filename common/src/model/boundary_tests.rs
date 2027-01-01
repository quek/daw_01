//! 境目の判定: 3 連符のような割り切れない位置は、足し引きの順が違うだけで 1 ulp ずれる。それでも、同じ位置にいる
//! ものは境目の同じ側に落ち、割った片と縮めたクリップは頭のノートを鳴らす。

use super::tests::mk_section;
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

/// オートメーションクリップ 1 つのレーン。
fn mk_lane(target: AutomationTarget, clip: AutomationClip) -> AutomationLane {
    AutomationLane { id: 1, clips: vec![clip], next_clip_id: 2, ..AutomationLane::new(target, -1.0) }
}

/// 拍 `at` から 4 拍ぶん、時間に置くものを全種類持つ曲。
fn song_with_everything_at(at: f64) -> Song {
    let mut song = Song { length_beats: 16.0, ..Song::default() };
    let midi = song.alloc_content(ClipContent::Midi(MidiContent::default()), String::new());
    let curve = song.alloc_content(ClipContent::Automation(AutomationContent::default()), String::new());
    let auto_clip = AutomationClip { id: 1, start_beat: at, length_beats: 4.0, content_id: curve, ..AutomationClip::default() };
    song.tracks = vec![Track {
        id: 1,
        clips: vec![Clip { id: 1, start_beat: at, length_beats: 4.0, content_id: midi, ..Clip::default() }],
        next_clip_id: 2,
        automation_lanes: vec![mk_lane(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), auto_clip.clone())],
        ..Track::default()
    }];
    song.song_lanes = vec![mk_lane(AutomationTarget::SongTempo, auto_clip)];
    song.scale_changes = vec![ScaleChange { beat: at, root: 0, scale: Scale::Major }];
    song.sections = vec![mk_section(1, at, 4.0)];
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
    // 調は次の変化点まで続くので、詰めた後ろにも残る。
    assert_eq!(left, vec![("scale", 4.0), ("shot", 0.0)], "[4, 8) を消した");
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
    song.sections.insert(0, mk_section(2, 0.0, 4.0));
    song.move_section(2, 4.0).expect("前提: 動いた");
    let moved = song.sections.iter().find(|s| s.id == 2).unwrap().start_beat;
    assert!((moved - 4.0).abs() < 1e-9, "動かした帯は拍 4 ({moved})");
    song.sections.retain(|s| s.id == 1);
    let got = starts(&song);
    assert_eq!(got.len(), 6, "消えたものがある {got:?}");
    for (kind, at) in got {
        assert!((0.0..1e-9).contains(&at), "{kind} が {at:?} に居る (期待 0)");
    }
}

/// 曲全体に掛かるクリップ・レーン・コード・調があっても、時間の操作は時間を並べ替えるだけ: 境目をまたぐものは割れて、残った拍
/// には元の拍の中身が来る。割れた片も、写しも、一緒に割れたリンク先も、同じ中身を見るまま。
#[test]
fn 時間を動かしても残った拍の中身は変わらない() {
    /// (操作, 動かした後の拍と、そこへ来る元の拍)。
    type Case = (&'static str, fn(&mut Song) -> Option<Ripple>, &'static [(f64, f64)]);
    // 帯は 1 = [0, 16)、2 = [16, 32)、3 = [32, 64)。
    let cases: [Case; 9] = [
        ("帯 2 を範囲ごと消す", |s| s.delete_section_range(2), &[(8.0, 8.0), (20.0, 36.0), (40.0, 56.0)]),
        ("頭の [0, 24) を消す", |s| s.delete_time_range(0.0, 24.0), &[(0.0, 24.0), (32.0, 56.0)]),
        ("[20, 28) を複製", |s| s.duplicate_time_range(20.0, 28.0), &[(8.0, 8.0), (22.0, 22.0), (30.0, 22.0), (38.0, 30.0), (56.0, 48.0)]),
        ("帯 1 を拍 32 へ複製", |s| s.duplicate_section(1, 32.0), &[(8.0, 8.0), (24.0, 24.0), (40.0, 8.0), (56.0, 40.0)]),
        ("帯 2 を拍 32 へ複製", |s| s.duplicate_section(2, 32.0), &[(8.0, 8.0), (38.0, 22.0), (56.0, 40.0)]),
        ("[20, 28) をカットして貼り戻す", |s| s.cut_time_range(20.0, 28.0).and_then(|(copy, _)| s.paste_time_range(20.0, &copy)), &[(8.0, 8.0), (22.0, 22.0), (30.0, 30.0)]),
        ("帯 2 をカットして貼り戻す", |s| s.cut_time_range(16.0, 32.0).and_then(|(copy, _)| s.paste_time_range(16.0, &copy)), &[(8.0, 8.0), (18.0, 18.0), (22.0, 22.0), (40.0, 40.0)]),
        ("帯 1 を拍 16 へ", |s| s.move_section(1, 16.0), &[(8.0, 24.0), (24.0, 8.0), (40.0, 40.0), (56.0, 56.0)]),
        ("帯 3 を拍 16 へ", |s| s.move_section(3, 16.0), &[(8.0, 8.0), (24.0, 40.0), (40.0, 56.0), (56.0, 24.0)]),
    ];
    // レーンは曲の頭から終わりまで上がり続ける。ノートとコードと調は拍 20 で替わる (写しは、範囲の頭をまたいで鳴っているノートを鳴らさない)。
    let mut base = one_note_song(0.0, 64.0, 0.0, 0.0, 20.0);
    let notes = base.clip_contents.values_mut().next().and_then(ClipContent::notes_mut).unwrap();
    notes.push(Note { id: 2, start_beat: 20.0, duration_beats: 44.0, ..notes[0].clone() });
    let point = |id, time_beat, value| AutomationPoint { id, time_beat, value, curve: AutomationCurve::Linear };
    let ramp = AutomationContent { points: vec![point(1, 0.0, 0.0), point(2, 64.0, 1.0)], next_point_id: 3 };
    let content_id = base.alloc_content(ClipContent::Automation(ramp), String::new());
    let auto_clip = AutomationClip { id: 1, length_beats: 64.0, content_id, ..AutomationClip::default() };
    base.tracks[0].automation_lanes =
        vec![mk_lane(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), auto_clip.clone())];
    base.song_lanes = vec![mk_lane(AutomationTarget::SongTempo, auto_clip)];
    base.tracks.push(Track { id: 2, clips: base.tracks[0].clips.clone(), next_clip_id: 2, ..Track::default() });
    for (start, len, root) in [(0.0, 20.0, 0), (20.0, 44.0, 5)] {
        base.place_chord(ChordEvent::new(start, len, Chord::new(root, ChordKind::Major)));
        base.scale_changes.push(ScaleChange { beat: start, root, scale: Scale::Major });
    }
    base.sections = vec![mk_section(1, 0.0, 16.0), mk_section(2, 16.0, 16.0), mk_section(3, 32.0, 32.0)];
    let at = |song: &Song, beat: f64| {
        let covers = |(start, end)| beat_in_span(beat, start, end);
        let clip = song.tracks[0].clips.iter().find(|c| covers(c.song_window()));
        let lanes = [&song.tracks[0].automation_lanes[0], &song.song_lanes[0]]
            .map(|lane| (crate::automation::lane_value_at(lane, &song.clip_contents, beat) * 64.0).round());
        let harmony = (song.chord_at(beat).map(|c| c.chord.root), song.scale_at(beat).map(|s| s.root));
        let band = song.sections.iter().find(|s| covers((s.start_beat, s.end_beat()))).map(|s| s.name.clone());
        let sounds = sounding(song).iter().any(|&(start, len)| covers((start, start + len)));
        (clip.map(|c| c.song_to_content_beat(beat)), sounds, lanes, harmony, band)
    };
    for (what, edit, beats) in cases {
        let mut song = base.clone();
        edit(&mut song).expect(what);
        for &(to, from) in beats {
            assert_eq!(at(&song, to), at(&base, from), "{what}: 拍 {to} (クリップ, 鳴るか, レーン, コードと調, 帯)");
        }
        let linked = song.tracks.iter().flat_map(|t| &t.clips).all(|c| c.content_id == base.tracks[0].clips[0].content_id);
        assert!(linked, "{what}: リンクが切れた");
    }
}

/// 時間を動かす境目が曲線の途中にあっても、残った拍はどれも元と同じ値で鳴る。差し込んだ空きは既定値、写しは写した所と同じ。
#[test]
fn 時間の境目が曲線の途中でも値は変わらない() {
    use AutomationCurve::{Arc, Hold, Linear, SCurve};
    let mut base = Song { length_beats: 32.0, ..Song::default() };
    let curve = [
        (0.0, 0.2, Linear),
        (3.0, 1.6, Arc { bend: 4.0 }),
        (7.0, 0.1, Arc { bend: -6.0 }),
        (12.0, 1.0, SCurve { bend: 3.0 }),
        (13.0, 0.5, Hold),
        (18.0, 1.9, SCurve { bend: -5.0 }),
        (24.0, 0.0, Linear),
    ];
    let content_id = base.alloc_content(ClipContent::Automation(AutomationContent::from_points(curve)), String::new());
    // 中身の途中から始まるクリップ (拍 2〜14) と、その続きでない同じ中身のクリップ (拍 16〜30)。
    let clips = [(1, 2.0, 12.0, 1.5), (2, 16.0, 14.0, 9.0)].map(|(id, start_beat, length_beats, content_offset_beats)| {
        AutomationClip { id, start_beat, length_beats, content_offset_beats, content_id, ..AutomationClip::default() }
    });
    let lane = |target| AutomationLane { id: 1, clips: clips.to_vec(), next_clip_id: 3, ..AutomationLane::new(target, 0.7) };
    let builtins = [TrackBuiltinParam::Volume, TrackBuiltinParam::Pan];
    base.tracks = vec![Track {
        id: 1,
        automation_lanes: builtins.map(|b| lane(AutomationTarget::TrackBuiltin(b))).to_vec(),
        ..Track::default()
    }];
    for (i, lane) in base.tracks[0].automation_lanes.iter_mut().enumerate() {
        lane.id = i as u32 + 1;
    }
    base.sections = vec![mk_section(1, 0.0, 5.0), mk_section(2, 5.0, 6.25), mk_section(3, 11.25, 20.75)];
    let values = |song: &Song, beat: f64| {
        let lanes = &song.tracks[0].automation_lanes;
        [&lanes[0], &lanes[1]].map(|lane| crate::automation::lane_value_at(lane, &song.clip_contents, beat))
    };
    let same = |what: &str, song: &Song, to: f64, want: [f64; 2]| {
        let got = values(song, to);
        assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9), "{what}: 拍 {to} は {got:?} (期待 {want:?})");
    };
    // 境目ちょうどと、その間。
    let beats = || (0..32 * 16).map(|i| f64::from(i) / 16.0);
    type Case = (&'static str, fn(&mut Song) -> Option<Ripple>, Option<f64>);
    let cases: [Case; 8] = [
        ("曲線の中を消す", |s| s.delete_time_range(3.25, 6.5), None),
        ("クリップの端をまたいで消す", |s| s.delete_time_range(12.0, 19.5), None),
        ("帯 2 を範囲ごと消す", |s| s.delete_section_range(2), None),
        ("曲線の中に空きを差し込む", |s| s.insert_time(9.75, 3.0), None),
        ("曲線の中を複製", |s| s.duplicate_time_range(4.0, 10.5), Some(4.0)),
        ("帯 1 を帯 2 の後ろへ", |s| s.move_section(1, 6.25), None),
        ("帯 3 を頭へ", |s| s.move_section(3, 0.0), None),
        ("帯 2 を頭へ複製", |s| s.duplicate_section(2, 0.0), Some(5.0)),
    ];
    for (what, edit, copied_from) in cases {
        let mut song = base.clone();
        let r = edit(&mut song).expect(what);
        let removed = |beat| matches!(r, Ripple::Delete { a, b } if beat_in_span(beat, a, b));
        for beat in beats().filter(|&beat| !removed(beat)) {
            same(what, &song, r.position(beat), values(&base, beat));
        }
        if let Ripple::Insert { at, len } = r {
            for into in beats().take_while(|&into| into < len) {
                same(what, &song, at + into, copied_from.map_or([0.7; 2], |from| values(&base, from + into)));
            }
        }
        for lane in &song.tracks[0].automation_lanes {
            let mut spans: Vec<_> = lane.clips.iter().map(|c| (c.start_beat, c.start_beat + c.length_beats)).collect();
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            assert!(spans.windows(2).all(|w| at_or_after(w[1].0, w[0].1)), "{what}: 重なった {spans:?}");
        }
    }
    // 切って貼り戻せば、全部の拍が元のまま。
    let mut song = base.clone();
    let (copy, _) = song.cut_time_range(6.0, 17.25).expect("カット");
    song.paste_time_range(6.0, &copy.sanitized().expect("写し")).expect("貼り付け");
    beats().for_each(|beat| same("カットして貼り戻す", &song, beat, values(&base, beat)));
}

/// 曲の頭に差し込んだ時間にも、曲の調が効く。差し込んだ写しが自分の調を持っていれば、写しの間はそちら。
#[test]
fn 曲の頭に時間を差し込んでも調は頭から効く() {
    let key = |beat, root| ScaleChange { beat, root, scale: Scale::Major };
    for (copied, want) in [(vec![], vec![key(0.0, 3)]), (vec![key(0.0, 5)], vec![key(0.0, 5), key(4.0, 3)])] {
        let mut song = Song { scale_changes: vec![key(0.0, 3)], ..Song::default() };
        let copy = TimeRangeCopy { span_beats: 4.0, scale_changes: copied, ..TimeRangeCopy::default() };
        song.paste_time_range(0.0, &copy).unwrap();
        assert_eq!(song.scale_changes, want);
    }
}

/// 時間を消したコードは丸めで 1 ulp 手前へずれる。それでも、同じ拍の変化点から先の調が効く。
#[test]
fn 変化点の拍に居るものには変化点から先の調が効く() {
    let key = |beat, root| ScaleChange { beat, root, scale: Scale::Major };
    let song = Song { scale_changes: vec![key(0.0, 0), key(4.0, 5)], ..Song::default() };
    assert_eq!(song.scale_at(four_from_triplets()).map(|s| s.root), Some(5));
}

/// 曲の中にあった時間は、並べ替えても曲の中に残る。
#[test]
fn 曲の終わりより後ろの帯を頭へ動かすと曲はそのぶん延びる() {
    let mut song = Song { length_beats: 64.0, sections: vec![mk_section(1, 64.0, 8.0)], ..Song::default() };
    song.move_section(1, 0.0).unwrap();
    assert_eq!(song.length_beats, 72.0);
}

/// 調の変化点は、並べ替えても消しても拍の順に並び、効かなくなったものは残らない。
#[test]
fn 時間を動かした後の調の変化点は順に並び余分が無い() {
    let key = |(beat, root)| ScaleChange { beat, root, scale: Scale::Major };
    let base = Song {
        scale_changes: [(0.0, 0), (4.0, 1), (8.0, 2), (12.0, 3)].map(key).to_vec(),
        sections: vec![mk_section(1, 4.0, 4.0), mk_section(2, 8.0, 4.0)],
        ..Song::default()
    };
    let mut song = base.clone();
    song.move_section(1, 8.0).unwrap();
    assert_eq!(song.scale_changes, [(0.0, 0), (4.0, 2), (8.0, 1), (12.0, 3)].map(key));
    assert_eq!(song.sections.iter().map(|s| (s.id, s.start_beat)).collect::<Vec<_>>(), [(2, 4.0), (1, 8.0)]);
    let mut song = base;
    song.delete_time_range(4.0, 8.0).unwrap();
    assert_eq!(song.scale_changes, [(0.0, 0), (4.0, 2), (8.0, 3)].map(key));
}

/// 曲の拍を起点に位相を数えるモジュレーターは、起点に居た中身と一緒に動く。
#[test]
fn モジュレーターの起点も時間と一緒に動く() {
    let lfo = LfoConfig { retrigger: RetriggerMode::FromBeat { anchor_beat: 16.0 }, ..LfoConfig::default() };
    let source = ModSource { id: 1, owner_track_id: 1, color: [1.0; 3], kind: ModSourceKind::Lfo(lfo), enabled: true };
    let mut song = Song { mod_sources: vec![source], ..Song::default() };
    song.insert_time(0.0, 4.0).unwrap();
    assert_eq!(song.mod_sources[0].kind.retrigger_mut().copied(), Some(RetriggerMode::FromBeat { anchor_beat: 20.0 }));
}

/// 壊れたファイルの帯 (長さが 0 以下・曲の頭より前) は開くときに直り、動かしてもクリップが重なったり負の拍へ出たりしない。
#[test]
fn 壊れた帯は開くときに直る() {
    let sections = vec![mk_section(1, 8.0, -4.0), mk_section(2, -2.0, 4.0), mk_section(3, f64::NAN, 4.0)];
    let mut song = Song { sections, ..Default::default() };
    song.normalize_after_load().unwrap();
    assert_eq!(song.sections.iter().map(|s| (s.id, s.start_beat, s.len_beats)).collect::<Vec<_>>(), [(2, 0.0, 2.0)]);
}

/// 写しの範囲からはみ出すクリップ (壊れたクリップボード) は貼らない — 貼り先の後ろの中身を削ってしまう。
#[test]
fn 範囲からはみ出す写しは受け取らない() {
    let clip = |start_beat, length_beats| (1, Clip { start_beat, length_beats, ..Clip::default() });
    let copy = |span_beats| TimeRangeCopy { span_beats, clips: vec![clip(0.0, 4.0), clip(2.0, 100.0)], ..TimeRangeCopy::default() };
    assert_eq!(copy(4.0).sanitized().unwrap().clips.len(), 1);
    assert_eq!(copy(1e300).sanitized(), None);
}

/// 落とし先でノートの割れるクリップが、動かす側のクリップと中身を共有していても、動かした側のノートは割れない。
#[test]
fn セクションの移動は動かした側のノートを割らない() {
    // 拍 2..6 にノートのあるクリップ [0, 8) と、そのリンク [8, 16)。リンクの方を拍 4 へ動かす。
    let mut song = one_note_song(0.0, 8.0, 0.0, 2.0, 4.0);
    let linked = Clip { id: 0, start_beat: 8.0, ..song.tracks[0].clips[0].clone() };
    song.place_clip(1, linked);
    song.sections = vec![mk_section(1, 8.0, 8.0)];
    song.move_section(1, 4.0).unwrap();
    assert_eq!(sounding(&song), [(2.0, 2.0), (6.0, 4.0), (12.0, 2.0)]);
}

/// 差し込む所で割れたクリップが、割れないリンク先と中身を分けることになっても、複製は写し元とつながる。
#[test]
fn 複製は写し元のクリップとリンクする() {
    let mut song = one_note_song(0.0, 8.0, 0.0, 0.0, 8.0);
    let linked = Clip { id: 0, start_beat: 16.0, ..song.tracks[0].clips[0].clone() };
    song.place_clip(1, linked);
    song.duplicate_time_range(0.0, 4.0).unwrap();
    let content_at = |beat: f64| song.tracks[0].clips.iter().find(|c| c.start_beat == beat).unwrap().content_id;
    assert_ne!(content_at(0.0), content_at(20.0), "前提: 割れないリンク先とは中身が分かれた");
    assert_eq!([4.0, 8.0].map(content_at), [content_at(0.0); 2], "複製と、後ろの片");
}

/// 写した範囲の中へ貼っても、割れるノートが無ければ元と貼ったものはリンクしたまま。窓の外に隠れたノートは割れない。
#[test]
fn 隠れたノートだけが貼り先をまたぐならリンクは切れない() {
    // (ノートの頭, 鳴るノートが割れるか)。クリップは中身の 2..8 を見る。拍 3 (中身の拍 5) へ全体を貼る。
    for (note_at, splits) in [(0.0, false), (2.0, true)] {
        let mut song = one_note_song(0.0, 6.0, 2.0, note_at, 6.0);
        let copy = song.copy_time_range(0.0, 6.0).unwrap();
        song.paste_time_range(3.0, &copy).unwrap();
        let content_at = |beat: f64| song.tracks[0].clips.iter().find(|c| c.start_beat == beat).unwrap().content_id;
        assert_eq!(content_at(0.0), content_at(9.0), "ノートの頭 {note_at}: 割れた片どうし");
        assert_eq!(content_at(0.0) == content_at(3.0), !splits, "ノートの頭 {note_at}: 元と貼ったもの");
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
        muted: false,
        probability: 100, feel: Default::default(),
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

/// 切り口を鳴らすのに切らないリンク先があるときだけ、割る側が中身を分ける。リンク先の鳴り方はどの場合も変わらない。
#[test]
fn 割っても切り口を鳴らさないリンク先とは中身を分けない() {
    // クリップ 1 = 8 拍のノートを見る [0, 8)。拍 4 で割る。クリップ 2 は拍 16 に置いたリンク先。
    let cases = [
        ("同じ窓", (0.0, 8.0), false, false),
        ("同じ窓で、一緒に割る", (0.0, 8.0), true, true),
        ("切り口より手前だけの窓", (0.0, 4.0), false, true),
        ("切り口から後ろの窓", (4.0, 4.0), false, false),
        ("切り口より後ろだけの窓", (5.0, 3.0), false, true),
    ];
    let key = |clip_id| ClipKey { track_id: 1, clip_id };
    for (what, (content_offset_beats, length_beats), together, shared) in cases {
        let mut song = one_note_song(0.0, 8.0, 0.0, 0.0, 8.0);
        let first = song.tracks[0].clips[0].clone();
        song.place_clip(1, Clip { id: 2, start_beat: 16.0, content_offset_beats, length_beats, ..first });
        let linked = |song: &Song| sounding(song).into_iter().filter(|(at, _)| *at >= 16.0).collect::<Vec<_>>();
        let before = linked(&song);

        let mut cuts = vec![(key(1), vec![4.0])];
        cuts.extend(together.then(|| (key(2), vec![20.0])));
        let split = song.split_clips(&cuts);

        assert!(split.len() == cuts.len() && split.iter().all(|pieces| pieces.len() == 2), "{what}: {split:?}");
        let content = |key| song.clip_by_key(key).unwrap().content_id;
        assert_eq!(content(split[0][0]), content(split[0][1]), "{what}: 片どうしは同じ中身");
        assert_eq!(content(key(1)) == content(key(2)), shared, "{what}");
        if !together {
            assert_eq!(linked(&song), before, "{what}: リンク先の鳴り方");
        }
    }
}

/// 左端を縮めて頭が隠れ、鳴っていなかったノートは、割っても時間を動かしても鳴り出さない。隣の鳴っているノートは切れる。
#[test]
fn 頭の隠れたノートは割っても鳴り出さない() {
    type Case = (&'static str, fn(&mut Song), &'static [(f64, f64)]);
    let edits: [Case; 7] = [
        ("割る", |s| assert_eq!(s.split_clip(ClipKey { track_id: 1, clip_id: 1 }, &[3.0]).len(), 2), &[(1.0, 2.0), (3.0, 2.0)]),
        ("差し込む", |s| assert!(s.insert_time(3.0, 1.0).is_some()), &[(1.0, 2.0), (4.0, 2.0)]),
        ("複製する", |s| assert!(s.duplicate_time_range(2.0, 3.0).is_some()), &[(1.0, 2.0), (4.0, 2.0)]),
        ("手前を消す", |s| assert!(s.delete_time_range(2.0, 3.0).is_some()), &[(1.0, 1.0), (2.0, 2.0)]),
        ("貼る", |s| assert!(s.copy_time_range(0.0, 1.0).and_then(|c| s.paste_time_range(3.0, &c)).is_some()), &[(1.0, 2.0), (4.0, 2.0)]),
        ("セクションを動かす", |s| assert!(with_section(s, 3.0).move_section(1, 0.0).is_some()), &[(0.0, 1.0), (2.0, 2.0), (4.0, 1.0)]),
        ("セクションごと消す", |s| assert!(with_section(s, 2.0).delete_section_range(1).is_some()), &[(1.0, 1.0), (2.0, 2.0)]),
    ];
    // 窓は中身の [2, 8)。拍 0 から 8 拍のノートは頭が隠れていて、中身の拍 3 から 4 拍のノートだけが鳴る。
    let mut base = one_note_song(0.0, 6.0, 2.0, 0.0, 8.0);
    let notes = base.clip_contents.values_mut().next().and_then(ClipContent::notes_mut).unwrap();
    notes.push(Note { id: 2, start_beat: 3.0, duration_beats: 4.0, ..notes[0].clone() });
    if let Some(ClipContent::Midi(m)) = base.clip_contents.values_mut().next() {
        m.next_note_id = 3;
    }
    for (what, edit, want) in edits {
        let mut song = base.clone();
        edit(&mut song);
        assert_eq!(sounding(&song), want, "{what}");
    }

    // 左のクリップのノートが、同じ中身を見る右のクリップまで伸びている。右をさらに割っても、右は無音のまま。
    let mut song = one_note_song(0.0, 4.0, 0.0, 0.0, 8.0);
    let right = Clip { id: 2, start_beat: 4.0, content_offset_beats: 4.0, ..song.tracks[0].clips[0].clone() };
    song.tracks[0].clips.push(right);
    song.tracks[0].next_clip_id = 3;
    type Edit = (&'static str, fn(&mut Song));
    let edits: [Edit; 5] = [
        ("割る", |s| assert_eq!(s.split_clip(ClipKey { track_id: 1, clip_id: 2 }, &[6.0]).len(), 2)),
        ("差し込む", |s| assert!(s.insert_time(6.0, 1.0).is_some())),
        ("複製する", |s| assert!(s.duplicate_time_range(6.0, 7.0).is_some())),
        ("消す", |s| assert!(s.delete_time_range(6.0, 7.0).is_some())),
        ("セクションごと消す", |s| assert!(with_section(s, 6.0).delete_section_range(1).is_some())),
    ];
    for (what, edit) in edits {
        let mut song = song.clone();
        edit(&mut song);
        assert_eq!(sounding(&song), [(0.0, 4.0)], "右の片を{what}");
    }
}

/// 拍 `at` から 1 拍の帯 1 だけを置く。
fn with_section(song: &mut Song, at: f64) -> &mut Song {
    song.sections = vec![mk_section(1, at, 1.0)];
    song
}

#[test]
fn 三連符の線で割っても跨いだノートは切れ目なく鳴る() {
    for (start, offset, cut) in triplet_windows() {
        let mut song = one_note_song(start, 10.0, offset, offset, 10.0);
        song.split_clips_at(&[cut]);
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
