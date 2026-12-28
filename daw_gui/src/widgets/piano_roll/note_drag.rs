//! ノートの移動 / 長さ変更 / 伸縮の drag の、対象の決定 (press) と確定 (release)。

use super::geometry::NoteDragMap;
use super::*;
use crate::app::{AppData, NotePlacement, PlaceKind};
use common::model::{NoteLimits, NoteRoom, NoteSource, NoteWant};

/// 全体を動かすときの、止まる所。掴んだときに 1 回だけ作る。
#[derive(Clone, Debug)]
pub(super) struct DragLimits {
    pub(super) moving: NoteLimits,
    /// Ctrl で写すとき。
    pub(super) copying: NoteLimits,
}

/// 写すときに写しを作るノートか。同じノートを見せるクリップを並べて選んでいれば、その数だけ写す (行き先まで同じものは
/// [`common::model::Song::plan_note_landing`] が 1 つにする)。鳴っていない側の住所は、動かすときと同じく数えない。
fn is_copied(a: &NoteDragAnchor, room: &NoteRoom) -> bool {
    !a.linked_dup || room.sounds(a.id.clip, a.start_beat)
}

/// 位置 `(x, y)` で掴むノート。開いていないクリップの薄いノート `faint` も同じ規則 ([`note_hit_in`]) で比べる: 見えている
/// 薄いノートの上では、開いているノートの外側の端や、隠れたノートに勝つ。薄いノートの尻は描かないので、当たりも無い。
pub(super) fn grab(
    notes: &[Note],
    faint: &[Note],
    view: PianoRollView,
    grid: Rect,
    (x, y): (f32, f32),
    edge: f32,
) -> Option<(NoteKey, NoteDragKind)> {
    if !grid.contains(x, y) {
        return None;
    }
    let is_drawn = |n: &&Note| {
        let main = note_geometry_to_rect(n.start_beat, n.main_len(), n.pitch, view, grid);
        n.main_len() >= n.len_beats || x < main.x + main.w
    };
    note_hit_in(on_screen(faint, view).filter(is_drawn).chain(on_screen(notes, view)), view, grid, x, y, edge)
}

/// 掴んだノート `grabbed` と一緒に動く `ids` の、press 時の値と、置ける所。ロック中のトラックのノートは編集されないので
/// 含めない。
pub(super) fn drag_anchors(
    app: &AppData,
    notes: &[Note],
    ids: &[NoteKey],
    grabbed: NoteKey,
) -> (Vec<NoteDragAnchor>, NoteRoom, DragLimits) {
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
    let anchors: Vec<NoteDragAnchor> = notes.into_iter().map(anchor).collect();
    let start = |a: &NoteDragAnchor| (a.id.clip, a.start_beat);
    let limits = DragLimits {
        moving: room.limits(anchors.iter().filter(|a| !a.linked_dup).map(start)),
        copying: room.limits(anchors.iter().filter(|a| is_copied(a, &room)).map(start)),
    };
    (anchors, room, limits)
}

/// いま離すとこう置く。何も動かないなら `None`。拍はそのまま軸の拍。
pub(super) fn placement(nd: &NoteDragSession, map: NoteDragMap, view: PianoRollView) -> Option<NotePlacement> {
    let (kind, source): (PlaceKind, fn(NoteKey) -> NoteSource) = match map {
        // Ctrl 保持なら複製 (元は据え置き)。overlay の色と同じ `last_ctrl` で決める。
        NoteDragMap::Move { .. } if nd.last_ctrl => (PlaceKind::Copy, NoteSource::Copy),
        NoteDragMap::Move { .. } => (PlaceKind::Move, NoteSource::Move),
        NoteDragMap::ResizeLeft { .. } | NoteDragMap::ResizeRight { .. } => (PlaceKind::Resize, NoteSource::Resize),
        NoteDragMap::Stretch(_) => (PlaceKind::Stretch, NoteSource::Move),
    };
    let mut placed: Vec<_> = map.placed(nd, view).filter(|(a, _)| kind != PlaceKind::Copy || is_copied(a, &nd.room)).collect();
    let moved = placed.iter().any(|(a, (start, len, pitch))| {
        (start - a.start_beat).abs() > 1e-6 || (len - a.len_beats).abs() > 1e-6 || *pitch != a.pitch
    });
    placed.sort_by_key(|(a, _)| a.id != nd.grabbed);
    let want = |(a, (start, len, pitch)): (&NoteDragAnchor, (f64, f64, u8))| NoteWant {
        source: source(a.id),
        start,
        len: matches!(kind, PlaceKind::Resize | PlaceKind::Stretch).then_some(len),
        pitch,
    };
    moved.then(|| NotePlacement { kind, wants: placed.into_iter().map(want).collect(), alt: nd.last_alt })
}
