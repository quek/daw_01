//! オートメーションの点の値を人間可読単位で見せる / 打つ部品。アレンジのレーンと
//! Automation Editor が共有する。値の表示 / 解釈は `automation_value` の 1 経路。

use common::model::{AutomationPointKey, AutomationTarget};
use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::state::param_texts::{ParamText, TextSite, TypedInto};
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
    let spelled = match app.param_text(&lane.target, point.value, TextSite::Fixed) {
        ParamText::Text(text) => Some(text),
        // 数値で開くと、plugin の読む文字と食い違う。答えが来てから開く。
        ParamText::Waiting(_) => return,
        ParamText::Number => None,
    };
    let prefill = spelled.as_ref().map_or_else(|| desc.format_number(point.value), |t| t.to_string());
    // 文字で開いた欄と数値で開いた欄は読み方が違うので、別の欄にする。
    let id = ("automation_point_value", app.pk(), edit_key, spelled.is_some());
    let param = match lane.target {
        AutomationTarget::PluginParam { device_id, param_id, .. } if spelled.is_some() => Some((device_id, param_id)),
        _ => None,
    };
    let field = input_rect(rect, top);
    let edit_resp = inline_field::draw(ui, InlineField::AutomationValue, field, |ui| {
        ui.text_input_at_focused(id, field, &prefill, &ui.text_input_style(), |_new| Edit::mutate(|_| {}))
    });
    if edit_resp.committed || edit_resp.blurred {
        // Enter / 外クリックで確定。打ち直していなければ (表示の桁に丸めた値で上書きしないように) 書かずに閉じる。
        let text = edit_resp.committed_text.filter(|_| edit_resp.retyped).unwrap_or_default();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if let Some((device_id, param_id)) = param {
                app.cur.peph.editing_automation_point = None;
                app.read_typed_param(device_id, param_id, TypedInto::Point(edit_key), text);
            } else if let Some(plain) = desc.parse_to_plain(&text) {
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

/// plugin の返す文字で出した欄に打った文字を、`target` の値として plugin に読んでもらう。
pub(crate) fn typed_param_edit(target: &AutomationTarget) -> impl Fn(String) -> Edit<AppData> + use<> {
    let param = match target {
        AutomationTarget::PluginParam { device_id, param_id, .. } => Some((*device_id, *param_id)),
        _ => None,
    };
    move |text| {
        Edit::mutate(move |app: &mut AppData| {
            if let Some((device_id, param_id)) = param {
                app.read_typed_param(device_id, param_id, TypedInto::Base { param_id }, text);
            }
        })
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
    let text = app.value_text(target, value, TextSite::Drag);
    super::value_chip::draw(ui, "automation_point_drag_readout", &text, cursor, area);
}
