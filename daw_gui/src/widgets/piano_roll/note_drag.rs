//! ノートの移動 / 長さ変更 / 伸縮の drag の、対象の決定 (press) と確定 (release)。

use super::geometry::NoteDragMap;
use super::*;
use crate::app::{AppData, NotePlacement, PlaceKind};
use common::model::{NoteRoom, NoteSource, NoteWant};

/// 掴んだノート `grabbed` と一緒に動く `ids` の、press 時の値と、置ける所。ロック中のトラックのノートは編集されないので
/// 含めない。
pub(super) fn drag_anchors(
    app: &AppData,
    notes: &[Note],
    ids: &[NoteKey],
    grabbed: NoteKey,
) -> (Vec<NoteDragAnchor>, NoteRoom) {
    let song = app.cur.song_doc.song();
    let ids: HashSet<NoteKey> = ids.iter().copied().collect();
    let mut notes: Vec<&Note> = notes.iter().filter(|n| ids.contains(&n.id) && !n.style.locked).collect();
    let room = song.note_room(notes.iter().map(|n| n.id.clip));
    // 同じノートが複数のクリップに出ているときは、掴んだノート、鳴っている側、掴んだクリップの側、先のものの順に本体を選ぶ。
    let hushed = |n: &Note| n.id != grabbed && !room.sounds(n.id.clip, n.start_beat);
    notes.sort_by_key(|n| (hushed(n), n.id.clip != grabbed.clip));
    let mut bodies = HashSet::new();
    let mut contents = HashMap::new();
    let anchor = |n: &Note| {
        let &mut content =
            contents.entry(n.id.clip).or_insert_with_key(|&clip| song.clip_by_key(clip).map(|c| c.content_id));
        NoteDragAnchor {
            id: n.id,
            start_beat: n.start_beat,
            pitch: n.pitch,
            len_beats: n.len_beats,
            linked_dup: !bodies.insert((content, n.id.note)),
        }
    };
    (notes.into_iter().map(anchor).collect(), room)
}

/// いま離すとこう置く。何も動かないなら `None`。拍はそのまま軸の拍。
pub(super) fn placement(nd: &NoteDragSession, map: NoteDragMap, view: PianoRollView) -> Option<NotePlacement> {
    let kind = match map {
        // Ctrl 保持なら複製 (元は据え置き)。overlay の色と同じ `last_ctrl` で決める。
        NoteDragMap::Move { .. } if nd.last_ctrl => PlaceKind::Copy,
        NoteDragMap::Move { .. } => PlaceKind::Move,
        NoteDragMap::ResizeLeft { .. } | NoteDragMap::ResizeRight { .. } => PlaceKind::Resize,
        NoteDragMap::Stretch(_) => PlaceKind::Stretch,
    };
    // 同じノートの写しまで複製すると、同じ所に 2 つ置く。
    let mut placed: Vec<_> = map.placed(nd, view).filter(|(a, _)| kind != PlaceKind::Copy || !a.linked_dup).collect();
    let moved = placed.iter().any(|(a, (start, len, pitch))| {
        (start - a.start_beat).abs() > 1e-6 || (len - a.len_beats).abs() > 1e-6 || *pitch != a.pitch
    });
    placed.sort_by_key(|(a, _)| a.id != nd.grabbed);
    let want = |(a, (start, len, pitch)): (&NoteDragAnchor, (f64, f64, u8))| NoteWant {
        source: if kind == PlaceKind::Copy { NoteSource::Copy(a.id) } else { NoteSource::Move(a.id) },
        start,
        len: matches!(kind, PlaceKind::Resize | PlaceKind::Stretch).then_some(len),
        pitch,
    };
    moved.then(|| NotePlacement { kind, wants: placed.into_iter().map(want).collect(), alt: nd.last_alt })
}
