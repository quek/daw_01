//! 元の速さで読む音声の性質: **分割は切れ目を入れるだけ** (割ってから操作しても、操作してから割っても同じ音) と、**触っていない
//! クリップの音は変わらない**。割る所・テンポの形・操作の順は、種を固定した乱数で作る。

use super::raw_heads_tests::{Doc, Drawn, FRAMES, heard, raw_event, reopened_from_v59, song, with_tempo};
use super::*;

const TRACK: u32 = 1;
const CASES: u64 = 400;

/// 拍の折れ線で描いた波形と比べるので、その分のずれを許す (素材の frame)。
const TOLERANCE: f64 = 64.0;

/// xorshift64*。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
    }

    /// `lo` から `hi` までを `step` 刻みで。
    fn beat(&mut self, lo: f64, hi: f64, step: f64) -> f64 {
        lo + step * self.below(((hi - lo) / step) as usize + 1) as f64
    }

    fn pick<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())].clone()
    }
}

/// テンポの形: 一定・段・坂。
#[derive(Clone, Debug)]
enum Tempo {
    Flat,
    Lane(Vec<(f64, f64)>, AutomationCurve),
}

impl Tempo {
    fn random(rng: &mut Rng) -> Self {
        if rng.below(4) == 0 {
            return Self::Flat;
        }
        let mut points = vec![(0.0, rng.beat(60.0, 180.0, 1.0))];
        for _ in 0..=rng.below(3) {
            let last = points[points.len() - 1].0;
            points.push((last + rng.beat(0.5, 14.0, 0.5), rng.beat(60.0, 180.0, 1.0)));
        }
        Self::Lane(points, rng.pick(&[AutomationCurve::Hold, AutomationCurve::Linear]))
    }

    fn on(&self, song: &mut Song) {
        song.song_lanes.clear();
        if let Self::Lane(points, curve) = self {
            *song = with_tempo(song.clone(), points, *curve);
        }
    }
}

/// 割った片の全部に (割っていなければ 1 つに) 掛ける操作。
#[derive(Clone, Debug)]
enum Op {
    Pitch(f32),
    Reverse,
    Mode(StretchMode),
    Bpm(f32),
    Tempo(Tempo),
    Move(f64),
    Copy { by: f64, linked: bool },
    /// 外側の端。
    Trim { left: f64, right: f64 },
}

/// どこを割ったか。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    /// 1 つのクリップの中で (オーディオエディタ)。
    Events,
    /// クリップを。
    Clips,
}

impl Op {
    fn random(rng: &mut Rng, cut: Cut) -> Self {
        // 逆再生・曲の BPM・モードの変更は、別々のクリップに割ると片ごとの操作になる (割る前と同じにはならない)。
        match rng.below(if cut == Cut::Events { 9 } else { 6 }) {
            0 => Self::Pitch(rng.pick(&[-12.0, -3.0, 0.0, 5.0, 12.0])),
            1 | 2 => Self::Tempo(Tempo::random(rng)),
            3 => Self::Move(rng.beat(-4.0, 20.0, 0.5)),
            4 => Self::Copy { by: rng.beat(24.0, 60.0, 1.0), linked: rng.below(2) == 0 },
            5 => Self::Trim { left: rng.beat(-0.5, 0.75, 0.25), right: rng.beat(-0.75, 0.5, 0.25) },
            6 => Self::Reverse,
            7 => Self::Bpm(rng.pick(&[60.0, 97.0, 120.0, 181.0])),
            _ => Self::Mode(rng.pick(&[StretchMode::Raw, StretchMode::Stretch])),
        }
    }
}

struct World {
    doc: Doc,
    /// 操作を掛けるクリップ (曲の順)。
    group: Vec<u32>,
}

impl World {
    fn new(event: AudioEvent, tempo: &Tempo) -> Self {
        let mut song = song(event, 48_000);
        song.tracks[0].clips[0].start_beat = 8.0;
        tempo.on(&mut song);
        Self { doc: Doc::new(song), group: vec![1] }
    }

    fn settle(&mut self) {
        self.doc.settle();
    }

