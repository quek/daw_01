//! 元の速さで読む音声の頭の素材: 動かしても、テンポを変えても、見えている頭の素材は変わらず、そこから先はその場所のテンポで進む。
//! 隣り合う片は継ぎ目で飛ばない。乱数で作った操作の列での性質は `raw_heads_props`。

use super::*;
use crate::audio_render::{event_wave_spans, source_frame_at_beat};

const A: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
pub(super) const FRAMES: u64 = 2_000_000;

pub(super) fn raw_event() -> AudioEvent {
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
pub(super) fn song(event: AudioEvent, sample_rate: u32) -> Song {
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
pub(super) fn with_tempo(mut song: Song, points: &[(f64, f64)], curve: AutomationCurve) -> Song {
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

/// クリップの event (content の拍の区間) と、描く波形。
pub(super) struct Drawn(Vec<((f64, f64), Vec<crate::audio_render::WaveSpan>)>);

impl Drawn {
    pub(super) fn of(song: &Song, tempo: &crate::audio_render::TempoMap<'_>, clip: &Clip) -> Self {
        let draw = |e: &AudioEvent| {
            let mut spans = Vec::new();
            let rate = song.media.audio_sources[&e.source_id].sample_rate;
            event_wave_spans(e, rate, tempo, clip.content_to_song_beat(e.event_start_in_clip_beats), clip.raw_anchor(e), &mut spans);
            ((e.event_start_in_clip_beats, e.event_start_in_clip_beats + e.event_length_beats), spans)
        };
        Self(song.clip_contents[&clip.content_id].audio_events().expect("audio").iter().map(draw).collect())
    }

    /// content の拍 `beat` で鳴る素材の frame。
    pub(super) fn at(&self, beat: f64) -> Option<f64> {
        self.0.iter().filter(|((a, b), _)| (*a..*b).contains(&beat)).find_map(|((a, _), spans)| source_frame_at_beat(spans, beat - a))
    }
}

/// クリップが、窓の頭から `beat` 拍後に鳴らす素材の frame。
pub(super) fn heard(song: &Song, clip: &Clip, beat: f64) -> Option<f64> {
    Drawn::of(song, &crate::audio_render::TempoMap::from_song(song), clip).at(clip.content_window().0 + beat)
}

/// 編集する曲。編集のたびに錨を合わせる (`SongDoc` と同じ)。
pub(super) struct Doc {
    pub(super) song: Song,
    watch: RawHeadsWatch,
}

impl Doc {
    pub(super) fn new(song: Song) -> Self {
        let mut doc = Self { song, watch: RawHeadsWatch::default() };
        doc.settle();
        doc
    }

    pub(super) fn settle(&mut self) -> bool {
        self.song.settle_raw_heads(&mut self.watch)
    }

    /// 1 回の編集。
    pub(super) fn edit<R>(&mut self, f: impl FnOnce(&mut Song) -> R) -> R {
        let out = f(&mut self.song);
        self.settle();
        out
    }

    fn heard(&self, key: ClipKey, beat: f64) -> Option<f64> {
        heard(&self.song, clip(&self.song, key), beat)
    }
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

/// 拍 4 で割った曲と、後ろの片。
fn split_at_4(song: Song) -> (Doc, ClipKey) {
    let mut doc = Doc::new(song);
    let back = doc.edit(|s| s.split_clip(A, &[4.0]))[1];
    (doc, back)
}

fn draw_tempo(doc: &mut Doc, points: &[(f64, f64)], curve: AutomationCurve) {
    doc.edit(|s| *s = with_tempo(std::mem::take(s), points, curve));
}

/// 続きだった片が離れる編集はどれも、そのとき鳴っていた位置を、離れた片の錨として残す。後でテンポを変えても動かない。
#[test]
fn 離れた片は_鳴っていた所を自分の錨にする() {
    type Break = fn(&mut Song, ClipKey) -> ClipKey;
    let breaks: [(&str, Break); 6] = [
        ("後ろの片だけを写す", |s, back| {
            let copy = Clip { id: 60, start_beat: 30.0, ..clip(s, back).clone() };
            s.tracks[0].clips.push(copy);
            ClipKey { clip_id: 60, ..back }
        }),
        ("後ろの片を動かす", |s, back| {
            s.clip_by_key_mut(back).expect("片").start_beat = 9.0;
            back
        }),
        ("前の片を消す", |s, back| {
            s.tracks[0].clips.retain(|c| c.id == back.clip_id);
            back
        }),
        ("前の片を動かす", |s, back| {
            s.clip_by_key_mut(A).expect("片").start_beat = 20.0;
            back
        }),
        ("間に別のクリップを割り込ませる", |s, back| {
            let other = Clip { id: 61, start_beat: 3.0, length_beats: 1.0, content_id: s.alloc_content(ClipContent::default(), String::new()), ..Clip::default() };
            s.place_clip(1, other);
            back
        }),
        ("前の片の終わりを縮める", |s, back| {
            s.trim_clip(A, |c| c.length_beats = 3.0);
            back
        }),
    ];
    for (what, event, sample_rate) in variants() {
        for (name, separate) in breaks {
            let ramp = with_tempo(song(event.clone(), sample_rate), &[(0.0, 90.0), (30.0, 150.0)], AutomationCurve::Linear);
            let (mut doc, back) = split_at_4(ramp);
            let head = doc.heard(back, 0.0);
            assert!(head.is_some(), "{what}");
            let apart = doc.edit(|s| separate(s, back));
            close(&format!("{what} {name}"), doc.heard(apart, 0.0), head);
            draw_tempo(&mut doc, &[(0.0, 170.0), (6.0, 60.0)], AutomationCurve::Hold);
            close(&format!("{what} {name} + テンポ"), doc.heard(apart, 0.0), head);
        }
    }
}

/// 離していない片は、テンポを変えても継ぎ目で続く。前の片の続きの片を、一緒に動かしても写しても同じ。
#[test]
fn 続いている片は_テンポを変えても継ぎ目で飛ばない() {
    for (what, event, sample_rate) in variants() {
        let (mut doc, back) = split_at_4(song(event, sample_rate));
        draw_tempo(&mut doc, &[(0.0, 170.0), (6.0, 60.0)], AutomationCurve::Linear);
        let seam = |doc: &Doc, a: ClipKey, b: ClipKey| {
            let want = doc.heard(a, 3.999).zip(doc.heard(a, 3.998)).map(|(x, y)| x + (x - y));
            close(what, doc.heard(b, 0.0), want);
        };
        seam(&doc, A, back);
        doc.edit(|s| {
            for (id, key) in [(60, A), (61, back)] {
                let from = clip(s, key).clone();
                s.tracks[0].clips.push(Clip { id, start_beat: from.start_beat + 30.0, ..from });
            }
            s.tracks[0].clips.iter_mut().filter(|c| c.id < 60).for_each(|c| c.start_beat += 3.0);
        });
        seam(&doc, A, back);
        seam(&doc, ClipKey { track_id: 1, clip_id: 60 }, ClipKey { track_id: 1, clip_id: 61 });
    }
}

/// クリップボードで運ぶ写し: 並べて写した 2 片は、別の曲のテンポの違う所へ貼っても続く。後ろの片だけなら、頭の素材を保つ。
#[test]
fn 写して別の曲へ貼っても_続きは続き_頭は頭のまま() {
    for (what, event, sample_rate) in variants() {
        let (doc, back) = split_at_4(with_tempo(song(event.clone(), sample_rate), &[(0.0, 90.0), (8.0, 150.0)], AutomationCurve::Linear));
        let head = doc.heard(back, 0.0);
        let copy = |key: ClipKey| {
            let mut copy = clip(&doc.song, key).clone();
            doc.song.raw_head_carrier().carry(key, &mut copy);
            // クリップボードは JSON を通る。
            serde_json::from_str::<Clip>(&serde_json::to_string(&copy).expect("JSON")).expect("写し")
        };
        for both in [true, false] {
            let mut other = Doc::new(slower_from_16(song(event.clone(), sample_rate)));
            let content = doc.song.clip_contents[&clip(&doc.song, A).content_id].clone();
            other.edit(|s| {
                let content_id = s.alloc_content(content, String::new());
                let keys = if both { vec![A, back] } else { vec![back] };
                for (id, key) in (70..).zip(keys) {
                    let copy = copy(key);
                    s.tracks[0].clips.push(Clip { id, content_id, start_beat: copy.start_beat + 14.0, ..copy });
                }
            });
            let last = ClipKey { track_id: 1, clip_id: if both { 71 } else { 70 } };
            if both {
                let front = other.heard(ClipKey { clip_id: 70, ..last }, 3.9999);
                close(&format!("{what} 並べて貼った継ぎ目"), other.heard(last, 0.0), front);
            } else {
                close(&format!("{what} 後ろだけ"), other.heard(last, 0.0), head);
            }
            assert!(other.song.tracks[0].clips.iter().flat_map(|c| &c.raw_heads).all(|h| !matches!(h.place, RawPlace::Carried { .. })), "置いたら運ぶ印は消える");
        }
    }
}

/// アレンジとセルの間を往復しても、頭の素材は変わらない。セルの中の継ぎ目も続く。
#[test]
fn セルとアレンジの間を運んでも頭の素材は変わらない() {
    for (what, event, sample_rate) in variants() {
        let ramp = with_tempo(song(event, sample_rate), &[(0.0, 90.0), (8.0, 150.0)], AutomationCurve::Linear);
        let (mut doc, back) = split_at_4(ramp);
        // 中でも割ってある。
        doc.edit(|s| s.cut_clip_contents(&[(back, vec![6.0])]));
        let heads = [0.0, 2.0].map(|b| doc.heard(back, b));
        doc.edit(|s| {
            let clip = Clip { start_beat: 0.0, ..clip(s, back).clone() };
            s.tracks[0].clips.clear();
            s.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip, launch: LaunchSettings::default() }];
        });
        let cell = doc.song.tracks[0].session_clips[0].clip.clone();
        assert_eq!(cell.raw_heads.len(), 2, "{what}");
        let (start, _) = cell.content_window();
        let content = &doc.song.clip_contents[&cell.content_id].audio_events().expect("audio")[1];
        let pos = |e: &AudioEvent, frame: f64| if e.reversed { e.source_end_frames as f64 - 1.0 - frame } else { e.source_start_frames as f64 + frame };
        let (beat, at) = cell.raw_anchor(content).expect("錨");
        assert!((beat - start).abs() < 1e-9, "{what}");
        close(&format!("{what}: セルの頭"), Some(pos(content, at)), heads[0]);
        doc.edit(|s| {
            let clip = Clip { id: 80, start_beat: 20.0, ..s.tracks[0].session_clips.remove(0).clip };
            s.tracks[0].clips.push(clip);
        });
        let key = ClipKey { track_id: 1, clip_id: 80 };
        close(&format!("{what}: アレンジへ戻した頭"), doc.heard(key, 0.0), heads[0]);
        close(&format!("{what}: 中の継ぎ目"), doc.heard(key, 2.0), doc.heard(key, 1.9999));
    }
}

/// 動かしてすぐ、同じ編集の中で切っても、切り口の素材は動かした先で鳴っている所。
#[test]
fn 動かした直後に切っても_切り口で素材が続く() {
    let mut doc = Doc::new(slower_from_16(song(raw_event(), 48_000)));
    let back = doc.edit(|s| {
        s.tracks[0].clips[0].start_beat = 13.0;
        s.split_clip(A, &[18.0])[1]
    });
    let front = doc.heard(A, 4.9);
    close("0.1 拍後", doc.heard(back, 0.0), front.map(|f| f + 0.1 * 32_000.0));
}

/// 逆の順: 同じ編集の中で切って、後ろの片だけをテンポの違う所へ動かしても、切り口の素材から鳴る。
#[test]
fn 切った直後に動かしても_切り口の素材から鳴る() {
    for (what, event, sample_rate) in variants() {
        let mut doc = Doc::new(slower_from_16(song(event, sample_rate)));
        let want = doc.heard(A, 5.0);
        let back = doc.edit(|s| {
            let back = s.split_clip(A, &[clip(s, A).start_beat + 5.0])[1];
            s.clip_by_key_mut(back).expect("片").start_beat = 20.0;
            back
        });
        close(what, doc.heard(back, 0.0), want);
    }
}

/// 端を take の外まで伸ばすと、見えている音は動かず、伸ばした所は素材の続きになる。割ってあっても、割っていないのと同じ。
#[test]
fn 端を_take_の外まで伸ばしても見えている音は動かない() {
    for (what, event, sample_rate) in variants() {
        for cut in [false, true] {
            let ramp = [(0.0, 90.0), (4.0, 150.0), (20.0, 70.0)];
            let mut doc = Doc::new(with_tempo(song(event.clone(), sample_rate), &ramp, AutomationCurve::Linear));
            doc.edit(|s| {
                s.tracks[0].clips[0].start_beat = 4.0;
                if cut {
                    s.cut_clip_contents(&[(A, vec![3.0])]);
                }
            });
            let beats = [0.5, 2.9, 3.1, 7.5];
            let before = beats.map(|b| doc.heard(A, b));
            doc.edit(|s| {
                s.clip_by_key_mut(A).expect("クリップ").content_offset_beats = -1.0;
                let clip = s.clip_by_key_mut(A).expect("クリップ");
                (clip.start_beat, clip.length_beats) = (3.0, 9.0);
                s.trim_audio_event(A, 0, TakeEdge::Head, -1.0, 1e-4);
                s.trim_audio_event(A, usize::from(cut), TakeEdge::Tail, 1.0, 1e-4);
            });
            assert!((clip(&doc.song, A).length_beats - 10.0).abs() < 1e-9, "{what}");
            for (b, want) in beats.into_iter().zip(before) {
                close(&format!("{what} {cut}: 拍 {b}"), doc.heard(A, b + 1.0), want);
            }
            let map = crate::tempo_map::TempoMap::from_song(&doc.song);
            let (head, per_sec) = (doc.heard(A, 0.01), rate(&event, sample_rate));
            for b in [1.5, 9.9] {
                close(&format!("{what} {cut}: 伸ばした所 {b}"), doc.heard(A, b), head.map(|h| h + per_sec * map.seconds_between(3.01, 3.0 + b)));
            }
            // 伸ばした後でテンポを変えても、継ぎ目は飛ばない。
            draw_tempo(&mut doc, &[(0.0, 60.0), (9.0, 170.0)], AutomationCurve::Hold);
            close(&format!("{what} {cut}: 継ぎ目"), doc.heard(A, 4.0), doc.heard(A, 3.9999));
        }
    }
}

/// 素材の残りより先へは伸びない。
#[test]
fn 伸ばせるのは素材のある所まで() {
    for reversed in [false, true] {
        let mut doc = Doc::new(song(AudioEvent { reversed, ..raw_event() }, 48_000));
        doc.edit(|s| {
            s.trim_audio_event(A, 0, TakeEdge::Tail, 1_000.0, 1e-4);
            let clip = s.clip_by_key_mut(A).expect("クリップ");
            (clip.start_beat, clip.content_offset_beats) = (900.0, -900.0);
            s.trim_audio_event(A, 0, TakeEdge::Head, -1_000.0, 1e-4);
        });
        let e = &doc.song.clip_contents[&clip(&doc.song, A).content_id].audio_events().expect("audio")[0];
        assert_eq!((e.source_start_frames, e.source_end_frames), (0, FRAMES));
        assert!((e.event_length_beats - FRAMES as f64 / 24_000.0).abs() < 1e-3, "{}", e.event_length_beats);
    }
}

/// 何度割っても、動かしても、錨は見えている片の分しか無い。合わせ直しても変わらない。
#[test]
fn 編集を重ねても錨は増えない() {
    let ramp = [(0.0, 60.0), (20.0, 180.0), (40.0, 70.0)];
    let (mut doc, back) = split_at_4(with_tempo(song(raw_event(), 48_000), &ramp, AutomationCurve::Linear));
    let first = doc.heard(back, 0.0);
    for i in 0..200 {
        doc.edit(|s| s.clip_by_key_mut(back).expect("片").start_beat = 4.0 + f64::from(i % 7) * 3.7);
    }
    close("200 回動かした頭", doc.heard(back, 0.0), first);
    assert!(!doc.settle(), "合わせた後は変わらない");
    let heads: Vec<usize> = doc.song.tracks[0].clips.iter().map(|c| c.raw_heads.len()).collect();
    assert_eq!(heads, [1, 1]);
}

/// 窓に隠した event の錨は、窓を戻したときに要るものだけ残る (動かした event は、元の位置のまま現れる)。
#[test]
fn 隠して戻した_event_の頭の素材は変わらない() {
    let mut doc = Doc::new(slower_from_16(song(raw_event(), 48_000)));
    doc.edit(|s| s.cut_clip_contents(&[(A, vec![3.0])]));
    doc.edit(|s| s.clip_by_key_mut(A).expect("クリップ").start_beat = 14.0);
    doc.edit(|s| s.move_audio_span(A, (3.0, 8.0), 1.0));
    let want = doc.heard(A, 4.0);
    doc.edit(|s| s.trim_clip(A, |c| c.length_beats = 2.0));
    doc.edit(|s| s.clip_by_key_mut(A).expect("クリップ").start_beat = 0.0);
    doc.edit(|s| s.clip_by_key_mut(A).expect("クリップ").length_beats = 9.0);
    close("戻した event", doc.heard(A, 4.0), want);
}

/// Shift + 端のドラッグ: 伸ばす前に鳴っていた素材が、伸ばした後の対応する拍で鳴る。テンポの変わり目をまたいでいても同じ。
#[test]
fn 伸縮しても_前に鳴っていた素材が対応する拍に来る() {
    for (what, event, sample_rate) in variants().into_iter().filter(|(_, e, _)| e.stretch_mode == StretchMode::Raw) {
        for (points, curve) in [(vec![(0.0, 120.0), (16.0, 60.0)], AutomationCurve::Hold), (vec![(0.0, 60.0), (30.0, 180.0)], AutomationCurve::Linear)] {
            let (mut doc, back) = split_at_4(with_tempo(song(event.clone(), sample_rate), &points, curve));
            doc.edit(|s| s.clip_by_key_mut(back).expect("片").start_beat = 14.0);
            let beats = [0.01, 1.0, 1.9, 2.2, 3.9];
            let before = beats.map(|b| doc.heard(back, b));
            doc.edit(|s| s.stretch_clip(back, |c| c.length_beats *= 1.5));
            for (b, want) in beats.into_iter().zip(before) {
                close(&format!("{what} 拍 {b}"), doc.heard(back, b * 1.5), want);
            }
        }
    }
}

/// テンポの変わり目をまたぐ、分割の後ろ半分 (中身の 4〜8 拍が曲の 14 拍から) のクリップ。
fn back_half_across_tempos(f: impl Fn(&str, &mut Doc, ClipKey)) {
    for (what, event, sample_rate) in variants().into_iter().filter(|(_, e, _)| e.stretch_mode == StretchMode::Raw) {
        for (points, curve) in [(vec![(0.0, 120.0), (16.0, 60.0)], AutomationCurve::Hold), (vec![(0.0, 60.0), (30.0, 180.0)], AutomationCurve::Linear)] {
            let (mut doc, back) = split_at_4(with_tempo(song(event.clone(), sample_rate), &points, curve));
            doc.edit(|s| s.clip_by_key_mut(back).expect("片").start_beat = 14.0);
            f(what, &mut doc, back);
        }
    }
}

/// オーディオエディタの Shift + 端: 範囲の中だけが、留めた端から伸び縮みする。伸びた先は上書きし、ほかの音と、同じ中身を見る隣の
/// クリップは変わらない。
#[test]
fn 範囲の伸縮は範囲の中だけに効く() {
    // 範囲 (クリップの頭から 1〜3 拍) の端を動かした後の範囲。
    for (edge, delta, to) in
        [(TakeEdge::Tail, 0.5, (1.0, 3.5)), (TakeEdge::Tail, -1.0, (1.0, 2.0)), (TakeEdge::Head, -0.5, (0.5, 3.0)), (TakeEdge::Head, -9.0, (0.0, 3.0))]
    {
        back_half_across_tempos(|what, doc, back| {
            let beats: Vec<f64> = (0..39).map(|i| 0.05 + 0.1 * f64::from(i)).collect();
            let before = doc.song.clone();
            let (from, front) = (heard_all(&before, back, &beats), heard_all(&before, A, &beats));
            let got = doc.edit(|s| s.stretch_audio_span(back, (5.0, 7.0), edge, delta));
            assert_eq!(got, Some((to.0 + 4.0, to.1 + 4.0)), "{what}");
            assert_eq!(heard_all(&doc.song, A, &beats), front, "{what}: 隣のクリップ");
            for (&b, was) in beats.iter().zip(from) {
                let (now, what) = (doc.heard(back, b), format!("{what} {edge:?} {delta} 拍 {b}"));
                if (to.0..to.1).contains(&b) {
                    close(&what, now, heard(&before, clip(&before, back), 1.0 + (b - to.0) * 2.0 / (to.1 - to.0)));
                } else if (1.0..3.0).contains(&b) {
                    assert_eq!(now, None, "{what}: 縮めた後");
                } else {
                    close(&what, now, was);
                }
            }
        });
    }
}

/// 元の速さで読む音に warp marker を置いても、音は変わらない。1 つ引くだけで、見えている両端を留めたまま効く。
#[test]
fn 元の速さの音の_warp_marker_は_1_つで効く() {
    back_half_across_tempos(|what, doc, back| {
        let beats: Vec<f64> = (0..39).map(|i| 0.05 + 0.1 * f64::from(i)).collect();
        let before = heard_all(&doc.song, back, &beats);
        let at = |song: &Song| song.content_by_key(back).and_then(ClipContent::audio_events).expect("audio").iter().position(|e| e.event_start_in_clip_beats >= 4.0);
        let index = at(&doc.song).expect("後ろの片");
        let (head, pinned, tail) = (doc.heard(back, 0.0), doc.heard(back, 1.0), doc.heard(back, 3.9995));
        // 前に効かなかった marker が 1 つ残っていても同じ。
        let content = clip(&doc.song, back).content_id;
        doc.edit(|s| s.clip_contents.get_mut(&content).expect("中身").audio_events_mut().expect("audio")[index].beat_markers = vec![BeatMarker { source_frame: 7, locked_beat: 6.0 }]);
        assert!(doc.edit(|s| s.add_warp_marker(back, index, 5.0)), "{what}");
        for ((&b, was), now) in beats.iter().zip(&before).zip(heard_all(&doc.song, back, &beats)) {
            close(&format!("{what} 置いた後の拍 {b}"), now, *was);
        }
        let markers = |song: &Song| song.content_by_key(back).and_then(ClipContent::audio_events).expect("audio")[index].beat_markers.clone();
        let placed = markers(&doc.song);
        let marker = placed.iter().position(|m| (m.locked_beat - 5.0).abs() < 1e-3).expect("置いた marker");
        let to = (5.0 + placed[marker + 1].locked_beat) * 0.5;
        assert!(doc.edit(|s| s.move_warp_marker(back, index, marker, to)), "{what}");
        close(&format!("{what} 引いた所"), doc.heard(back, to - 4.0), pinned);
        close(&format!("{what} 頭"), doc.heard(back, 0.0), head);
        close(&format!("{what} 尻"), doc.heard(back, 3.9995), tail);
    });
}

fn heard_all(song: &Song, key: ClipKey, beats: &[f64]) -> Vec<Option<f64>> {
    let drawn = Drawn::of(song, &crate::audio_render::TempoMap::from_song(song), clip(song, key));
    beats.iter().map(|b| drawn.at(clip(song, key).content_window().0 + b)).collect()
}

/// 版 59 のファイル (錨の欄が無い) として保存し、読み込む。
pub(super) fn reopened_from_v59(song: &Song) -> Song {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("old.daw");
    let mut old = song.clone();
    old.tracks.iter_mut().flat_map(Track::all_clips_mut).for_each(|c| c.raw_heads.clear());
    crate::project::save(&path, &old).expect("保存");
    let mut file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("読む")).expect("JSON");
    file["version"] = 59.into();
    assert!(!file.to_string().contains("raw_heads"), "前提: 版 59 の形");
    std::fs::write(&path, file.to_string()).expect("書く");
    crate::project::load_project(&path).expect("開く").song
}

/// 開いただけでは中身が変わらない: 保存 → 読み込み → 保存で、同じファイルになる。
#[test]
fn 開いてすぐ保存しても曲の中身は変わらない() {
    for (what, event, sample_rate) in variants() {
        let ramp = with_tempo(song(event, sample_rate), &[(0.0, 91.0), (7.0, 153.0), (31.0, 77.0)], AutomationCurve::Linear);
        let (mut doc, back) = split_at_4(ramp);
        doc.edit(|s| s.cut_clip_contents(&[(back, vec![5.1, 6.7])]));
        doc.edit(|s| {
            s.scenes = vec![Scene::new(1)];
            let copy = Clip { id: 60, start_beat: 17.3, ..clip(s, back).clone() };
            s.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip: Clip { id: 61, start_beat: 0.0, ..copy.clone() }, launch: LaunchSettings::default() }];
            s.tracks[0].clips.push(copy);
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a.daw");
        let saved = |song: &Song| {
            crate::project::save(&path, song).expect("保存");
            serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path).expect("読む")).expect("JSON")
        };
        let heads = |song: &Song| -> Vec<(u32, u32, f64, f64)> {
            song.tracks[0].all_clips().flat_map(|c| c.raw_heads.iter().map(|h| (c.id, h.event, h.beat, h.frame))).collect()
        };
        let first = saved(&doc.song).to_string();
        assert!(first.contains("raw_heads") && !first.contains("\"place\""), "{what}: 測った場所は書かない");
        let opened = crate::project::load_project(&path).expect("開く").song;
        assert_eq!(heads(&opened), heads(&doc.song), "{what}");
        let second = saved(&opened);
        let again = crate::project::load_project(&path).expect("開く").song;
        assert!(saved(&again) == second, "{what}");
    }
}

