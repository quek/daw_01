//! r.md #127: **ボタンを押したまま Esc = ドラッグのキャンセル** (arrangement の `cancel.rs` と同 idiom)。
//!
//! commit-by-release の session (note の移動 / 範囲 / loop / 作成 / 右ドラッグ削除) は
//! 捨てるだけで何も起きない (右ドラッグ削除で隠していたノートも戻る)。
//! プレイヘッドの scrub と下段レーンは動かすたびに効かせているので、press 直前の位置 / 値へ戻す。
//! 押している鍵盤 (`keyboard_pressing`) は音の release を通常経路に任せるため触らない。
//!
//! **離したのを見られなかった session** (浮かぶ窓の上で離した / 掴んだまま別のタブへ移って、そこで離した) もここで
//! 捨てる ([`Ui::primary_idle`])。下段レーンは最後に引いた値のまま終える。右ドラッグ削除の分は `erase::run` が自分で捨てる。

use super::*;
use crate::app::AppData;

/// press を受ける前に呼ぶ。
pub(super) fn dispatch(ui: &mut Ui<'_, AppData>, wid: WidgetId) {
    let escape = ui.drag_cancel_requested();
    if !escape && !ui.primary_idle() {
        return;
    }
    let (playhead, lane) = {
        let state: &mut PianoRollState = ui.widget_state(wid);
        if escape {
            state.erase = None;
        } else {
            state.keyboard_pressing = false;
        }
        state.note_drag = None;
        state.range_drag = None;
        state.note_create = None;
        state.edge_scroll_press = None;
        state.edge_pitch_accum = 0.0;
        let lane = state.lane_drag.take().filter(|_| escape);
        (state.ruler_drag.cancel(escape), lane)
    };
    lane::push_event(ui, lane.and_then(LaneDragSession::restore));
    if let Some(beat) = playhead {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.seek_playhead_to(beat);
        }));
    }
}
