//! ノートの移動 / 長さ変更 / 伸縮の drag の、対象の決定 (press) と確定 (release)。

use super::geometry::NoteDragMap;
use super::*;
use crate::app::{AppData, AppEvent};

/// 掴んだノート `grabbed` と一緒に動く `ids` の、press 時の値。ロック中のトラックのノートは編集されないので含めない。
pub(super) fn drag_anchors(app: &AppData, notes: &[Note], ids: &[NoteKey], grabbed: NoteKey) -> Vec<NoteDragAnchor> {
    let song = app.cur.song_doc.song();
    let ids: HashSet<NoteKey> = ids.iter().copied().collect();
    let mut notes: Vec<&Note> = notes.iter().filter(|n| ids.contains(&n.id) && !n.style.locked).collect();
    // 同じノートが複数のクリップに出ているときは、掴んだクリップの側、無ければ先のものを本体にする。
    notes.sort_by_key(|n| n.id.clip != grabbed.clip);
    let mut bodies = HashSet::new();
    // クリップごとの、見せている content と、その原点 (= content-local 拍 0。集合クランプの下限、r.md #67)。
    let mut clips = HashMap::new();
    let anchor = |n: &Note| {
        let &mut (content, origin) = clips.entry(n.id.clip).or_insert_with_key(|&clip| {
            (song.clip_by_key(clip).map(|c| c.content_id), song.editor_origin_beat(clip))
        });
        NoteDragAnchor {
            id: n.id,
            start_beat: n.start_beat,
            pitch: n.pitch,
            len_beats: n.len_beats,
            min_start_beat: origin,
            linked_dup: !bodies.insert((content, n.id.note)),
        }
    };
    notes.into_iter().map(anchor).collect()
}

/// 離した note drag を確定する。start は song-absolute → 各ノートの所属クリップの content-local へ戻す。
pub(super) fn commit(ui: &mut Ui<'_, AppData>, nd: &NoteDragSession, map: NoteDragMap, view: PianoRollView) {
    let changed: Vec<_> = map
        .placed(nd, view)
        .filter(|(a, (start, len, pitch))| {
            (start - a.start_beat).abs() > 1e-6 || (len - a.len_beats).abs() > 1e-6 || *pitch != a.pitch
        })
        .collect();
    if changed.is_empty() {
        return;
    }
    let spans = || changed.iter().map(|(a, (start, len, _))| (a.id, start - a.min_start_beat, *len)).collect();
    let event = match map {
        NoteDragMap::Move { .. } => {
            let entries = changed.iter().map(|(a, (start, _, pitch))| (a.id, start - a.min_start_beat, *pitch)).collect();
            // Ctrl 保持なら複製 (元は据え置き)。overlay の色と同じ `last_ctrl` で決める。
            if nd.last_ctrl { AppEvent::CopyNotes(entries) } else { AppEvent::SetNotePositions(entries) }
        }
        NoteDragMap::ResizeLeft { .. } | NoteDragMap::ResizeRight { .. } => AppEvent::ResizeNotes(spans()),
        NoteDragMap::Stretch(_) => AppEvent::StretchNotes(spans()),
    };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
}