/// 版 59 の頭の隠れたセル: テンポレーンが一定ならその値、動くなら曲の基本のテンポで数えた素材から鳴る。
#[test]
fn 版_59_の頭の隠れたセルは_セルを測るテンポで移す() {
    for (points, bpm) in [(vec![(0.0, 90.0)], 90.0), (vec![(0.0, 90.0), (3.0, 150.0)], 120.0)] {
        let mut song = with_tempo(song(raw_event(), 48_000), &points, AutomationCurve::Hold);
        if let [(_, only)] = points[..] {
            song.song_lanes[0].default_value = only;
        }
        song.scenes = vec![Scene::new(1)];
        let clip = Clip { start_beat: 0.0, content_offset_beats: 3.0, length_beats: 4.0, ..song.tracks[0].clips.remove(0) };
        song.tracks[0].session_clips = vec![SessionClip { scene_id: 1, clip, launch: LaunchSettings::default() }];
        let opened = reopened_from_v59(&song);
        let head = opened.tracks[0].session_clips[0].clip.raw_heads[0];
        let want = raw_event().source_start_frames as f64 + 3.0 * 60.0 / bpm * 48_000.0;
        assert!((head.beat - 3.0).abs() < 1e-9 && (head.frame - want).abs() < 1.0, "{bpm}: {head:?} / {want}");
    }
}

