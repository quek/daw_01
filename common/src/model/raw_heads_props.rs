//! 元の速さで読む音声の性質: **分割は切れ目を入れるだけ** (割ってから操作しても、操作してから割っても同じ音)、**割ったクリップは
//! 1 つの音** (その後の操作は、同じ所を鳴らす割っていないクリップに掛けたのと同じ)、**触っていないクリップの音は変わらない**。割る所・テンポの形・操作の順は、種を固定した乱数で作る。

use super::raw_heads_tests::{Doc, Drawn, FRAMES, heard, raw_event, reopened_from_v59, song, with_tempo};
use super::natural_span::ImportedSound;
use super::*;

const TRACK: u32 = 1;
const CASES: u64 = 600;

/// 拍の折れ線で描いた波形と比べるので、その分のずれを許す (素材の frame)。
const TOLERANCE: f64 = 96.0;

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
    /// `go`: その後の操作は写した方に掛ける。
    Copy { by: f64, linked: bool, go: bool },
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
    /// 割らずに、クリップの端を縮めて一部だけを見せる。
    Window,
}

impl Op {
    fn random(rng: &mut Rng, cut: Cut) -> Self {
        // 手本のクリップは隠れた所を持たないので、端を伸ばして戻すのは 1 つのクリップの中で割ったときだけ。
        let out = if cut == Cut::Events { 0.5 } else { 0.0 };
        match rng.below(9) {
            0 => Self::Pitch(rng.pick(&[-12.0, -3.0, 0.0, 5.0, 12.0])),
            1 | 2 => Self::Tempo(Tempo::random(rng)),
            3 => Self::Move(rng.beat(-4.0, 20.0, 0.5)),
            4 => Self::Copy { by: rng.beat(24.0, 60.0, 1.0), linked: rng.below(2) == 0, go: rng.below(2) == 0 },
            5 => Self::Trim { left: rng.beat(-out, 0.75, 0.25), right: rng.beat(-0.75, out, 0.25) },
            6 => Self::Reverse,
            7 => Self::Bpm(rng.pick(&[60.0, 97.0, 120.0, 181.0])),
            _ => Self::Mode(rng.pick(&[StretchMode::Raw, StretchMode::Stretch, StretchMode::Repitch, StretchMode::Slice])),
        }
    }

    /// クリップごとに効く操作で、`world` の音を変えるか (続いているクリップどうしの並びも切れる)。
    fn parts(&self, world: &World) -> bool {
        let song = &world.doc.song;
        let clip = world.clip(world.group[0]);
        let events = song.clip_contents[&clip.content_id].audio_events().expect("audio");
        let e = &events[shown_indices(events, clip.content_window())[0]];
        match *self {
            Self::Pitch(semitones) => e.pitch_semitones != semitones,
            Self::Mode(mode) => e.stretch_mode != mode,
            Self::Bpm(bpm) => song.bpm != bpm,
            Self::Reverse => true,
            Self::Tempo(_) | Self::Move(_) | Self::Copy { .. } | Self::Trim { .. } => false,
        }
    }

