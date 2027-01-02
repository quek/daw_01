//! ブラウザの一覧から運ぶ / 落とす。素材はファイルの drop と同じ着地先 (`view::session_drop`)、デバイスとプリセットは
//! トラック (ヘッダ / レーン / ミキサーの列) かインスペクタのチェーンの間へ。

use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use super::send;
use crate::app::AppData;
use crate::app_types::ImportTrackTarget;
use crate::event_browser::{BrowserDest, BrowserEvent as Ev};
use crate::state::browser::{BROWSER_DRAG_KIND, BrowserDragPayload, ItemId, Row};
use crate::view::track_gap;
use crate::widgets::arrangement::ArrangementResponse;

/// 押した所からこれだけ動いたら運び始める。
const THRESHOLD_PX: f32 = 6.0;

/// 押したまま動いたら、その行 (選んである行なら、選んであるもの全部) を運び始める。
pub(super) fn begin_if_moved(app: &AppData, ui: &mut Ui<'_, AppData>, row: &Row, from: (f32, f32), to: (f32, f32)) -> bool {
    if (to.0 - from.0).hypot(to.1 - from.1) < THRESHOLD_PX || ui.dragging_kind().is_some() || row.missing.is_some() {
        return false;
    }
    let Some(item) = row.item() else { return false };
    let b = &app.ui_ephemeral.browser;
    let items = if b.selected.contains(&row.id) { b.selected_items() } else { vec![item.clone()] };
    let label = if items.len() > 1 { format!("{} ほか {} 個", row.name, items.len() - 1) } else { row.name.clone() };
    let payload = BrowserDragPayload { items, label };
    // プラグインのエディタや、ほかのアプリの窓へも落とせるように (自分の窓の上では中のドラッグが続く)。
    if payload.has_files() && crate::os_file_drag::should_start_drag(app.activity.main_focused) {
        let files: Vec<_> = payload.files().into_iter().filter(|p| p.is_file()).collect();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.ui_ephemeral.pending_os_file_drag = files));
    }
    ui.begin_drag(BROWSER_DRAG_KIND, payload);
    true
}

pub(crate) fn payload(ui: &Ui<'_, AppData>) -> Option<std::sync::Arc<BrowserDragPayload>> {
    ui.drag_payload::<BrowserDragPayload>(BROWSER_DRAG_KIND)
}

/// トラックのチェーンへ入れるもの (デバイス / 音色) だけを運んでいるか。
pub(crate) fn carries_devices(ui: &Ui<'_, AppData>) -> bool {
    payload(ui).is_some_and(|p| p.items.iter().all(|i| matches!(i, ItemId::Device(_) | ItemId::Fm4(_) | ItemId::PluginPreset { .. })))
}

/// 離したフレームに、運んできたものを `dest` へ入れる。
pub(crate) fn drop_on(ui: &mut Ui<'_, AppData>, dest: BrowserDest) {
    if let Some(p) = ui.take_drag_payload::<BrowserDragPayload>(BROWSER_DRAG_KIND) {
        send(ui, Ev::Drop { items: p.items.clone(), dest });
    }
}

/// 運んでいるもののどれかを、トラック `track` へ入れられるか。
pub(crate) fn fits_track(app: &AppData, carried: &BrowserDragPayload, track: u32) -> bool {
    carried.items.iter().any(|i| app.browser_item_fits(i, track))
}

/// 素材を含まないもの (デバイス / 音色 / トラックプリセット) の、アレンジのレーンかランチャー帯の上の行き先と、枠を出す
/// トラックの帯。セルや拍ではなくトラックへ入るので、クリップを置けない行 (グループ / マスター) でも受ける。`None` = 置けない所。
pub(crate) fn track_landing(
    app: &AppData,
    resp: &ArrangementResponse,
    carried: &BrowserDragPayload,
    (x, y): (f32, f32),
) -> Option<(ImportTrackTarget, Option<Rect>)> {
    let in_launcher = resp.launcher.pane_rect.w > 0.0 && resp.launcher.pane_rect.contains(x, y);
    let (area, gap, bands) = if in_launcher {
        (resp.launcher.grid_rect, track_gap::launcher_gap_at(app, resp, y), track_gap::launcher_bands(resp))
    } else {
        (resp.lanes_rect, track_gap::arrange_gap_at(app, resp, y), track_gap::track_bands(app, resp))
    };
    if !area.contains(x, y) {
        return None;
    }
    if let Some((slot, _)) = gap {
        return Some((ImportTrackTarget::NewTrack { slot, scene_index: None }, None));
    }
    let Some(&(track, band)) = bands.iter().find(|(_, r)| y >= r.y && y < r.y + r.h) else {
        return Some((ImportTrackTarget::NEW_TRACK_BOTTOM, None));
    };
    let (top, bottom) = (band.y.max(area.y), (band.y + band.h).min(area.y + area.h));
    fits_track(app, carried, track).then_some((ImportTrackTarget::Track(track), Some(Rect { y: top, h: bottom - top, ..area })))
}

/// アレンジのトラックのヘッダの上: 離したらそのトラックへ。デバイスなら、運んでいる間インスペクタにそのトラックのチェーンを
/// 出す (そのまま間へ落とせる。チェーンから運ぶときと同じ)。
pub(crate) fn over_headers(app: &AppData, ui: &mut Ui<'_, AppData>, resp: &ArrangementResponse) {
    let (Some(p), Some((x, y))) = (payload(ui), ui.pointer().pos) else { return };
    let Some(&(track, rect)) = resp.track_header_rects.iter().find(|(_, r)| r.contains(x, y)) else { return };
    if !fits_track(app, &p, track) {
        return;
    }
    if ui.pointer().primary_just_released {
        drop_on(ui, BrowserDest::track(track));
        return;
    }
    target_frame(app, ui, rect);
    if carries_devices(ui) && app.cursor_track_id() != Some(track) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.focus_inspector_track(track)));
    }
}

/// 落とす先のトラックの枠。
pub(crate) fn target_frame(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    let p = &app.theme.core;
    ui.panel_with_border("browser_drop_target", rect, p.accent_wash, p.accent_line_on(p.panel), 2.0, 2.0);
}

/// 運んでいるものの名前 (root が最後に描く)。
pub(crate) fn draw_chip(app: &AppData, ui: &mut Ui<'_, AppData>) {
    if let Some(p) = payload(ui) {
        crate::view::root::drag_chip(app, ui, &p.label);
    }
}