/// 焼いた音で中身を置き換えたクリップは、焼いた素材の頭から鳴る (前の素材の位置を引き継がない)。
#[test]
fn 焼いた音に置き換えると_その素材の頭から鳴る() {
    let (mut doc, back) = split_at_4(song(raw_event(), 48_000));
    let baked = AudioEvent { event_start_in_clip_beats: 4.0, source_start_frames: 0, source_end_frames: 96_000, event_length_beats: 4.0, ..raw_event() };
    doc.edit(|s| {
        let (content_id, window) = (clip(s, back).content_id, clip(s, back).content_window());
        let content = ClipContent::Audio(AudioContent { events: vec![AudioEvent { id: 2, ..baked }], next_event_id: 3 });
        s.replace_window_content(content_id, window, content)
    });
    close("焼いた片の頭", doc.heard(back, 0.0), Some(0.0));
}

/// テンポレーンの既定値 (クリップの外のテンポ) を変えても、レーンを切っても、続いている片は継ぎ目で飛ばない。
#[test]
fn レーンの既定値や有効無効でテンポが変わっても継ぎ目は飛ばない() {
    let mut song = song(raw_event(), 48_000);
    song.song_lanes = vec![AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) }];
    let (mut doc, back) = split_at_4(song);
    close("割った所", doc.heard(back, 0.0), Some(196_000.0));
    doc.edit(|s| s.song_lanes[0].default_value = 60.0);
    close("既定値を 60 に", doc.heard(back, 0.0), Some(292_000.0));
    doc.edit(|s| s.song_lanes[0].enabled = false);
    close("レーンを切る (曲の BPM は 120)", doc.heard(back, 0.0), Some(196_000.0));
}

