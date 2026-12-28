//! ピアノロールの試聴: 押している鍵盤 / 掴んでいるノートを、前フレームの値と違うときだけ app へ伝える。

use super::geometry::NoteDragMap;
use super::*;
use crate::app::{AppData, AppEvent};
use crate::state::{DragCommit, HeldPress, NoteDragAudition};
use crate::view::{mouse_hold, push_event};

/// 移動ドラッグで動かしている全ノートの、離したときに確定する位置 (確定と同じ helper を通す)。長さのドラッグは
/// 鳴らさない。
pub(super) fn dragged_notes(
    nd: &NoteDragSession,
    map: NoteDragMap,
    view: PianoRollView,
) -> Option<NoteDragAudition> {
    if !matches!(nd.kind, NoteDragKind::Move) {
        return None;
    }
    let click = nd.is_click();
    let place = |a: &NoteDragAnchor| {
        if click {
            return (a.id, a.start_beat - a.min_start_beat, a.pitch);
        }
        let (start, _, pitch) = map.apply(a, view, nd.last_alt);
        (a.id, start - a.min_start_beat, pitch)
    };
    let is_grabbed = |a: &&NoteDragAnchor| a.id == nd.grabbed;
    let grabbed = nd.anchors.iter().filter(is_grabbed);
    let notes = grabbed.chain(nd.anchors.iter().filter(|a| !is_grabbed(a))).map(place).collect();
    let commit = match (click, nd.last_ctrl) {
        (true, _) => DragCommit::InPlace,
        (false, true) => DragCommit::Copy,
        (false, false) => DragCommit::Move,
    };
    Some(NoteDragAudition { notes, commit })
}

pub(super) fn sync(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    track_id: u32,
    keyboard_pitch: Option<u8>,
    dragged: Option<NoteDragAudition>,
) {
    let rec = &app.cur.recording;
    // gui_01 #055: 鍵盤レーン。鳴らす track は描画中 clip の track。
    if keyboard_pitch != rec.preview_note.map(|h| h.pitch) {
        push_event(ui, AppEvent::PreviewPitchChanged { track_id, pitch: keyboard_pitch });
        if keyboard_pitch.is_some() {
            // 押したまま別のタブへ替えると、ここからは離したことを伝えられない。
            let releases = vec![AppEvent::PreviewPitchChanged { track_id, pitch: None }];
            mouse_hold::hold(ui, HeldPress { project: app.pk(), releases });
        }
    }
    if dragged.as_ref() != rec.drag_audition.as_ref().map(|a| &a.notes) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::NoteDragAudition(dragged));
        }));
    }
}
