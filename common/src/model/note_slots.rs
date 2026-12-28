//! ノートを置くと書き換わる所の値の控え。カーソルキーのように、押し始めの姿から何度も置き直す操作が、置く前の姿へ戻すのと、
//! 間にほかの編集が入っていないかを見るのに使う。

use super::{ClipContent, ClipKey, ContentId, MidiContent, NoteChordBasis, NoteLanding, Song};

/// [`Song::land_notes`] が書き換える所の、ある時点の値。
#[derive(Debug, Clone, PartialEq)]
pub struct NoteSlots {
    contents: Vec<(ContentId, Option<MidiContent>)>,
    clips: Vec<(ClipKey, Option<ClipSlot>)>,
}

/// クリップ 1 つの、[`Song::land_notes`] が書く値と、見せている中身。
#[derive(Debug, Clone, PartialEq)]
struct ClipSlot {
    content_id: ContentId,
    start_beat: f64,
    length_beats: f64,
    content_offset_beats: f64,
    basis: Vec<NoteChordBasis>,
}

impl NoteSlots {
    /// 控えている中身。
    pub fn contents_mut(&mut self) -> impl Iterator<Item = &mut MidiContent> {
        self.contents.iter_mut().filter_map(|(_, content)| content.as_mut())
    }

    /// 同じ所の、`song` での値。
    #[must_use]
    pub fn reread(&self, song: &Song) -> Self {
        song.read_slots(self.contents.iter().map(|(id, _)| *id).collect(), self.clips.iter().map(|(key, _)| *key).collect())
    }
}

impl Song {
    /// `landing` で書き換わる所と着いた先、クリップ `clips` の、今の値。着いた先が動いたら、置いた拍はもう当てにならない。
    #[must_use]
    pub fn note_slots(&self, landing: &NoteLanding, clips: impl IntoIterator<Item = ClipKey>) -> NoteSlots {
        let (mut ids, mut keys) = landing.touched();
        keys.extend(clips);
        keys.sort_by_key(|k| (k.track_id, k.clip_id));
        keys.dedup();
        ids.extend(keys.iter().filter_map(|key| Some(self.clip_by_key(*key)?.content_id)));
        ids.sort_unstable();
        ids.dedup();
        self.read_slots(ids, keys)
    }

    fn read_slots(&self, ids: Vec<ContentId>, keys: Vec<ClipKey>) -> NoteSlots {
        let content = |id| match self.clip_contents.get(&id) {
            Some(ClipContent::Midi(content)) => Some(content.clone()),
            _ => None,
        };
        let slot = |key| {
            self.clip_by_key(key).map(|clip| ClipSlot {
                content_id: clip.content_id,
                start_beat: clip.start_beat,
                length_beats: clip.length_beats,
                content_offset_beats: clip.content_offset_beats,
                basis: clip.chord_basis.notes.clone(),
            })
        };
        NoteSlots {
            contents: ids.into_iter().map(|id| (id, content(id))).collect(),
            clips: keys.into_iter().map(|key| (key, slot(key))).collect(),
        }
    }

    /// `slots` の値へ戻す。ノートの番号は戻さない (一度使った番号を別のノートに付けると、残っている記録が当たる)。
    pub fn put_note_slots(&mut self, slots: &NoteSlots) {
        for (id, content) in &slots.contents {
            if let (Some(content), Some(ClipContent::Midi(now))) = (content, self.clip_contents.get_mut(id)) {
                let next_note_id = content.next_note_id.max(now.next_note_id);
                *now = MidiContent { next_note_id, ..content.clone() };
            }
        }
        for (key, slot) in &slots.clips {
            let (Some(slot), Some(clip)) = (slot, self.clip_by_key_mut(*key)) else { continue };
            clip.start_beat = slot.start_beat;
            clip.length_beats = slot.length_beats;
            clip.content_offset_beats = slot.content_offset_beats;
            clip.chord_basis.notes.clone_from(&slot.basis);
        }
    }
}
