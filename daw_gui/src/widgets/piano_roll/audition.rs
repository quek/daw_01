//! ピアノロールの試聴: 押している鍵盤 / 掴んでいるノートを、前フレームの値と違うときだけ app へ伝える。

use super::held_plan::HeldPlan;
use super::*;
use crate::app::{AppData, AppEvent};
use crate::state::{HeldPress, NoteDragAudition};
use crate::view::{mouse_hold, push_event};

/// 移動ドラッグで動かしている全ノートの、いま離したときの姿 `plan` (`None` = 何も動かない)。長さのドラッグは鳴らさない。
pub(super) fn dragged_notes(nd: &NoteDragSession, plan: Option<&HeldPlan>) -> Option<NoteDragAudition> {
    if !matches!(nd.kind, NoteDragKind::Move) {
        return None;
    }
    Some(match plan {
        Some(plan) => match &plan.landing {
            Some(landing) => NoteDragAudition::Placed(Arc::clone(landing)),
            None => NoteDragAudition::InPlace(Vec::new()),
        },
        None => {
            let mut keys: Vec<NoteKey> = nd.anchors.iter().map(|a| a.id).collect();
            keys.sort_by_key(|key| *key != nd.grabbed);
            NoteDragAudition::InPlace(keys)
        }
    })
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
