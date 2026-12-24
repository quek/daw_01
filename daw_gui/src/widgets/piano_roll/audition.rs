//! ピアノロールの試聴: 押している鍵盤 / 掴んでいるノートを、前フレームの値と違うときだけ app へ伝える。

use super::geometry::apply_pitch_drag_delta;
use super::*;
use crate::app::{AppData, AppEvent};
use crate::state::{DragCommit, NoteDragAudition};

/// 移動ドラッグで動かしている全ノートの、離したときに確定する位置 (確定と同じ helper を通す)。長さのドラッグは
/// 鳴らさない。
pub(super) fn dragged_notes(
    nd: &NoteDragSession,
    beat_delta: f64,
    pitch_delta: i32,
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
        let start = (a.start_beat + beat_delta).max(0.0) - a.min_start_beat;
        (a.id, start, apply_pitch_drag_delta(a.pitch, pitch_delta, view, nd.last_alt))
    };
    let (grabbed, rest): (Vec<_>, Vec<_>) = nd.anchors.iter().partition(|a| a.id == nd.grabbed);
    let notes = grabbed.into_iter().chain(rest).map(place).collect();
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
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::PreviewPitchChanged { track_id, pitch: keyboard_pitch });
        }));
    }
    if dragged.as_ref() != rec.drag_audition.as_ref().map(|a| &a.notes) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::NoteDragAudition(dragged.clone()));
        }));
    }
}
