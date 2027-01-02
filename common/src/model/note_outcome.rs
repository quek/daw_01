//! ノートを置いた結果を、画面に描く形で返す ([`Song::note_outcome`])。掴んでいる間の絵と、置いた後の知らせが使う。
//!
//! 何がどう変わるかは [`Song::plan_note_landing`] が決めたもので、ここは軸の拍に直すだけ。

use std::collections::{BTreeMap, HashMap, HashSet};

use super::note_overlap::end_of;
use super::note_room::Span;
use super::{BEAT_EPS, ClipContent, ClipKey, ContentId, Note, NoteFeel, NoteKey, NoteLanding, Song, beat_in_span};

/// 描くノート 1 つ (軸の拍)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoteShape {
    pub key: NoteKey,
    pub start: f64,
    pub len: f64,
    /// クリップの窓に見えている長さ。`None` = 窓の外に隠れている。
    pub sounding: Option<f64>,
    pub pitch: u8,
    pub velocity: u8,
    pub feel: NoteFeel,
    /// [`Note::probability`] (歌うトラックでも書いてある値のまま)。
    pub probability: u8,
}

/// 置いた結果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NoteOutcome {
    /// 置いたノートの、置いた後の姿 (渡した順)。
    pub placed: Vec<NoteShape>,
    /// 置いたノートが、同じ中身を見せるほかのクリップでも動く姿。
    pub copies: Vec<NoteShape>,
    /// 置いたノートに覆われて、無くなる部分 (見えているクリップごと)。
    pub lost: Vec<NoteShape>,
    /// `lost` のノートの数 (同じ中身を見せるクリップがいくつあっても 1 つ)。
    pub cut: usize,
    /// 新しく鳴り出すノート。
    pub appeared: Vec<NoteShape>,
    /// ほかの写しで鳴らなくなるノート (今の所)。
    pub silenced: Vec<NoteShape>,
    /// 広がる窓: クリップ、今の窓、広がった後の窓。
    pub grown: Vec<(ClipKey, Span, Span)>,
}

/// 中身ごとのノートの表。同じ中身を何度も引くので 1 回だけ作る。
struct Notes<'a> {
    of: Box<dyn Fn(ContentId) -> &'a [Note] + 'a>,
    index: HashMap<ContentId, HashMap<u32, &'a Note>>,
}

impl<'a> Notes<'a> {
    fn get(&mut self, content: ContentId, note: u32) -> Option<&'a Note> {
        let Self { of, index } = self;
        index.entry(content).or_insert_with(|| of(content).iter().map(|n| (n.id, n)).collect()).get(&note).copied()
    }
}

