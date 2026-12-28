//! オートメーションの点の値を人間可読単位で見せる / 打つ部品。アレンジのレーンと
//! Automation Editor が共有する。値の表示 / 解釈は `automation_value` の 1 経路。

use common::model::{AutomationPointKey, AutomationTarget};
use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::view::inline_field::{self, InlineField};

/// 数値入力欄の画面位置 (点の少し上に中央揃え)。点 dot (8px) より広い。`top` は欄を上へ
/// はみ出させない上限 y。
pub(crate) fn input_rect(point_rect: Rect, top: f32) -> Rect {
    let field_w = 60.0_f32;
    Rect {
        x: point_rect.x + point_rect.w * 0.5 - field_w * 0.5,
        y: (point_rect.y - 22.0).max(top),
        w: field_w,
        h: 18.0,
    }
}

/// 編集中の点の inline 数値入力欄 (点をダブルクリックで開始)。`point_rect` は点の画面位置で、
/// `None` (画面外 / 削除済) なら編集状態を破棄する。`top` は欄を上へはみ出させない上限 y。
pub(crate) fn draw_value_input(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    edit_key: AutomationPointKey,
    point_rect: Option<Rect>,
    top: f32,
) {
    let song = app.cur.song_doc.song();
    let lane = song.automation_lane_by_key(edit_key.clip.track, edit_key.clip.lane);
    let (Some(rect), Some(lane), Some((_, point))) = (point_rect, lane, song.automation_point(edit_key)) else {
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.cur.peph.editing_automation_point = None;
        }));
        return;
    };
    let desc = app.value_display(&lane.target);
    let prefill = desc.format_number(point.value);
    let id = ("automation_point_value", app.pk(), edit_key);
    let field = input_rect(rect, top);
    let edit_resp = inline_field::draw(ui, InlineField::AutomationValue, field, |ui| {
        ui.text_input_at_focused(id, field, &prefill, &ui.text_input_style(), |_new| Edit::mutate(|_| {}))
    });
    if edit_resp.committed || edit_resp.blurred {
        // Enter / 外クリックで確定。打ち直していなければ (表示の桁に丸めた値で上書きしないように) 書かずに閉じる。
        let text = edit_resp.committed_text.filter(|_| edit_resp.retyped).unwrap_or_default();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if let Some(plain) = desc.parse_to_plain(&text) {
                app.handle_event(AppEvent::SetAutomationPointValue {
                    key: edit_key,
                    value: plain,
                });
            } else {
                app.cur.peph.editing_automation_point = None;
            }
        }));
    } else if !edit_resp.focused {
        // Esc / focus 喪失 (commit でない) → キャンセル。
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.cur.peph.editing_automation_point = None;
        }));
    }
}

/// 点をドラッグしている間の現値表示 (人間可読単位、 カーソル近傍)。
pub(crate) fn draw_drag_readout(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    target: &AutomationTarget,
    value: f64,
    cursor: (f32, f32),
    area: Rect,
) {
    let text = app.value_display(target).format_with_unit(value);
    super::value_chip::draw(ui, "automation_point_drag_readout", &text, cursor, area);
}
