//! r.md #127: **ボタンを押したまま Esc = ドラッグのキャンセル** (arrangement の `cancel.rs` と同 idiom)。
//!
//! commit-by-release の session (note の移動 / 範囲 / 下段レーン / loop / 作成 / 右ドラッグ削除) は
//! 捨てるだけで何も起きない (右ドラッグ削除で隠していたノートも戻る)。
//! プレイヘッドの scrub は per-frame で seek 済なので press 直前の位置へ戻す。
//! 押している鍵盤 (`keyboard_pressing`) は音の release を通常経路に任せるため触らない。
//!
//! **離したのを見られなかった session** (浮かぶ窓の上で離した / 掴んだまま別のタブへ移って、そこで離した) もここで
//! 捨てる ([`Ui::primary_idle`])。右ドラッグ削除の分は `erase::run` が自分で捨てる。

use super::*;
use crate::app::AppData;

/// press を受ける前に呼ぶ。
pub(super) fn dispatch(ui: &mut Ui<'_, AppData>, wid: WidgetId) {
    let escape = ui.drag_cancel_requested();
    if !escape && !ui.primary_idle() {
        return;
    }
    let playhead = {
        let state: &mut PianoRollState = ui.widget_state(wid);
        if escape {
            state.erase = None;
        } else {
            state.keyboard_pressing = false;
        }
        state.note_drag = None;
        state.range_drag = None;
        state.lane_drag = None;
        state.loop_drag = None;
        state.note_create = None;
        state.edge_scroll_press = None;
        state.edge_pitch_accum = 0.0;
        // 離したのなら、離した所のまま。
        state.playhead_drag.take().filter(|_| escape)
    };
    if let Some(beat) = playhead.and_then(|pd| pd.anchor_beat) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.seek_playhead_to(beat);
        }));
    }
}
