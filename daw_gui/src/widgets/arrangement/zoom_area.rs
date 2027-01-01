//! ホイールボタンのドラッグで、囲んだ拍と行を画面いっぱいにする (操作は `widgets::zoom_drag`)。

use super::*;
use crate::widgets::zoom_drag::{ZoomDrag, zoom_drag};

/// 引いている途中なら `true`。
pub(super) fn run(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) -> bool {
    if !launcher::layout::arranger_shown(f) {
        return false;
    }
    // ルーラーとその下の帯 (セクション / コード / カメラ) から引けば、横だけ。
    let press = Rect { y: f.ruler.y, h: f.lanes.y + f.lanes.h - f.ruler.y, ..f.lanes };
    let rows_at = |(y0, y1): (f32, f32)| {
        let edges = |r: &ArrangementRow| {
            let top = launcher::layout::row_screen_top(f, r);
            (top, top + r.height)
        };
        let mut touched = f.rows.iter().filter(|r| edges(r).0 <= y1 && edges(r).1 > y0);
        let first = touched.next()?;
        let last = touched.next_back().unwrap_or(first);
        Some(((first.key, last.key), (edges(first).0, edges(last).1)))
    };
    let area = match zoom_drag(ui, "arrangement", press, f.lanes, rows_at) {
        ZoomDrag::Off => return false,
        ZoomDrag::Held => return true,
        ZoomDrag::Done(area) => area,
    };
    let beats = area.x.map(|(x0, x1)| {
        let beat = |px| geometry::px_to_beat(px, f.lanes.x, f.lanes.w, f.view);
        (beat(x0), beat(x1))
    });
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.zoom_arrange_to_area(beats, area.rows)));
    false
}
