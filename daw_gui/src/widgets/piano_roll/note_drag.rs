//! ノートの移動 / 長さ変更 / 伸縮の drag の、対象の決定 (press) と確定 (release)。

use std::collections::HashMap;

use super::geometry::NoteDragMap;
use super::*;
use crate::app::{AppData, AppEvent, ClipKey};

/// 掴んだノート `grabbed` と一緒に動く `ids` の、press 時の値。ロック中のトラックのノートは編集されないので含めない。
pub(super) fn drag_anchors(
    app: &AppData,
    shown: &[ClipKey],
    notes: &[Note],
    ids: &[NoteId],
    grabbed: NoteId,
    clip_starts: &[f64],
) -> Vec<NoteDragAnchor> {
    let song = app.cur.song_doc.song();
    let content = |id: NoteId| {
        let clip = song.clip_by_key(*shown.get(AppData::note_id_clip_slot(id))?)?;
        Some((clip.content_id, AppData::note_id_local_index(id)))
    };
    let grabbed_slot = AppData::note_id_clip_slot(grabbed);
    // 掴んだクリップの側を先に登録し、残りは先に来たものを本体にする。
    let mut owner = HashMap::new();
    let (own, other): (Vec<NoteId>, Vec<NoteId>) =
        ids.iter().copied().partition(|&id| AppData::note_id_clip_slot(id) == grabbed_slot);
    for id in own.into_iter().chain(other) {
        owner.entry(content(id)).or_insert(id);
    }
    let by_id: HashMap<NoteId, &Note> = notes.iter().map(|n| (n.id, n)).collect();
    ids.iter()
        .filter_map(|id| by_id.get(id))
        .filter(|n| !n.style.locked)
        .map(|n| NoteDragAnchor {
            id: n.id,
            start_beat: n.start_beat,
            pitch: n.pitch,
            len_beats: n.len_beats,
            // 所属クリップの content 原点 = この note の content-local 拍 0
            // (集合クランプの下限、r.md #67)。範囲外は 0 (defensive)。
            min_start_beat: clip_starts.get(AppData::note_id_clip_slot(n.id)).copied().unwrap_or(0.0),
            linked_dup: owner.get(&content(n.id)) != Some(&n.id),
        })
        .collect()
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