    fn key(clip_id: u32) -> ClipKey {
        ClipKey { track_id: TRACK, clip_id }
    }

    fn clip(&self, id: u32) -> &Clip {
        self.doc.song.clip_by_key(Self::key(id)).expect("クリップ")
    }

    /// `group` のクリップを、窓の頭からの割合 `ats` の所で割る。
    fn cut(&mut self, cut: Cut, ats: &[f64]) {
        let mut group = Vec::new();
        for id in self.group.clone() {
            let (start, end) = self.clip(id).song_window();
            let beats: Vec<f64> = ats.iter().map(|at| start + (end - start) * at).collect();
            if cut == Cut::Events {
                let local = beats.iter().map(|b| self.clip(id).song_to_content_beat(*b)).collect();
                self.doc.song.cut_clip_contents(&[(Self::key(id), local)]);
                group.push(id);
            } else {
                group.extend(self.doc.song.split_clip(Self::key(id), &beats).iter().map(|k| k.clip_id));
            }
        }
        self.group = group;
        self.settle();
    }

    fn apply(&mut self, op: &Op) {
        let song = &mut self.doc.song;
        let keys: Vec<ClipKey> = self.group.iter().map(|&id| Self::key(id)).collect();
        let shown = targets(song, &keys);
        match op {
            Op::Pitch(semitones) => {
                song.remap_audio_events(&shown, |e| e.pitch_semitones != *semitones, |e| e.pitch_semitones = *semitones);
            }
            Op::Reverse => {
                song.remap_audio_events(&shown, |_| true, |e| e.reversed = !e.reversed);
            }
            Op::Mode(mode) => {
                song.remap_audio_events(&shown, |e| e.stretch_mode != *mode, |e| e.stretch_mode = *mode);
            }
            Op::Bpm(bpm) => {
                song.set_bpm(*bpm);
            }
            Op::Tempo(tempo) => tempo.on(song),
            Op::Move(by) => {
                // 行き先に居るクリップは、置いたクリップが削る。
                let moved: Vec<Clip> = keys.iter().map(|&k| song.clip_by_key(k).expect("クリップ").clone()).collect();
                song.tracks[0].clips.retain(|c| !self.group.contains(&c.id));
                for clip in moved {
                    song.place_clip(TRACK, Clip { start_beat: clip.start_beat + by, ..clip });
                }
            }
            Op::Copy { by, linked } => {
                let mut owned = std::collections::HashMap::new();
                for &key in &keys {
                    let mut copy = song.clip_by_key(key).expect("クリップ").clone();
                    copy.id = song.tracks[0].next_clip_id;
                    song.tracks[0].next_clip_id += 1;
                    copy.start_beat += by;
                    if !linked {
                        let from = copy.content_id;
                        let content = song.clip_contents[&from].clone();
                        copy.content_id = *owned.entry(from).or_insert_with(|| song.alloc_content(content, String::new()));
                    }
                    song.place_clip(TRACK, copy);
                }
            }
            Op::Trim { left, right } => {
                let (first, last) = (keys[0], keys[keys.len() - 1]);
                song.trim_clip(first, |c| {
                    c.start_beat += left;
                    c.length_beats -= left;
                    c.content_offset_beats += left;
                });
                song.trim_clip(last, |c| c.length_beats += right);
            }
        }
        self.settle();
    }

    /// 曲の拍 [`grid`] で鳴る素材。
    fn sounds(&self) -> Vec<Option<f64>> {
        let song = &self.doc.song;
        let tempo = crate::audio_render::TempoMap::from_song(song);
        let drawn: Vec<(&Clip, Drawn)> = song.tracks[0].clips.iter().map(|c| (c, Drawn::of(song, &tempo, c))).collect();
        let at = |beat: f64| {
            let on = |(c, _): &&(&Clip, Drawn)| c.song_window().0 <= beat && beat < c.song_window().1;
            let (clip, drawn) = drawn.iter().find(on)?;
            drawn.at(clip.song_to_content_beat(beat))
        };
        grid().map(at).collect()
    }
}