impl Song {
    /// 計画 `landing` を今書いたときの結果。
    #[must_use]
    pub fn note_outcome(&self, landing: &NoteLanding) -> NoteOutcome {
        let old_notes = |id: ContentId| self.clip_contents.get(&id).and_then(ClipContent::notes).unwrap_or_default();
        let new_notes = |id: ContentId| landing.notes_after(id).unwrap_or_else(|| old_notes(id));
        let mut old = Notes { of: Box::new(old_notes), index: HashMap::new() };
        let mut new = Notes { of: Box::new(new_notes), index: HashMap::new() };
        // `(中身, 中身の 0 拍, 今の窓, 置いた後の窓)`。
        let mut clips: HashMap<ClipKey, Option<(ContentId, f64, Span, Span)>> = HashMap::new();
        let mut clip = |key: ClipKey| {
            *clips.entry(key).or_insert_with(|| {
                let clip = self.clip_by_key(key)?;
                let origin = self.editor_origin_beat(key);
                let (start, end) = clip.content_window();
                let now = (origin + start, origin + end);
                let after = landing.windows().iter().find(|(k, _)| *k == key).map_or(now, |(_, w)| *w);
                Some((clip.content_id, origin, now, after))
            })
        };
        let shape = |key: NoteKey, n: &Note, origin: f64, window: Span| {
            let start = origin + n.start_beat;
            let sounding = beat_in_span(start, window.0, window.1).then(|| n.duration_beats.min(window.1 - start).max(0.0));
            let Note { pitch, velocity, feel, probability, .. } = *n;
            NoteShape { key, start, len: n.duration_beats, sounding, pitch, velocity, feel, probability }
        };
        let mut after = |key: NoteKey| {
            let (content, origin, _, window) = clip(key.clip)?;
            Some(shape(key, new.get(content, key.note)?, origin, window))
        };
        let placed: Vec<NoteShape> = landing.placed().iter().filter_map(|p| after(p.to)).collect();
        let appeared = landing.appeared().iter().filter_map(|&key| after(key)).collect();
        let silenced = landing.silenced().iter().filter_map(|&key| {
            let (content, origin, window, _) = clip(key.clip)?;
            Some(shape(key, old.get(content, key.note)?, origin, window))
        });
        let silenced = silenced.collect();
        // 動いたノートと覆われたノートは、その中身を見せる全部のクリップで変わる。窓は写しごとに違うので、置いた先では
        // 見えない所が切れることもある。
        let mut changed: BTreeMap<ContentId, (Vec<u32>, Vec<u32>)> = BTreeMap::new();
        for p in landing.placed() {
            if let Some((content, ..)) = clip(p.to.clip) {
                changed.entry(content).or_default().0.push(p.to.note);
            }
        }
        for &(content, note) in landing.lost() {
            changed.entry(content).or_default().1.push(note);
        }
        let known: HashSet<NoteKey> = landing.placed().iter().map(|p| p.to).chain(landing.appeared().iter().copied()).collect();
        let (mut copies, mut lost, mut cut) = (Vec::new(), Vec::new(), HashSet::new());
        for (content, (moved, covered)) in changed {
            for (key, _, (start, end)) in self.viewers(content, landing.windows()) {
                let origin = self.editor_origin_beat(key);
                let window = (origin + start, origin + end);
                let moved = moved.iter().map(|&note| NoteKey { clip: key, note }).filter(|key| !known.contains(key));
                let moved = moved.filter_map(|key| Some(shape(key, new.get(content, key.note)?, origin, window)));
                copies.extend(moved.filter(|s| s.sounding.is_some()));
                for &note in &covered {
                    // もともと鳴っていない写しでは、何も無くならない。
                    let was = old.get(content, note).filter(|was| beat_in_span(was.start_beat, start, end));
                    let Some(was) = was else { continue };
                    let part = |start: f64, end: f64| Note { start_beat: start, duration_beats: end - start, ..was.clone() };
                    let left = new.get(content, note).map_or((end_of(was), end_of(was)), |n| (n.start_beat, end_of(n)));
                    let parts = [part(was.start_beat, left.0), part(left.1, end_of(was))];
                    let parts = parts.iter().filter(|n| n.duration_beats > BEAT_EPS);
                    let parts = parts.map(|n| shape(NoteKey { clip: key, note }, n, origin, window));
                    for part in parts.filter(|s| s.sounding.is_some()) {
                        lost.push(part);
                        cut.insert((content, note));
                    }
                }
            }
        }
        let grown = landing.windows().iter().filter_map(|&(key, to)| Some((key, clip(key)?.2, to))).collect();
        NoteOutcome { placed, copies, lost, cut: cut.len(), appeared, silenced, grown }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Clip, MidiContent, NoteSource, NoteWant, Track};

    /// 4 拍のクリップ 2 つが接している (中身は別)。
    fn song() -> Song {
        let mut song = Song::default();
        song.tracks.clear();
        let mut track = Track { id: 1, ..Track::default() };
        let notes = |list: &[(f64, f64)]| {
            let note = |(&(start_beat, duration_beats), id)| Note { id, start_beat, duration_beats, pitch: 60, ..Note::default() };
            let notes: Vec<Note> = list.iter().zip(1..).map(note).collect();
            ClipContent::Midi(MidiContent { next_note_id: notes.len() as u32 + 1, notes, ..MidiContent::default() })
        };
        for (id, list) in [(1, &[(3.0, 1.0), (6.0, 1.0)][..]), (2, &[(0.0, 4.0)][..])] {
            let content_id = song.alloc_content(notes(list), String::new());
            let start_beat = f64::from(id - 1) * 4.0;
            track.clips.push(Clip { id, start_beat, length_beats: 4.0, content_id, ..Clip::default() });
        }
        song.tracks.push(track);
        song
    }

    fn outcome(song: &Song, clip: u32, start: f64, len: f64) -> NoteOutcome {
        let from = NoteKey { clip: ClipKey { track_id: 1, clip_id: clip }, note: 1 };
        let want = NoteWant { source: NoteSource::Move(from), start, len: Some(len), pitch: 60 };
        song.note_outcome(&song.plan_note_landing(&[want], None).expect("置ける"))
    }

