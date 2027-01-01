//! ホイールボタンのドラッグで、囲んだ拍と鍵盤の行を画面いっぱいにする (操作は `widgets::zoom_drag`)。

use super::*;
use crate::app::{AppData, AppEvent};
use crate::app_types::{clamp_piano_roll_zoom_x, clamp_piano_roll_zoom_y};
use crate::widgets::zoom_drag::{ZoomDrag, zoom_drag};

/// `ruler` から `bottom` (下段レーンの下端) までのどこから引いてもよい。`grid` の外から引けば、横だけ。
pub(super) fn run(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: PianoRollView,
    grid: Rect,
    ruler: Rect,
    bottom: f32,
) {
    let press = Rect { y: ruler.y, h: bottom - ruler.y, ..grid };
    let rows_at = |(y0, y1): (f32, f32)| {
        let geom = RowGeometry::compute(view, grid);
        let (high, low) = (geom.y_to_pitch(y0), geom.y_to_pitch(y1));
        Some(((low, high), (geom.pitch_to_y_and_h(high).0, geom.pitch_to_y_and_h(low).0 + geom.row_h)))
    };
    let ZoomDrag::Done(area) = zoom_drag(ui, "piano_roll", press, grid, rows_at) else { return };
    // 寄れる限界を超えるなら、限界のまま真ん中に置く。
    let across = area.x.map(|(x0, x1)| {
        // 書き戻す先と同じ、`scroll_beat` の拍 (`view.start_beat` は曲の拍で、クリップの位置だけずれる)。
        let left = f64::from(app.pianoroll_scroll_beat());
        let beat = |px: f32| left + f64::from((px - grid.x) / grid.w.max(1.0)) * view.len_beats;
        let (start, end) = (beat(x0), beat(x1));
        #[allow(clippy::cast_possible_truncation)]
        let zoom = clamp_piano_roll_zoom_x((f64::from(grid.w) / (end - start)) as f32);
        #[allow(clippy::cast_possible_truncation)]
        let scroll = ((start + end - f64::from(grid.w / zoom)) * 0.5) as f32;
        (zoom, scroll)
    });
    // 音階の音だけを並べるとき、表示の範囲は両端の音を含む (ふつうの並びは下端の 1 行分だけ広い)。
    let fold = matches!(view.scale.map(|s| s.mode), Some(PianoRollScaleMode::Fold));
    let bottom_row = if fold { 0.0 } else { 1.0 };
    let down = area.rows.map(|(low, high)| {
        let (low, high) = (f32::from(low), f32::from(high));
        let zoom = clamp_piano_roll_zoom_y(grid.h / (high - low + bottom_row).max(1.0));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let top = ((high + low + grid.h / zoom - bottom_row) * 0.5).round().clamp(0.0, 127.0) as u8;
        (zoom, top)
    });
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        if let Some((zoom, scroll)) = across {
            app.handle_event(AppEvent::SetPianoRollZoomX(zoom));
            app.handle_event(AppEvent::SetPianoRollScrollX(scroll));
        }
        if let Some((zoom, top)) = down {
            app.handle_event(AppEvent::SetPianoRollZoomY(zoom));
            app.handle_event(AppEvent::SetPianoRollTopPitch(top));
        }
    }));
}