/// クリップごとの、窓に見えている event。
fn targets(song: &Song, keys: &[ClipKey]) -> Vec<(ClipKey, Vec<usize>)> {
    let shown = |key: &ClipKey| {
        let clip = song.clip_by_key(*key).expect("クリップ");
        (*key, shown_indices(song.clip_contents[&clip.content_id].audio_events().expect("audio"), clip.content_window()))
    };
    keys.iter().map(shown).collect()
}

/// 1 frame でも鳴る所のずれは [`TOLERANCE`] まで。素材の端では、どちらかだけが鳴り終わっていてもよい。
fn same(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= TOLERANCE,
        (None, None) => true,
        (Some(at), None) | (None, Some(at)) => {
            let e = raw_event();
            [e.source_start_frames, e.source_end_frames, 0, FRAMES].iter().any(|&edge| (at - edge as f64).abs() <= TOLERANCE)
        }
    }
}

fn grid() -> impl Iterator<Item = f64> {
    (0..1_600).map(|i| 0.013 + 0.063 * f64::from(i))
}

fn random_event(rng: &mut Rng) -> AudioEvent {
    AudioEvent {
        pitch_semitones: rng.pick(&[0.0, 0.0, 7.0, -5.0]),
        reversed: rng.below(4) == 0,
        ..raw_event()
    }
}

/// 割ってから操作しても、操作してから割っても (割らなくても)、鳴る音は同じ。
#[test]
fn 割ってから操作しても_操作してから割っても同じ音() {
    for seed in 0..CASES {
        let mut rng = Rng::new(seed);
        let cut = rng.pick(&[Cut::Events, Cut::Clips]);
        let (event, tempo) = (random_event(&mut rng), Tempo::random(&mut rng));
        let mut ats: Vec<f64> = (0..=rng.below(3)).map(|_| rng.beat(0.2, 0.8, 0.05)).collect();
        ats.sort_by(f64::total_cmp);
        ats.dedup();
        let ops: Vec<Op> = (0..=rng.below(4)).map(|_| Op::random(&mut rng, cut)).collect();

        let mut whole = World::new(event.clone(), &tempo);
        let mut pieces = World::new(event, &tempo);
        pieces.cut(cut, &ats);
        for (n, op) in std::iter::once(None).chain(ops.iter().map(Some)).enumerate() {
            if let Some(op) = op {
                whole.apply(op);
                pieces.apply(op);
            }
            for ((a, b), beat) in whole.sounds().into_iter().zip(pieces.sounds()).zip(grid()) {
                assert!(same(a, b), "種 {seed} {cut:?} {ats:?} {tempo:?} 操作 {n} まで {ops:?} 拍 {beat}: 割らない {a:?} / 割った {b:?}");
            }
        }
        whole.cut(cut, &ats);
        for ((a, b), beat) in whole.sounds().into_iter().zip(pieces.sounds()).zip(grid()) {
            assert!(same(a, b), "種 {seed} {cut:?} {ats:?} {tempo:?} {ops:?} 後から割った 拍 {beat}: {a:?} / {b:?}");
        }
    }
}