    fn spans(shapes: &[NoteShape]) -> Vec<(u32, f64, f64, Option<f64>)> {
        shapes.iter().map(|s| (s.key.clip.clip_id, s.start, s.len, s.sounding)).collect()
    }

    #[test]
    fn 隣へ置いた結果は切れる部分まで分かる() {
        // 1 つ目の終わりのノートを、2 つ目の長いノートの真ん中へ。
        let out = outcome(&song(), 1, 5.0, 1.0);
        assert_eq!(spans(&out.placed), [(2, 5.0, 1.0, Some(1.0))]);
        assert_eq!(spans(&out.lost), [(2, 5.0, 3.0, Some(3.0))], "置いた所から後ろが無くなる");
        assert_eq!((out.appeared.len(), out.silenced.len(), out.grown.len()), (0, 0, 0));
        // 尻が隣にかかると、境目までしか鳴らない。
        assert_eq!(spans(&outcome(&song(), 1, 3.5, 1.0).placed), [(1, 3.5, 1.0, Some(0.5))]);
    }

    #[test]
    fn 伸びる窓と鳴り出すノートが分かる() {
        // 2 つ目を離して置き、1 つ目の終わりのノートを空きへ出すと、隠れていた 6 拍のノートが鳴り出す。
        let mut song = song();
        song.tracks[0].clips[1].start_beat = 16.0;
        let out = outcome(&song, 1, 5.0, 1.0);
        assert_eq!(out.grown, [(ClipKey { track_id: 1, clip_id: 1 }, (0.0, 4.0), (0.0, 8.0))]);
        assert_eq!(spans(&out.appeared), [(1, 6.0, 1.0, Some(1.0))]);
        // ミュートしたノートは鳴り出さない。
        let content = song.tracks[0].clips[0].content_id;
        song.clip_contents.get_mut(&content).and_then(ClipContent::notes_mut).expect("ノート")[1].muted = true;
        assert_eq!(outcome(&song, 1, 5.0, 1.0).appeared, []);
    }

    /// 同じ中身を見せるクリップでは、動いた後の姿・鳴らなくなる所・切れる所が、それぞれの窓で返る。
    #[test]
    fn 写しで変わる所が写しの窓で分かる() {
        let mut song = song();
        // 2 つ目を 1 つ目の写しにし、窓を広く (中身の 0〜8 拍。6 拍のノートも鳴る)。間を空ける。
        let content_id = song.tracks[0].clips[0].content_id;
        let copy = &mut song.tracks[0].clips[1];
        (copy.content_id, copy.start_beat, copy.length_beats) = (content_id, 20.0, 8.0);
        let out = outcome(&song, 1, 2.0, 1.0);
        assert_eq!((spans(&out.placed), spans(&out.copies)), (vec![(1, 2.0, 1.0, Some(1.0))], vec![(2, 22.0, 1.0, Some(1.0))]));
        // 1 つ目の右をふさいで長く引くと、写しでだけ鳴っていた 6 拍のノートの前が覆われる。
        let blocker = song.alloc_content(ClipContent::Midi(MidiContent::default()), String::new());
        song.tracks[0].clips.push(Clip { id: 3, start_beat: 4.0, length_beats: 4.0, content_id: blocker, ..Clip::default() });
        let out = outcome(&song, 1, 3.0, 3.5);
        assert_eq!((spans(&out.lost), out.cut), (vec![(2, 26.0, 0.5, Some(0.5))], 1));
        song.tracks[0].clips.pop();
        // 6 拍のノートの始まりが見えない片 (中身の 6.5 拍から後ろ) では、もともと鳴っていないので、切っても何も出ない。
        song.tracks[0].clips.push(Clip { id: 4, start_beat: 40.0, length_beats: 1.5, content_offset_beats: 6.5, content_id, ..Clip::default() });
        song.tracks[0].clips[0].length_beats = 8.0;
        assert_eq!(spans(&outcome(&song, 1, 6.75, 0.1).lost), [(1, 6.75, 0.25, Some(0.25)), (2, 26.75, 0.25, Some(0.25))]);
        song.tracks[0].clips.pop();
        song.tracks[0].clips[0].length_beats = 4.0;
        // 1 つ目の窓だけを左へ伸ばして出すと、写しでは鳴らなくなる。印は元の所。
        song.tracks[0].clips[0].start_beat = 8.0;
        let out = outcome(&song, 1, 7.0, 1.0);
        assert_eq!(spans(&out.silenced), [(2, 23.0, 1.0, Some(1.0))]);
    }
}
