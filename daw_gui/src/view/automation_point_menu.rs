//! オートメーションの点の右クリックメニュー (レーンと Automation Editor で共通)。
//!
//! 右クリックした点が選択に入っていれば、選択中の点すべてに効く。

use common::curve::arc_through;
use common::model::{AutomationCurve, AutomationPointKey, Song};
use daw_ui_core::{Edit, Ui, WidgetId};

use crate::app::{AppData, AppEvent};
use crate::app_types::AutomationCurveEdit;

/// 前の点とその点の値から、間の線の形を決める。
type Shape = fn(f64, f64) -> AutomationCurve;

/// その点へ至る線の形。
const SHAPES: [(&str, Shape); 4] = [
    ("階段", |_, _| AutomationCurve::Hold),
    ("直線", |_, _| AutomationCurve::Linear),
    // 上りでも下りでも画面の上へ膨らませる (真ん中で、高い側から 1/4 の所を通る)。
    ("曲線", |from, to| AutomationCurve::Arc { bend: arc_through(0.5, if to >= from { 0.75 } else { 0.25 }) }),
    // 両端がはっきり寝る強さ。
    ("S 字", |_, _| AutomationCurve::SCurve { bend: 3.0 }),
];
const QUANTIZE: &str = "格子に揃える";

/// メニューを開いた点。
#[derive(Default)]
struct MenuState {
    opened_on: Option<AutomationPointKey>,
}

/// `menu_id` の面のメニュー (毎フレーム呼ぶ)。`clicked` = このフレームに右クリックした位置と点。`grid` = その面の
/// グリッド 1 つ分 (拍。点のドラッグと同じスナップ設定の `SnapConfig::grid_unit`)。
pub(crate) fn draw(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    menu_id: &'static str,
    clicked: Option<((f32, f32), AutomationPointKey)>,
    grid: Option<f64>,
) {
    let state = ui.widget_state::<MenuState>(WidgetId::ROOT.child(menu_id.as_bytes()));
    if let Some((_, key)) = clicked {
        state.opened_on = Some(key);
    }
    let opened_on = state.opened_on;
    if clicked.is_none() && !ui.is_context_menu_open(menu_id) {
        return;
    }
    let song = app.cur.song_doc.song();
    // 開いている間に点が消えたら、描かない = 閉じる。
    let Some(point) = opened_on.filter(|key| song.automation_point(*key).is_some()) else { return };
    let selected = app.live_automation_points();
    let targets = if selected.contains(&point) { selected } else { vec![point] };
    // 形を持つのは、手前に点のある点だけ。
    let shapes = if targets.iter().any(|key| segment_to(song, *key).is_some()) { &SHAPES[..] } else { &[] };
    let items: Vec<&str> = shapes.iter().map(|(name, _)| *name).chain([QUANTIZE]).collect();
    ui.context_menu_at(menu_id, clicked.map(|(pos, _)| pos), &items, |chosen, ui| {
        let shape = shapes.get(chosen).map(|(_, shape)| *shape);
        ui.push_edit(Edit::mutate(move |app: &mut AppData| match shape {
            Some(shape) => {
                let song = app.cur.song_doc.song();
                let edit = |point: &AutomationPointKey| {
                    let (from, to) = segment_to(song, *point)?;
                    Some(AutomationCurveEdit { point: *point, next: shape(from, to) })
                };
                let curves = targets.iter().filter_map(edit).collect();
                app.handle_event(AppEvent::SetAutomationCurves(curves));
            }
            None => quantize(app, targets, grid),
        }));
    });
}

/// 点で終わる区間の、始まりと終わりの値。手前に点が無ければ `None`。
fn segment_to(song: &Song, key: AutomationPointKey) -> Option<(f64, f64)> {
    let (_, content) = song.automation_clip(key.clip)?;
    let at = content.index_of(key.point)?;
    Some((content.points.get(at.checked_sub(1)?)?.value, content.points[at].value))
}

/// 「格子に揃える」。Ctrl+U と同じ handler は選択に効くので、選択の外の点なら選び直してから寄せる。
fn quantize(app: &mut AppData, targets: Vec<AutomationPointKey>, grid: Option<f64>) {
    let Some(grid_beats) = grid else { return };
    if app.cur.selection.selected_automation_points != targets {
        app.handle_event(AppEvent::SelectAutomationPoints(targets));
    }
    app.handle_event(AppEvent::QuantizeSelectedAutomationPoints { grid_beats });
}