/// 1 つのクリップだけを動かす・写す・縮める・割る・移調する・消すと、ほかのクリップの音は変わらない。中身を共有していても、
/// テンポの違う隣の片の直前へ運んでも同じ。
#[test]
fn 触っていないクリップの音は変わらない() {
    for seed in 0..CASES {
        let mut rng = Rng::new(seed ^ 0xB0B);
        let (event, tempo) = (random_event(&mut rng), Tempo::random(&mut rng));
        let mut world = World::new(event, &tempo);
        world.cut(Cut::Clips, &[0.25, 0.5, 0.75]);
        let mut log = Vec::new();
        for _ in 0..6 {
            let before = world.doc.song.clone();
            let clips = world.doc.song.tracks[0].clips.clone();
            let clip = rng.pick(&clips);
            let id = clip.id;
            // 空いている所: ほかのクリップの直前・直後か、離れた所。
            let near = rng.pick(&clips);
            let after_all = clips.iter().map(|c| c.song_window().1).fold(0.0, f64::max) + 3.0;
            let to = rng.pick(&[near.song_window().1, near.start_beat - clip.length_beats, after_all]);
            let free = |clips: &[Clip]| {
                let window = (to, to + clip.length_beats);
                to >= 0.0 && clips.iter().all(|c| c.id == id || !spans_overlap(c.song_window(), window))
            };
            let mut touched = vec![id];
            let what = rng.below(6);
            match what {
                0 if free(&clips) => world.doc.song.clip_by_key_mut(World::key(id)).expect("クリップ").start_beat = to,
                1 if free(&clips) && !spans_overlap(clip.song_window(), (to, to + clip.length_beats)) => {
                    let new = world.doc.song.tracks[0].next_clip_id;
                    world.doc.song.tracks[0].next_clip_id += 1;
                    world.doc.song.tracks[0].clips.push(Clip { id: new, start_beat: to, ..clip.clone() });
                    touched = vec![new];
                }
                2 => {
                    let by = clip.length_beats * 0.25;
                    world.doc.song.trim_clip(World::key(id), |c| {
                        c.start_beat += by;
                        c.length_beats -= by;
                        c.content_offset_beats += by;
                    });
                }
                3 => {
                    let mid = clip.start_beat + clip.length_beats * 0.5;
                    touched.extend(world.doc.song.split_clip(World::key(id), &[mid]).iter().map(|k| k.clip_id));
                }
                4 => {
                    // 移調は、同じ片を見ているクリップにも効く。
                    let shared = |c: &&Clip| c.content_id == clip.content_id && spans_overlap(c.content_window(), clip.content_window());
                    touched.extend(clips.iter().filter(shared).map(|c| c.id));
                    let shown = targets(&world.doc.song, &[World::key(id)]);
                    world.doc.song.remap_audio_events(&shown, |_| true, |e| e.pitch_semitones += 2.0);
                }
                5 if clips.len() > 2 => world.doc.song.tracks[0].clips.retain(|c| c.id != id),
                _ => continue,
            }
            log.push((what, id, to));
            world.settle();
            let map = crate::audio_render::TempoMap::from_song(&before);
            for c in clips.iter().filter(|c| !touched.contains(&c.id)) {
                let (old, new) = (Drawn::of(&before, &map, c), Drawn::of(&world.doc.song, &map, world.clip(c.id)));
                for i in 0..16 {
                    let beat = c.content_offset_beats + c.length_beats * (f64::from(i) + 0.3) / 16.0;
                    let (was, now) = (old.at(beat), new.at(beat));
                    assert!(same(was, now), "種 {seed} {tempo:?} {log:?} クリップ {} 拍 {beat}: {was:?} → {now:?}", c.id);
                }
            }
        }
    }
}

/// 版 59 までの規則: 見えている頭の素材は「take の頭からの拍 × そこでのテンポ」。隣と続いている片は、先頭の片だけをこれに合わせ、
/// 継ぎ目を飛ばさない。
#[test]
fn 版_59_の曲を開くと_続きの先頭は旧い位置から_継ぎ目は飛ばずに鳴る() {
    for seed in 0..CASES {
        let mut rng = Rng::new(seed ^ 0x59);
        let (event, tempo) = (random_event(&mut rng), Tempo::random(&mut rng));
        let mut world = World::new(event.clone(), &tempo);
        world.cut(rng.pick(&[Cut::Events, Cut::Clips]), &[0.25, 0.5, 0.75]);
        // 先頭のクリップを消す・離れた所へ運ぶと、続きの先頭の頭が隠れる。
        let clips = &mut world.doc.song.tracks[0].clips;
        if clips.len() > 1 {
            clips.remove(0);
            if rng.below(2) == 0 {
                clips[0].start_beat = 40.0;
            }
        }
        let song = reopened_from_v59(&world.doc.song);
        let bpm = |beat: f64| f64::from(crate::automation::SongTempoCurve::of(&song).at(beat));
        let mut clips = song.tracks[0].clips.clone();
        clips.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        let rate = 48_000.0 * crate::audio_render::pitch_factor(event.pitch_semitones);
        let mut end: Option<(f64, Option<f64>)> = None;
        for clip in &clips {
            let head = heard(&song, clip, 0.0);
            let what = format!("種 {seed} {tempo:?} クリップ {}", clip.id);
            match end {
                Some((at, sound)) if (at - clip.start_beat).abs() < 1e-6 => {
                    assert!(same(sound, head), "{what}: 継ぎ目 {sound:?} → {head:?}");
                }
                _ => {
                    let pos = clip.content_window().0 * 60.0 / bpm(clip.start_beat) * rate;
                    let window = (event.source_end_frames - event.source_start_frames) as f64;
                    let old = if event.reversed { event.source_end_frames as f64 - 1.0 - pos } else { event.source_start_frames as f64 + pos };
                    assert!(same(head, (pos < window).then_some(old)), "{what}: 頭 {head:?} / {old}");
                }
            }
            let (start, stop) = clip.song_window();
            end = Some((stop, heard(&song, clip, stop - start - 1e-4)));
        }
    }
}