/// 時間ごと写して違うテンポの所へ貼っても、写した所で鳴っていた素材から鳴る (写しは文字列にして運ぶ)。
#[test]
fn 時間を写して貼っても頭の素材は変わらない() {
    let mut doc = Doc::new(slower_from_16(song(raw_event(), 48_000)));
    let want = doc.heard(A, 4.0);
    let copy = doc.song.copy_time_range(4.0, 8.0).expect("範囲");
    let copy: TimeRangeCopy = serde_json::from_str(&serde_json::to_string(&copy).expect("書く")).expect("読む");
    doc.edit(|s| s.paste_time_range(24.0, &copy));
    let pasted = doc.song.tracks[0].clips.iter().find(|c| same_beat(c.start_beat, 24.0)).expect("貼った片");
    close("貼った片の頭", heard(&doc.song, pasted, 0.0), want);
}

/// 割ってから真ん中を消した後ろの片は、テンポを変えて前の片と続かなくなった後で窓に隠して戻しても、元の素材から鳴る。
#[test]
fn 続いていない_event_は_隠して戻しても元の素材から鳴る() {
    for reload in [false, true] {
        let mut doc = Doc::new(with_tempo(song(raw_event(), 48_000), &[(0.0, 120.0)], AutomationCurve::Hold));
        doc.edit(|s| {
            s.cut_clip_contents(&[(A, vec![2.0, 4.0])]);
            let content_id = clip(s, A).content_id;
            let Some(ClipContent::Audio(a)) = s.clip_contents.get_mut(&content_id) else { panic!("audio") };
            a.events.retain(|e| !same_beat(e.event_start_in_clip_beats, 2.0));
        });
        let want = doc.heard(A, 4.0);
        draw_tempo(&mut doc, &[(0.0, 60.0), (4.0, 120.0)], AutomationCurve::Hold);
        close("間の空いた片は動かない", doc.heard(A, 4.0), want);
        doc.edit(|s| s.trim_clip(A, |c| c.length_beats = 3.0));
        if reload {
            // 開き直すと、測った場所は残らない。
            doc.song = serde_json::from_str(&serde_json::to_string(&doc.song).expect("書く")).expect("読む");
            doc = Doc::new(doc.song);
        }
        doc.edit(|s| s.trim_clip(A, |c| c.length_beats = 8.0));
        close("戻した片", doc.heard(A, 4.0), want);
    }
}

