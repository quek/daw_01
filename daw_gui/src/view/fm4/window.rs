//! 本体窓の中に浮かぶ FM シンセの画面。4 つのオペレーターとフィルターの全部のつまみとエンベロープを一度に見せる。
//!
//! 開いたまま背後を操作できる (`Ui::reserve_floating_region`)。シンセごとに 1 枚、何枚でも開け、押した画面が
//! 一番上に来る。閉じるのは ✕ / Esc / Rack の行の [GUI]。位置は外部プラグインの窓と同じ置き場でプロジェクトに残る。

use common::model::EditorWindowGeometry;
use daw_ui_core::{DragKind, Edit, Ui};
use daw_ui_renderer::Rect;

use super::Panel;
use super::layout::{LARGE_H, LARGE_W};
use crate::app::{AppData, AppEvent, ParamSurface};
use crate::event_device::DeviceEvent;
use crate::handler::device_window::DeviceWindow;
use crate::handler::view_model::LiveParamScope;
use crate::view::floating_window::{self, CLOSE_W, PANEL_TOP, TITLE_H};

const W: f32 = LARGE_W;
const H: f32 = TITLE_H + LARGE_H;
/// 初めて開くときにずらす量 (2 枚目が 1 枚目を隠さない)。
const CASCADE: f32 = 28.0;

fn region_id(app: &AppData, device_id: u64) -> impl std::hash::Hash + use<> {
    ("fm4_window", app.cur.key, device_id)
}

/// 画面の矩形 (動かしていなければ、開いたときのインスペクタの右)。
#[must_use]
pub fn window_rect(app: &AppData, window: DeviceWindow, screen: Rect) -> Rect {
    let (x, y) = match app.cur.view.plugin_editor_windows.get(&window.device_id) {
        Some(g) => (g.x as f32, g.y as f32),
        None => {
            let shift = CASCADE * window.cascade as f32;
            // 狭い本体窓では、全体が見える所まで左 / 上へ寄せる。
            let right = (screen.x + screen.w - W - 8.0).max(screen.x);
            let bottom = (screen.y + screen.h - H - 8.0).max(screen.y);
            ((window.beside_w + 16.0 + shift).min(right), (screen.y + PANEL_TOP + shift).min(bottom))
        }
    };
    floating_window::clamp_to_screen(Rect { x, y, w: W, h: H }, screen, W, H)
}

/// 画面の中身 (タイトルバーの下)。
#[must_use]
pub fn body_rect(window: Rect) -> Rect {
    Rect { y: window.y + TITLE_H, h: window.h - TITLE_H, ..window }
}

/// 背景より前に呼ぶ (重なりの順 = 予約の順)。
pub fn reserve(app: &AppData, ui: &mut Ui<'_, AppData>, screen: Rect) {
    for w in app.shown_device_windows() {
        let id = region_id(app, w.device_id);
        // フィルターの種類の一覧は画面の外へはみ出すので、開いている間は全体を占有する。
        if ui.is_dropdown_open(super::filter_type_id(app, ParamSurface::DeviceWindow, w.device_id)) {
            ui.reserve_floating_region_exclusive(id, screen);
        } else {
            ui.reserve_floating_region(id, window_rect(app, w, screen));
        }
    }
}

/// 背景の後に呼ぶ。
pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, screen: Rect) {
    let mut windows = app.shown_device_windows().peekable();
    if windows.peek().is_none() {
        return;
    }
    let scope = app.live_param_scope();
    while let Some(w) = windows.next() {
        let on_top = windows.peek().is_none();
        ui.with_floating_region(region_id(app, w.device_id), |ui| draw_window(app, ui, w, on_top, &scope, screen));
    }
}

fn draw_window(app: &AppData, ui: &mut Ui<'_, AppData>, w: DeviceWindow, on_top: bool, scope: &LiveParamScope, screen: Rect) {
    let device_id = w.device_id;
    let committed = window_rect(app, w, screen);
    let pointer = ui.pointer();
    if !on_top && pointer.primary_just_pressed && pointer.pos.is_some_and(|(x, y)| committed.contains(x, y)) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.raise_device_window(device_id)));
    }
    let mut rect = committed;
    let title_drag = Rect { w: W - CLOSE_W, h: TITLE_H, ..committed };
    if let Some(d) = ui.take_drag_in_rect(("fm4_window_move", app.cur.key, device_id), title_drag) {
        let moved = Rect { x: committed.x + d.delta.0, y: committed.y + d.delta.1, ..committed };
        rect = floating_window::clamp_to_screen(moved, screen, W, H);
        // 押しただけでは位置を決めない (決めると、次からインスペクタの隣に出なくなる)。
        if matches!(d.kind, DragKind::Released) && d.delta != (0.0, 0.0) {
            let geometry = EditorWindowGeometry { x: rect.x as i32, y: rect.y as i32, width: W as u32, height: H as u32 };
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.cur.view.plugin_editor_windows.insert(device_id, geometry);
            }));
        }
    }
    let bg = app.theme.core.panel;
    floating_window::draw_chrome(ui, &app.theme.core, ("fm4_window", device_id), rect, &app.device_window_title(device_id), move |app| {
        app.handle_event(AppEvent::Device(DeviceEvent::ToggleDeviceWindow { device_id }));
    });
    if let Some(panel) = Panel::new(app, device_id, ParamSurface::DeviceWindow, scope, bg) {
        super::draw_large(app, ui, &panel, body_rect(rect));
    }
}
