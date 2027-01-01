//! ステップ入力 (止まっている間に弾いた音を、1 つずつノートにして書く) のスイッチと、次に書く所の印。書くのは
//! `handler/midi.rs` の `step_input_note_on`。

use daw_ui_core::ToggleButtonStyle;

use super::*;
use crate::app::{AppData, AppEvent};
use crate::view::hint;

pub(super) fn draw_toggle(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect, style: &ToggleButtonStyle) {
    let style = ToggleButtonStyle { on_color: app.theme.daw.record, ..*style };
    ui.toggle_button_at("pr_step_input", "Step Input", rect, app.cur.recording.step_input, &style, |_| {
        Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::ToggleStepInput))
    });
    hint::show(ui, rect, "再生を止めている間、弾いた音を赤い印の所から 1 つずつノートにして書く (曲には保存しない)");
}

/// 次に書く所に、縦の線と、書く長さの帯を出す。書かない間 (スイッチが切・再生中・録音中) は出ない。
pub(super) fn draw_mark(app: &AppData, ui: &mut Ui<'_, AppData>, shown: &[ClipKey], view: PianoRollView, (ruler, grid): (Rect, Rect)) {
    let Some((key, beat)) = app.step_input_cursor().filter(|(key, _)| shown.contains(key)) else { return };
    let px_per_beat = f64::from(grid.w) / view.len_beats.max(1e-6);
    #[allow(clippy::cast_possible_truncation)]
    let x = grid.x + ((app.cur.song_doc.song().editor_origin_beat(key) + beat - view.start_beat) * px_per_beat) as f32;
    #[allow(clippy::cast_possible_truncation)]
    let w = (app.cur.recording.step_size_beats * px_per_beat) as f32;
    let clip = Rect { x: grid.x, y: ruler.y, w: grid.w, h: grid.y + grid.h - ruler.y };
    // 線は左端でも半分にならないように、1px 左まで残す (鍵盤の上に乗る)。
    let line_clip = Rect { x: clip.x - 1.0, w: clip.w + 1.0, ..clip };
    let color = app.theme.daw.record;
    for (rect, within) in [
        (Rect { x: x - 1.0, y: ruler.y, w: 2.0, h: clip.h }, line_clip),
        (Rect { x, y: ruler.y + ruler.h - 4.0, w: w.max(3.0), h: 4.0 }, clip),
    ] {
        ui.push_rect(RectCommand { clip_rect: Some(within), ..RectCommand::uniform_radius(rect, color, 0.0) });
    }
}