/// 左の端を伸ばして現れた片は、隣のクリップが同じ take でも、自分のクリップの後ろの片から戻った素材で鳴る。
#[test]
fn 左へ伸ばして現れた片は_自分のクリップの続き() {
    let mut doc = Doc::new(with_tempo(song(raw_event(), 48_000), &[(0.0, 120.0)], AutomationCurve::Hold));
    let back = doc.edit(|s| {
        s.cut_clip_contents(&[(A, vec![4.0])]);
        s.split_clip(A, &[4.0])[1]
    });
    doc.edit(|s| s.clip_by_key_mut(back).expect("片").start_beat = 20.0);
    draw_tempo(&mut doc, &[(0.0, 60.0), (4.0, 120.0)], AutomationCurve::Hold);
    doc.edit(|s| s.clip_by_key_mut(back).expect("片").start_beat = 4.0);
    close("戻した片の頭", doc.heard(back, 0.0), Some(196_000.0));
    doc.edit(|s| {
        s.trim_clip(A, |c| c.length_beats = 3.0);
        s.trim_clip(back, |c| (c.start_beat, c.length_beats, c.content_offset_beats) = (3.0, 5.0, 3.0));
    });
    // 拍 3〜4 は 60 BPM なので、196,000 から 1 秒戻る。
    close("現れた片の頭", doc.heard(back, 0.0), Some(148_000.0));
    close("その後ろ", doc.heard(back, 1.0), Some(196_000.0));
}