    /// 並び `n` 個の `i` 番目のクリップだけに掛けるときの操作 (外側の端だけが動く)。
    fn for_piece(&self, i: usize, n: usize) -> Self {
        match *self {
            Self::Trim { left, right } => Self::Trim { left: if i == 0 { left } else { 0.0 }, right: if i + 1 == n { right } else { 0.0 } },
            ref op => op.clone(),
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
            if cut == Cut::Window {
                let (from, to) = (beats[0], beats.get(1).copied().unwrap_or(end));
                self.doc.song.trim_clip(Self::key(id), |c| {
                    c.start_beat = from;
                    c.content_offset_beats += from - start;
                    c.length_beats = to - from;
                });
                group.push(id);
            } else if cut == Cut::Events {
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
            Op::Copy { by, linked, go } => {
                let mut owned = std::collections::HashMap::new();
                let mut copies = Vec::new();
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
                    copies.extend(song.place_clip(TRACK, copy));
                }
                if *go {
                    self.group = copies;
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

impl World {
    /// `group` の `i` 番目のクリップが鳴らしている音を、初めから割っていない 1 つのクリップとして作り直す。頭が無音なら `None`。
    fn standalone(&self, i: usize) -> Option<Self> {
        let (song, clip) = (&self.doc.song, self.clip(self.group[i]));
        let head = heard(song, clip, 0.0)?;
        let events = song.clip_contents[&clip.content_id].audio_events().expect("audio");
        let e = &events[shown_indices(events, clip.content_window())[0]];
        let mut song = song.clone();
        let len = (e.event_start_in_clip_beats + e.event_length_beats).min(clip.content_window().1) - clip.content_window().0;
        let mut alone = AudioEvent {
            id: 1,
            take_id: 0,
            event_start_in_clip_beats: 0.0,
            event_length_beats: len,
            take_head_beats: 0.0,
            take_tail_beats: 0.0,
            ..e.clone()
        };
        let head = head.round() as u64;
        if e.reversed {
            alone.source_end_frames = head;
        } else {
            alone.source_start_frames = head;
        }
        if !e.reads_in_real_time() {
            alone.take_tail_beats = alone.source_window_frames() as f64 / e.take_frames_per_beat(0.0) - len;
        }
        let content = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![alone], next_event_id: 2 }), String::new());
        song.tracks[0].clips = vec![Clip { id: 1, content_id: content, content_offset_beats: 0.0, raw_heads: Vec::new(), ..clip.clone() }];
        Some(Self { doc: Doc::new(song), group: vec![1] })
    }

    /// 操作を掛けるクリップの、伸縮の仕方 (どれも同じ)。
    fn stretch_mode(&self) -> StretchMode {
        let clip = self.clip(self.group[0]);
        let events = self.doc.song.clip_contents[&clip.content_id].audio_events().expect("audio");
        events[shown_indices(events, clip.content_window())[0]].stretch_mode
    }

    /// `group` の `i` 番目のクリップが、中身の片の一部だけを見せているか。
    fn hides_a_part(&self, i: usize) -> bool {
        let clip = self.clip(self.group[i]);
        let events = self.doc.song.clip_contents[&clip.content_id].audio_events().expect("audio");
        let (from, to) = clip.content_window();
        let hides = |e: &AudioEvent| from - e.event_start_in_clip_beats > 1e-6 || e.event_start_in_clip_beats + e.event_length_beats - to > 1e-6;
        shown_indices(events, (from, to)).into_iter().any(|i| hides(&events[i]))
    }

    /// `group` の `i` 番目のクリップの、曲の拍 `beats` で鳴る素材 (窓の外は外す)。
    fn sounds_of(&self, i: usize) -> Vec<(f64, Option<f64>)> {
        let (song, clip) = (&self.doc.song, self.clip(self.group[i]));
        let drawn = Drawn::of(song, &crate::audio_render::TempoMap::from_song(song), clip);
        let (start, end) = clip.song_window();
        grid().filter(|b| (start..end).contains(b)).map(|b| (b, drawn.at(clip.song_to_content_beat(b)))).collect()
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
    (0..1_600).map(|i| 0.013_7 + 0.063 * f64::from(i))
}

fn random_event(rng: &mut Rng) -> AudioEvent {
    AudioEvent {
        pitch_semitones: rng.pick(&[0.0, 0.0, 7.0, -5.0]),
        reversed: rng.below(4) == 0,
        ..raw_event()
    }
}

/// 割ってから操作しても、操作してから割っても (割らなくても)、鳴る音は同じ。クリップを割ったときは、クリップごとに効く操作を
/// 掛けた後は、それぞれが割っていない 1 つのクリップと同じ。
#[test]
fn 割ってから操作しても_操作してから割っても同じ音() {
    for seed in 0..CASES {
        let mut rng = Rng::new(seed);
        let cut = rng.pick(&[Cut::Events, Cut::Clips, Cut::Clips, Cut::Window]);
        let (event, tempo) = (random_event(&mut rng), Tempo::random(&mut rng));
        let mut ats: Vec<f64> = (0..=rng.below(3)).map(|_| rng.beat(0.2, 0.8, 0.05)).collect();
        ats.sort_by(f64::total_cmp);
        ats.dedup();
        let mut ops: Vec<Op> = (0..=rng.below(4)).map(|_| Op::random(&mut rng, cut)).collect();
        // 端の片 (1.6 拍から) を縮め切らない。
        let mut trims = 0;
        ops.retain(|op| {
            trims += usize::from(matches!(op, Op::Trim { .. }));
            trims <= 2 || !matches!(op, Op::Trim { .. })
        });
        // 曲の BPM で離れたクリップは、BPM を戻すとまた続きになる (手本は 1 つずつなので表せない)。
        if let Some(at) = ops.iter().position(|op| matches!(op, Op::Bpm(_))).filter(|_| cut == Cut::Clips) {
            ops.truncate(at + 1);
        }
        let what = format!("種 {seed} {cut:?} {ats:?} {tempo:?} {ops:?}");

        let mut whole = World::new(event.clone(), &tempo);
        let mut pieces = World::new(event, &tempo);
        pieces.cut(cut, &ats);
        if cut == Cut::Window {
            whole.cut(cut, &ats);
        }
        // クリップごとに効く操作の後は、クリップごとの手本と比べる。
        let mut alone: Option<Vec<Option<World>>> = None;
        for (n, op) in std::iter::once(None).chain(ops.iter().map(Some)).enumerate() {
            if let Some(op) = op {
                if cut != Cut::Events && alone.is_none() && op.parts(&pieces) {
                    alone = Some((0..pieces.group.len()).map(|i| pieces.standalone(i)).collect());
                }
                // 逆再生は中身の全部を裏返し、Repitch の速さは隠れた頭から効くので、端を縮めて一部だけを見せているクリップは、見えている
                // 所だけの音と同じにはならない (Raw からの切り替えは、錨があるので同じになる)。
                let repitch = |mode| mode == StretchMode::Repitch;
                let from_hidden_head = match (op, pieces.stretch_mode()) {
                    (Op::Reverse, _) => true,
                    (Op::Pitch(_), was) => repitch(was),
                    (Op::Mode(to), was) => repitch(was) || was == StretchMode::Stretch && repitch(*to),
                    _ => false,
                };
                for (i, one) in alone.iter_mut().flatten().enumerate().filter(|_| from_hidden_head) {
                    if pieces.hides_a_part(i) {
                        *one = None;
                    }
                }
                pieces.apply(op);
                whole.apply(op);
                let n = pieces.group.len();
                for (i, one) in alone.iter_mut().flatten().enumerate() {
                    one.iter_mut().for_each(|one| one.apply(&op.for_piece(i, n)));
                }
            }
            let Some(alone) = &mut alone else {
                for ((a, b), beat) in whole.sounds().into_iter().zip(pieces.sounds()).zip(grid()) {
                    assert!(same(a, b), "{what} 操作 {n} まで 拍 {beat}: 割らない {a:?} / 割った {b:?}");
                }
                continue;
            };
            for (i, slot) in alone.iter_mut().enumerate() {
                let Some(one) = slot else { continue };
                // 曲の BPM で伸びて隣に当たったクリップは、もう同じ所を鳴らしていない。
                let (a, b) = (one.clip(one.group[0]).song_window(), pieces.clip(pieces.group[i]).song_window());
                if !same_beat(a.0, b.0) || !same_beat(a.1, b.1) {
                    *slot = None;
                    continue;
                }
                for ((beat, a), (_, b)) in one.sounds_of(0).into_iter().zip(pieces.sounds_of(i)) {
                    assert!(same(a, b), "{what} 操作 {n} まで クリップ {i} 拍 {beat}: 割らない {a:?} / 割った {b:?}");
                }
            }
        }
        if alone.is_none() && cut != Cut::Window {
            whole.cut(cut, &ats);
            for ((a, b), beat) in whole.sounds().into_iter().zip(pieces.sounds()).zip(grid()) {
                assert!(same(a, b), "{what} 後から割った 拍 {beat}: {a:?} / {b:?}");
            }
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

/// 4 つに割った中身を、テンポの違う所に居る 3 つのクリップとセルで見る曲。どのクリップでも、どの片の頭の素材も、ほかから片を
/// 移調しても、その片を窓に隠して後で現しても、独立させても、取り消しても、写しておいて後から貼っても変わらない。
#[test]
fn リンクした片を移調しても_どこから見ても頭の素材は変わらない() {
    const PIECE: f64 = 2.0;
    for seed in 0..CASES {
        let mut rng = Rng::new(seed ^ 0x11C4);
        let (event, tempo) = (random_event(&mut rng), Tempo::random(&mut rng));
        let mut world = World::new(event, &tempo);
        world.cut(Cut::Events, &[0.25, 0.5, 0.75]);
        let content = world.doc.song.tracks[0].clips[0].content_id;
        let song = &mut world.doc.song;
        for (id, start_beat) in [(2, 24.0), (3, 44.0)] {
            song.tracks[0].clips.push(Clip { id, start_beat, length_beats: 8.0, content_id: content, ..Clip::default() });
        }
        let cell = Clip { id: 4, length_beats: 8.0, content_id: content, ..Clip::default() };
        song.tracks[0].put_session_clip(SessionClip { scene_id: 1, clip: cell, launch: LaunchSettings::default() });
        song.tracks[0].next_clip_id = 5;
        world.settle();
        let ids = [1, 2, 3, 4];
        // 頭を隠している間にテンポを変えて戻すと、どの片も take の頭から読むのとは違う所を鳴らす。
        for by in [PIECE, 0.0, -PIECE] {
            if by == 0.0 {
                Tempo::random(&mut rng).on(&mut world.doc.song);
            }
            for id in ids {
                world.doc.song.trim_clip(World::key(id), |c| {
                    c.start_beat = if id == 4 { 0.0 } else { c.start_beat + by };
                    c.content_offset_beats += by;
                    c.length_beats -= by;
                });
            }
            world.settle();
        }
        let sounds = |song: &Song, clip: &Clip, k: usize| {
            let tempos = RawTempos::of(song);
            let tempo = tempos.for_clip(song.is_session_clip(World::key(clip.id)));
            Drawn::of(song, tempo, clip).at(k as f64 * PIECE + 1e-6)
        };
        let want: Vec<Vec<Option<f64>>> = ids.iter().map(|&id| (0..4).map(|k| sounds(&world.doc.song, world.clip(id), k)).collect()).collect();
        let mut windows = [(0, 3); 4];
        let mut copied: Option<(usize, Clip, ClipContent)> = None;
        let mut log = Vec::new();
        for _ in 0..8 {
            let i = rng.below(4);
            let key = World::key(ids[i]);
            let what = rng.below(6);
            let before = world.doc.song.clone();
            match what {
                0 | 1 => {
                    let events = before.clip_contents[&world.clip(ids[i]).content_id].audio_events().expect("audio");
                    let k = rng.below(4);
                    let at = events.iter().position(|e| same_beat(e.event_start_in_clip_beats, k as f64 * PIECE)).expect("片");
                    let by = rng.pick(&[-12.0, 3.0, 12.0]);
                    world.doc.song.remap_audio_events(&[(key, vec![at])], |_| true, |e| e.pitch_semitones = by);
                    log.push(format!("移調 {} の {k} を {by}", ids[i]));
                    if rng.below(4) == 0 {
                        // 取り消し。
                        world.settle();
                        world.doc = Doc::new(before);
                        log.push("取り消し".into());
                    }
                }
                2 | 3 => {
                    let from = rng.below(4);
                    windows[i] = (from, from + rng.below(4 - from));
                    let (from, len) = (from as f64 * PIECE, (windows[i].1 - windows[i].0 + 1) as f64 * PIECE);
                    let is_cell = i == 3;
                    world.doc.song.trim_clip(key, |c| {
                        c.start_beat = if is_cell { 0.0 } else { c.content_to_song_beat(from) };
                        c.content_offset_beats = from;
                        c.length_beats = len;
                    });
                    log.push(format!("窓 {} {:?}", ids[i], windows[i]));
                }
                4 => {
                    world.doc.song.unshare_clip(key);
                    log.push(format!("独立 {}", ids[i]));
                }
                _ if i < 3 && copied.is_none() => {
                    let mut copy = world.clip(ids[i]).clone();
                    world.doc.song.raw_head_carrier().carry(key, &mut copy);
                    let content = world.doc.song.clip_contents[&copy.content_id].clone();
                    copied = Some((windows[i].0 + 4 * i, copy, content));
                    log.push(format!("写す {}", ids[i]));
                }
                _ => {}
            }
            world.settle();
            let song = &world.doc.song;
            for (i, &id) in ids.iter().enumerate() {
                for (k, &want) in want[i].iter().enumerate().take(windows[i].1 + 1).skip(windows[i].0) {
                    let got = sounds(song, world.clip(id), k);
                    assert!(same(got, want), "種 {seed} {tempo:?} {log:?} クリップ {id} の片 {k}: {want:?} → {got:?}");
                }
            }
        }
        let Some((from, mut copy, then)) = copied else { continue };
        let Some(now) = world.doc.song.clip_contents.get(&copy.content_id).cloned() else { continue };
        copy.fit_raw_heads(&then, &now, &MediaRemap::default());
        copy.start_beat = 64.0;
        let id = world.doc.song.place_clip(TRACK, Clip { id: 0, ..copy }).expect("貼れる");
        world.settle();
        let got = sounds(&world.doc.song, world.clip(id), from % 4);
        assert!(same(got, want[from / 4][from % 4]), "種 {seed} {tempo:?} {log:?} 貼った: {:?} → {got:?}", want[from / 4][from % 4]);
    }
}

/// 対の映像と音声 (同じ素材・同じ拍) に同じ編集を重ねても、どの拍でも同じ時刻の素材を出す。割る・動かす・端を動かす・写す・消す・
/// セルにする・貼る・テンポを変える。
#[test]
fn 対の映像と音声は_同じ編集を重ねてもずれない() {
    const PAIR: [u32; 2] = [1, 2];
    fn covers<E: TimedEvent>(e: &E, beat: f64) -> bool {
        (e.start()..e.end()).contains(&beat)
    }
    /// クリップが content の拍 `beat` で出す素材の時刻 (秒)。
    fn secs_at(song: &Song, clip: &Clip, tempo: &crate::audio_render::TempoMap<'_>, is_cell: bool, beat: f64) -> Option<f64> {
        let origin = clip.measured_from(is_cell);
        let from = |a: f64| tempo.seconds_between(origin + a, origin + beat);
        match &song.clip_contents[&clip.content_id] {
            ClipContent::Audio(a) => {
                let e = a.events.iter().find(|e| covers(*e, beat))?;
                assert!(e.reads_in_real_time(), "対の音声は元の速さのまま: {:?}", e.stretch_mode);
                let take = e.take_start_in_clip_beats();
                let start = clip.raw_start(e, &|x, y| tempo.seconds_between(origin + take + x, origin + take + y) * 48_000.0);
                Some((e.frame_at(start) + from(take) * 48_000.0) / 48_000.0)
            }
            ClipContent::Video(v) => {
                let e = v.events.iter().find(|e| covers(*e, beat))?;
                #[allow(clippy::cast_precision_loss)]
                Some(clip.video_micros(e, &from) as f64 / 1e6)
            }
            _ => None,
        }
    }
    let mut compared = 0;
    for seed in 0..CASES {
        let mut rng = Rng::new(seed + 40_000);
        let event = AudioEvent { source_start_frames: 480_000, source_end_frames: FRAMES, ..raw_event() };
        let mut base = song(event, 48_000);
        // 鳴らし方は、動画を取り込んだときの対の音声のもの。
        let span = base.imported_span(ImportedSound::OfVideo, Some(0.0), 48_000, FRAMES);
        for content in base.clip_contents.values_mut() {
            if let ClipContent::Audio(a) = content {
                (a.events[0].stretch_mode, a.events[0].beat_markers) = (span.stretch_mode, span.markers.clone());
            }
        }
        let video = VideoEvent { source_id: 1, event_length_beats: 8.0, source_start_micros: 10_000_000, source_end_micros: 41_000_000, ..VideoEvent::default() };
        let content_id = base.alloc_content(ClipContent::Video(VideoContent::of(vec![video])), String::new());
        base.tracks.push(Track { id: 2, clips: vec![Clip { id: 1, length_beats: 8.0, content_id, ..Clip::default() }], next_clip_id: 2, ..Track::default() });
        Tempo::random(&mut rng).on(&mut base);
        let mut doc = Doc::new(base);
        let mut log = Vec::new();
        let mut far = 40.0;
        for _ in 0..8 {
            let ids: Vec<u32> = doc.song.tracks[0].clips.iter().map(|c| c.id).collect();
            let Some(&id) = ids.get(rng.below(ids.len().max(1))) else { break };
            let keys = PAIR.map(|track_id| ClipKey { track_id, clip_id: id });
            let (start, end) = doc.song.clip_by_key(keys[0]).expect("対").song_window();
            let kind = rng.below(9);
            log.push((kind, id));
            match kind {
                0 | 1 => {
                    let at = start + (end - start) * rng.beat(0.2, 0.8, 0.1);
                    doc.edit(|s| keys.map(|k| s.split_clip(k, &[at])));
                }
                2 => {
                    doc.edit(|s| keys.map(|k| s.clip_by_key_mut(k).expect("対").start_beat = far));
                    far += 12.0;
                }
                3 => {
                    // 右へ縮めるか、隠れた所を戻す。
                    let hidden = doc.song.clip_by_key(keys[0]).expect("対").content_offset_beats.min(1.0);
                    let by = if rng.below(2) == 0 { (end - start) * 0.3 } else { -hidden };
                    doc.edit(|s| {
                        for k in keys {
                            s.trim_clip(k, |c| {
                                c.start_beat += by;
                                c.content_offset_beats += by;
                                c.length_beats -= by;
                            });
                        }
                    });
                }
                4 => {
                    let new = 1 + doc.song.tracks.iter().flat_map(Track::all_clips).map(|c| c.id).max().unwrap_or(0);
                    doc.edit(|s| {
                        for k in keys {
                            let copy = Clip { id: new, start_beat: far, ..s.clip_by_key(k).expect("対").clone() };
                            let track = s.track_by_id_mut(k.track_id).expect("トラック");
                            track.clips.push(copy);
                            track.next_clip_id = new + 1;
                        }
                    });
                    far += 12.0;
                }
                5 if ids.len() > 1 => {
                    doc.edit(|s| s.tracks.iter_mut().for_each(|t| t.clips.retain(|c| c.id != id)));
                }
                6 => {
                    let new = 1 + doc.song.tracks.iter().flat_map(Track::all_clips).map(|c| c.id).max().unwrap_or(0);
                    let span = (start + (end - start) * 0.25, end);
                    doc.edit(|s| {
                        for k in keys {
                            let piece = s.clip_by_key(k).expect("対").piece(span.0, span.1).expect("片");
                            let clip = Clip { id: new, start_beat: 0.0, ..piece };
                            let track = s.track_by_id_mut(k.track_id).expect("トラック");
                            track.session_clips.push(SessionClip { scene_id: new, clip, launch: LaunchSettings::default() });
                            track.next_clip_id = new + 1;
                        }
                    });
                }
                7 => {
                    // クリップボードを通す。
                    let new = 1 + doc.song.tracks.iter().flat_map(Track::all_clips).map(|c| c.id).max().unwrap_or(0);
                    doc.edit(|s| {
                        for k in keys {
                            let mut copy = s.clip_by_key(k).expect("対").clone();
                            s.raw_head_carrier().carry(k, &mut copy);
                            let content = s.clip_contents[&copy.content_id].clone();
                            copy.fit_raw_heads(&content, &content, &MediaRemap::default());
                            let track = s.track_by_id_mut(k.track_id).expect("トラック");
                            track.clips.push(Clip { id: new, start_beat: far, ..copy });
                            track.next_clip_id = new + 1;
                        }
                    });
                    far += 12.0;
                }
                _ => {
                    let tempo = Tempo::random(&mut rng);
                    doc.edit(|s| tempo.on(s));
                }
            }
            let tempos = RawTempos::of(&doc.song);
            let [audio, video] = [0, 1].map(|t| {
                let track = &doc.song.tracks[t];
                track.clips.iter().map(|c| (c, false)).chain(track.session_clips.iter().map(|c| (&c.clip, true))).collect::<Vec<_>>()
            });
            assert_eq!(audio.len(), video.len());
            for ((a, is_cell), (v, _)) in audio.into_iter().zip(video) {
                let (lo, hi) = a.content_window();
                assert_eq!((lo, hi), v.content_window());
                for step in [0.01, 0.3, 0.55, 0.97] {
                    let beat = lo + (hi - lo) * step;
                    let at = |c| secs_at(&doc.song, c, tempos.for_clip(is_cell), is_cell, beat);
                    let (Some(a_secs), Some(v_secs)) = (at(a), at(v)) else { panic!("種 {seed} {log:?}: 中身が無い") };
                    // 素材の外は、音は無音、映像は端のコマ。
                    let a_secs = a_secs.clamp(10.0, 41.0);
                    assert!((a_secs - v_secs).abs() < 2e-3, "種 {seed} {log:?} クリップ {} 拍 {beat}: 音 {a_secs} / 映像 {v_secs}", a.id);
                    compared += 1;
                }
            }
        }
    }
    assert!(compared > 50_000, "{compared}");
}

/// セルと、伸縮する音と混ざった中身では、割っても移調しても、曲の BPM を変えると Raw の音は**同じ拍から、同じ秒だけ、同じ素材**で鳴る。
/// クリップとセルの長さは変わらない。
#[test]
fn bpm_を変えても_セルと混ざった中身の_raw_の音は変わらない() {
    let mut compared = 0;
    for seed in 0..CASES {
        let mut rng = Rng::new(seed + 90_000);
        let is_cell = rng.below(2) == 0;
        // 混ざった中身か (アレンジのクリップは、全部が Raw なら窓ごと伸縮する)。
        let mixed = !is_cell || rng.below(2) == 0;
        let raw = |id, start, len, from: u64| AudioEvent {
            id,
            event_start_in_clip_beats: start,
            event_length_beats: len,
            source_start_frames: from,
            source_end_frames: from + (len * 24_000.0) as u64,
            ..raw_event()
        };
        let mut base = song(raw_event(), 48_000);
        let clip = base.tracks[0].clips[0].clone();
        let mut events = vec![raw(1, 0.0, 1.5, 100_000), raw(2, 3.0, 2.0, 400_000)];
        if mixed {
            events.push(AudioEvent { id: 3, stretch_mode: StretchMode::Stretch, ..raw_event() });
        }
        *base.clip_contents.get_mut(&clip.content_id).expect("中身") = ClipContent::Audio(AudioContent { events, next_event_id: 4 });
        // 1 つめの音の途中から見せることもある。
        let from = rng.pick(&[0.0, 0.0, 0.5]);
        let clip = Clip { content_offset_beats: from, length_beats: 8.0 - from, ..clip };
        base.tracks[0].clips = Vec::new();
        if is_cell {
            base.tracks[0].put_session_clip(SessionClip { scene_id: 1, clip, launch: LaunchSettings::default() });
        } else {
            base.tracks[0].clips.push(Clip { start_beat: 8.0, ..clip });
        }
        let key = World::key(1);
        let mut doc = Doc::new(base);
        // 音 `take` の、見えている頭の拍と、そこから 0.02 秒ごとの素材。
        let play = |song: &Song, take: u32| {
            let mut song = song.clone();
            let clip = song.clip_by_key(key).expect("クリップ").clone();
            let Some(ClipContent::Audio(a)) = song.clip_contents.get_mut(&clip.content_id) else { panic!("audio") };
            a.events.retain(|e| e.take_key() == take);
            let head = a.events.iter().map(|e| e.event_start_in_clip_beats).fold(f64::INFINITY, f64::min).max(clip.content_window().0);
            let drawn = Drawn::of(&song, &crate::audio_render::TempoMap::from_song(&song), &clip);
            let beats = (0..100).map(|i| head + (0.003 + 0.02 * f64::from(i)) * f64::from(song.bpm) / 60.0);
            (head, beats.map(|b| (b < clip.content_window().1).then(|| drawn.at(b))).collect::<Vec<_>>())
        };
        let mut log = Vec::new();
        for _ in 0..8 {
            let clip = doc.song.clip_by_key(key).expect("クリップ").clone();
            let kind = rng.below(4);
            log.push(kind);
            match kind {
                0 => {
                    let at = rng.beat(0.6, 7.0, 0.1);
                    doc.edit(|s| s.cut_clip_contents(&[(key, vec![at])]));
                }
                1 => {
                    let semitones = rng.pick(&[-12.0, 0.0, 5.0]);
                    let take = rng.pick(&[1, 2]);
                    let events = doc.song.clip_contents[&clip.content_id].audio_events().expect("audio");
                    let shown = shown_indices(events, clip.content_window()).into_iter().filter(|&i| events[i].take_key() == take).collect();
                    doc.edit(|s| s.remap_audio_events(&[(key, shown)], |_| true, |e| e.pitch_semitones = semitones));
                }
                _ => {
                    let bpm = rng.pick(&[60.0, 97.0, 120.0, 181.0]);
                    let before = [1, 2].map(|take| play(&doc.song, take));
                    doc.edit(|s| s.set_bpm(bpm));
                    let what = format!("種 {seed} セル {is_cell} 混ざる {mixed} 頭 {from} {log:?} → {bpm}");
                    let now = doc.song.clip_by_key(key).expect("クリップ");
                    assert_eq!((now.start_beat, now.length_beats, now.content_offset_beats), (clip.start_beat, clip.length_beats, clip.content_offset_beats), "{what}");
                    for (take, before) in [1, 2].into_iter().zip(before) {
                        let after = play(&doc.song, take);
                        assert!((before.0 - after.0).abs() < 1e-6, "{what}: 音 {take} の頭 {} → {}", before.0, after.0);
                        for (i, pair) in before.1.iter().zip(&after.1).enumerate() {
                            // 窓の外は比べない。音の終わりは、拍の折れ線の丸めの分だけずれる。
                            let (Some(a), Some(b)) = pair else { continue };
                            let edge = |v: &[Option<Option<f64>>]| v.get(i + 1).is_none_or(|n| n.flatten().is_none());
                            let ok = match (a, b) {
                                (Some(a), Some(b)) => (a - b).abs() <= TOLERANCE,
                                (None, None) => true,
                                (Some(_), None) => edge(&before.1),
                                (None, Some(_)) => edge(&after.1),
                            };
                            assert!(ok, "{what}: 音 {take} の {} 秒 {a:?} → {b:?}", 0.02 * i as f64);
                            compared += usize::from(a.is_some());
                        }
                    }
                }
            }
        }
    }
    assert!(compared > 50_000, "{compared}");
}