/// 割って動かしてテンポを変えた曲で、範囲を時間ごと写してどこへ貼っても、貼った片はどれも、写した所と同じ素材から鳴り始める。
/// クリップの端を縮めて (間に別の編集を挟んでも) 戻すと、元どおりに鳴る。
#[test]
fn 時間を写して貼っても_隠して戻しても_頭の素材は変わらない() {
    for seed in 0..CASES {
        let mut rng = Rng::new(seed ^ 0xC0B7);
        let (event, tempo) = (random_event(&mut rng), Tempo::random(&mut rng));
        let mut world = World::new(event, &tempo);
        world.cut(rng.pick(&[Cut::Events, Cut::Clips]), &[0.25, 0.5, 0.75]);
        let clips = world.doc.song.tracks[0].clips.len();
        if clips > 1 {
            let gone = rng.below(clips);
            world.doc.song.tracks[0].clips.remove(gone);
            world.settle();
        }
        Tempo::random(&mut rng).on(&mut world.doc.song);
        world.settle();

        // 窓を縮めて、別の所を編集して、戻す。
        let id = world.doc.song.tracks[0].clips[0].id;
        let want = world.sounds();
        let len = world.clip(id).length_beats;
        world.doc.song.trim_clip(World::key(id), |c| c.length_beats = len * 0.3);
        world.settle();
        world.doc.song.tracks[0].name = "別の編集".into();
        world.settle();
        world.doc.song.trim_clip(World::key(id), |c| c.length_beats = len);
        world.settle();
        for ((a, b), beat) in want.into_iter().zip(world.sounds()).zip(grid()) {
            assert!(same(a, b), "種 {seed} {tempo:?} 戻した 拍 {beat}: {a:?} → {b:?}");
        }

        let start = rng.beat(8.0, 14.0, 0.25);
        let Some(copy) = world.doc.song.copy_time_range(start, start + 4.0) else { continue };
        let source: Vec<Option<f64>> = {
            let song = &world.doc.song;
            song.tracks[0].clips.iter().filter_map(|c| {
                let from = c.start_beat.max(start);
                (from + 1e-6 < c.song_window().1.min(start + 4.0)).then(|| heard(song, c, from - c.start_beat))
            }).collect()
        };
        let at = rng.beat(40.0, 60.0, 0.5);
        world.doc.song.paste_time_range(at, &copy);
        world.settle();
        let song = &world.doc.song;
        let pasted: Vec<Option<f64>> =
            song.tracks[0].clips.iter().filter(|c| c.start_beat > at - 1e-6).map(|c| heard(song, c, 0.0)).collect();
        assert_eq!(source.len(), pasted.len(), "種 {seed}");
        // 続いている片は、先頭だけが元の位置に合う (後ろは貼った所のテンポで進む)。
        assert!(source.first().zip(pasted.first()).is_none_or(|(a, b)| same(*a, *b)), "種 {seed} {tempo:?} {start} → {at}: {source:?} / {pasted:?}");
    }
}