/// 割った片を移調してから伸縮の仕方を替えても、頭の素材はそのままで、移調は 1 度だけ掛かる。割る前に移調していても、割らずに頭を
/// 隠しただけでも同じ。
#[test]
fn 移調した片の伸縮の仕方を替えても_速さは二重に変わらない() {
    let tail = ClipKey { track_id: 1, clip_id: 2 };
    let event = AudioEvent { source_start_frames: 0, source_end_frames: 192_000, ..raw_event() };
    let remap = |doc: &mut Doc, key: ClipKey, f: &dyn Fn(&mut AudioEvent)| {
        let content = &doc.song.clip_contents[&clip(&doc.song, key).content_id];
        let shown = shown_indices(content.audio_events().expect("audio"), clip(&doc.song, key).content_window());
        doc.edit(|song| song.remap_audio_events(&[(key, shown)], |_| true, f));
    };
    for semitones in [-12.0_f32, 12.0] {
        let speed = crate::audio_render::pitch_factor(semitones);
        for (mode, per_beat) in [(StretchMode::Repitch, 24_000.0 * speed), (StretchMode::Stretch, 24_000.0), (StretchMode::Slice, 24_000.0 * speed)] {
            for how in ["割ってから移調", "移調してから割る", "頭を隠してから移調"] {
                let mut doc = Doc::new(song(event.clone(), 48_000));
                let pitch = |e: &mut AudioEvent| e.pitch_semitones = semitones;
                let (key, head) = match how {
                    "割ってから移調" => {
                        doc.edit(|s| s.split_clip(A, &[4.0]));
                        remap(&mut doc, tail, &pitch);
                        (tail, 96_000.0)
                    }
                    "移調してから割る" => {
                        remap(&mut doc, A, &pitch);
                        doc.edit(|s| s.split_clip(A, &[4.0]));
                        (tail, 96_000.0 * speed)
                    }
                    _ => {
                        doc.edit(|s| {
                            s.trim_clip(A, |c| (c.start_beat, c.content_offset_beats, c.length_beats) = (4.0, 4.0, 4.0));
                        });
                        remap(&mut doc, A, &pitch);
                        (A, 96_000.0)
                    }
                };
                if head >= 192_000.0 {
                    continue;
                }
                remap(&mut doc, key, &|e| e.stretch_mode = mode);
                for beat in [0.01, 1.0, 1.9] {
                    close(&format!("{how} {semitones} {mode:?} {beat}"), doc.heard(key, beat), Some(head + beat * per_beat));
                }
            }
        }
    }
}

/// 左端を縮めて後ろ半分だけを見せたクリップの、拍で読む音の音程を変えて戻す。隠れた頭も、見えている並びも、リンクした相手も変わらない。
#[test]
fn 縮めたクリップの音程を変えても_元の速さで読まない音の並びは変わらない() {
    for mode in [StretchMode::Slice, StretchMode::Repitch, StretchMode::Stretch] {
        let event = AudioEvent {
            source_start_frames: 0,
            source_end_frames: 192_000,
            onsets: (0..8).map(|i| i * 24_000).collect(),
            stretch_mode: mode,
            ..raw_event()
        };
        let mut doc = Doc::new(song(event.clone(), 48_000));
        let linked = Clip { id: 2, start_beat: 20.0, ..clip(&doc.song, A).clone() };
        doc.edit(|s| {
            s.tracks[0].clips.push(linked);
            s.trim_clip(A, |c| (c.start_beat, c.content_offset_beats, c.length_beats) = (4.0, 4.0, 4.0))
        });
        for semitones in [12.0, -12.0, 0.0] {
            doc.edit(|s| s.remap_audio_events(&[(A, vec![0])], |_| true, |e| e.pitch_semitones = semitones));
            let events = doc.song.clip_contents[&clip(&doc.song, A).content_id].audio_events().expect("audio");
            assert_eq!(events, [AudioEvent { pitch_semitones: semitones, ..event.clone() }], "{mode:?} {semitones}");
        }
    }
    // 元のテンポより遅い曲で、割った最後の片。切れ目は 1 拍ごとのまま。
    let event = AudioEvent {
        source_start_frames: 0,
        source_end_frames: 192_000,
        onsets: (0..8).map(|i| i * 24_000).collect(),
        stretch_mode: StretchMode::Slice,
        ..raw_event()
    };
    let mut doc = Doc::new(Song { bpm: 60.0, ..song(event, 48_000) });
    let tail = doc.edit(|s| s.split_clip(A, &[4.0]))[1];
    doc.edit(|s| {
        let events = s.clip_contents[&clip(s, tail).content_id].audio_events().expect("audio");
        let shown = shown_indices(events, clip(s, tail).content_window());
        s.remap_audio_events(&[(tail, shown)], |_| true, |e| e.pitch_semitones = 3.0)
    });
    for beat in 0..4 {
        close(&format!("{beat} 拍目の切れ目"), doc.heard(tail, f64::from(beat) + 0.000_5), Some(96_000.0 + 24_000.0 * f64::from(beat)));
    }
}

/// 素材が窓の途中で終わる片を伸縮に替えたもの (take の尻が負) は、正規化を通しても、音程を変えても、同じ所を同じ速さで鳴らす。
#[test]
fn 素材の足りない片は_正規化と移調を通しても同じ所を鳴らす() {
    let tail = ClipKey { track_id: 1, clip_id: 2 };
    let event = AudioEvent { source_start_frames: 0, source_end_frames: 96_000, event_length_beats: 4.0, pitch_semitones: 12.0, ..raw_event() };
    let mut doc = Doc::new(song(event, 48_000));
    doc.edit(|s| s.split_clip(A, &[1.0]));
    let remap = |doc: &mut Doc, f: &dyn Fn(&mut AudioEvent)| {
        let events = doc.song.clip_contents[&clip(&doc.song, tail).content_id].audio_events().expect("audio");
        let shown = shown_indices(events, clip(&doc.song, tail).content_window());
        doc.edit(|s| s.remap_audio_events(&[(tail, shown)], |_| true, f));
    };
    remap(&mut doc, &|e| e.stretch_mode = StretchMode::Stretch);
    let heard = |doc: &Doc| [0.1, 0.9, 1.9, 2.1, 2.9].map(|beat| doc.heard(tail, beat));
    let want = heard(&doc);
    assert!(want[2].is_some() && want[3].is_none(), "前提: 素材は 2 拍で終わる {want:?}");
    close("頭", want[0], Some(50_400.0));
    let mut sanitized = doc.song.clone();
    sanitized.clip_contents.values_mut().filter_map(ClipContent::audio_events_mut).for_each(sanitize_audio_events);
    assert_eq!(sanitized.clip_contents, doc.song.clip_contents, "正規化は有効な値を変えない");
    remap(&mut doc, &|e| e.pitch_semitones = 0.0);
    assert_eq!(heard(&doc), want, "Stretch の移調は位置を変えない");
    let back = doc.edit(|s| s.split_clip(tail, &[2.0]))[1];
    doc.edit(|s| s.remap_audio_events(&[(back, vec![2])], |_| true, |e| e.pitch_semitones = 5.0));
    let heard_back = [0.9, 1.1].map(|beat| doc.heard(back, beat));
    assert_eq!(heard_back, [want[2], want[3]], "素材の足りない片を割って移調しても、伸びない");
}

/// クリップ `A` の全部の片の伸縮の仕方を替える。
fn set_mode(doc: &mut Doc, mode: StretchMode) {
    let events = doc.song.clip_contents[&clip(&doc.song, A).content_id].audio_events().unwrap().len();
    let targets = [(A, (0..events).collect())];
    doc.edit(|s| s.remap_audio_events(&targets, |e| e.stretch_mode != mode, |e| e.stretch_mode = mode));
}

/// 元の速さに替えると、同じ中身を別の所から見せるリンク先も、自分の頭の素材を保つ。
#[test]
fn 元の速さに替えても_窓の違うリンク先の頭は変わらない() {
    let mut song = song(AudioEvent { stretch_mode: StretchMode::Stretch, ..raw_event() }, 48_000);
    let linked = Clip { id: 2, start_beat: 20.0, length_beats: 4.0, content_offset_beats: 3.0, ..song.tracks[0].clips[0].clone() };
    song.tracks[0].clips.push(linked);
    let mut doc = Doc::new(song);
    let b = ClipKey { clip_id: 2, ..A };
    let was = (doc.heard(A, 0.0), doc.heard(b, 0.0));
    set_mode(&mut doc, StretchMode::Raw);
    close("替えたクリップ", doc.heard(A, 0.0), was.0);
    close("リンク先", doc.heard(b, 0.0), was.1);
}

/// 前に伸縮していたときの拍の印が、いま鳴っている所と違っていれば、伸縮に戻しても使わない。
#[test]
fn 古い拍の印は_伸縮に戻しても頭を飛ばさない() {
    let mark = |locked_beat, source_frame| BeatMarker { source_frame, locked_beat };
    let mut doc = Doc::new(song(AudioEvent { beat_markers: vec![mark(0.0, 500_000), mark(8.0, 700_000)], ..raw_event() }, 48_000));
    let was = doc.heard(A, 0.0);
    set_mode(&mut doc, StretchMode::Stretch);
    close("頭", doc.heard(A, 0.0), was);
}

/// テンポの変わり目をまたぐ音を伸縮に替えても、途中の素材がずれない。
#[test]
fn テンポの変わり目をまたぐ音は_伸縮に替えても途中がずれない() {
    let mut song = slower_from_16(song(raw_event(), 48_000));
    song.tracks[0].clips[0].start_beat = 11.0;
    let mut doc = Doc::new(song);
    let beats = [0.0, 2.5, 4.9, 5.5, 7.9];
    let was = beats.map(|b| doc.heard(A, b));
    set_mode(&mut doc, StretchMode::Stretch);
    beats.iter().zip(was).for_each(|(&b, was)| close(&format!("{b} 拍"), doc.heard(A, b), was));
}

/// 範囲 (content の拍 5〜6) を同じ片の中で動かす・写す・頭を消すと、触っていない所の素材は、同じ中身を見る別のクリップでも変わらない。
/// 動かした所は、どちらのクリップでも動かす前の素材のまま。
#[test]
fn 範囲を動かしても消しても_残りと見ているクリップの素材は変わらない() {
    const B: ClipKey = ClipKey { track_id: 1, clip_id: 2 };
    for (what, event, sample_rate) in variants() {
        // A は頭の 2 拍を縮めてテンポの違う所へ、B はテンポの変わり目をまたぐ所へ。
        let mut doc = Doc::new(slower_from_16(song(event, sample_rate)));
        doc.edit(|s| s.trim_clip(A, |c| (c.content_offset_beats, c.start_beat, c.length_beats) = (2.0, 2.0, 6.0)));
        doc.edit(|s| s.clip_by_key_mut(A).expect("A").start_beat = 30.0);
        doc.edit(|s| {
            let b = Clip { id: 2, start_beat: 12.0, length_beats: 8.0, content_offset_beats: 0.0, raw_heads: Vec::new(), ..clip(s, A).clone() };
            s.tracks[0].clips.push(b);
        });
        // 中身の拍 `beat` で鳴る素材。
        let at = |doc: &Doc, key: ClipKey, beat: f64| doc.heard(key, beat - clip(&doc.song, key).content_window().0);
        let rest = [4.5, 7.5];
        let before = [A, B].map(|k| (rest.map(|b| at(&doc, k, b)), at(&doc, k, 5.0)));
        for (edit, moved) in [("動かす", Some(6.0)), ("写す", Some(6.0)), ("消す", None)] {
            let mut doc = Doc::new(doc.song.clone());
            doc.edit(|s| match edit {
                "動かす" => assert_eq!(s.move_audio_span(A, (5.0, 6.0), 1.0), Some(1.0)),
                "写す" => assert!(s.copy_audio_span(A, (5.0, 6.0), 1.0)),
                _ => assert!(s.delete_audio_span(A, (2.0, 4.0))),
            });
            for (key, (rest_before, head)) in [A, B].into_iter().zip(before) {
                for (b, want) in rest.into_iter().zip(rest_before) {
                    close(&format!("{what} {edit} {key:?}: 拍 {b}"), at(&doc, key, b), want);
                }
                // 写しは、写した元のクリップの素材を全部のクリップで鳴らす。
                if let Some(to) = moved.filter(|_| edit == "動かす" || key == A) {
                    close(&format!("{what} {edit} {key:?}: 着いた所"), at(&doc, key, to), head);
                }
            }
        }
    }
}
