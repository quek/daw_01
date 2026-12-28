//! 本体窓の中に浮かぶ device の画面: 内蔵シンセと Auto Filter (全部のつまみを一度に見せる)、本体の中に出した
//! プラグインエディタ (`crate::editor_link` の絵)。
//!
//! 開いたまま背後を操作できる (`Ui::reserve_floating_region`)。device ごとに 1 枚、何枚でも開け、押した画面が
//! 一番上に来て focus を持つ ([`focused`])。閉じるのは ✕ / Ctrl+W / Esc / Rack の行の [GUI]。位置はプロジェクトに残る。

use std::time::{Duration, Instant};

use daw_ui_core::floating::floating_window_id;
use daw_ui_core::{DragKind, Edit, Ui, WidgetId};
use daw_ui_platform::CursorIcon;
use daw_ui_renderer::{Rect, TexturedQuad};

use super::auto_filter;
use crate::handler::device_window::OwnWindow;
use super::editor_input::{Router, Shown};
use super::fm4::{self, layout::{LARGE_H, LARGE_W}};
use super::native_device::ParamOwner;
use crate::app::{AppData, ParamSurface};
use crate::handler::device_window::{DeviceWindow, clamp_scale};
use crate::handler::view_model::LiveParamScope;
use crate::state::editor_panel::{EditorPanel, EditorPicture};
use crate::view::floating_window::{self, CLOSE_W, CORNER, PANEL_TOP, TITLE_H};

/// 初めて開くときにずらす量 (2 枚目が 1 枚目を隠さない)。
const CASCADE: f32 = 28.0;

fn region_id(app: &AppData, device_id: u64) -> impl std::hash::Hash + use<> {
    ("device_window", app.cur.key, device_id)
}

/// 画面の大きさ (タイトルバーを含む)。
#[must_use]
pub fn window_size(app: &AppData, w: DeviceWindow) -> (f32, f32) {
    match app.editor_panel(w.device_id) {
        Some(e) => {
            let (ew, eh) = e.picture.size;
            ((ew as f32 * w.scale).round(), TITLE_H + (eh as f32 * w.scale).round())
        }
        None => match app.own_window(w.device_id) {
            Some(OwnWindow::Fm4) => (LARGE_W, TITLE_H + LARGE_H),
            Some(OwnWindow::AutoFilter) => {
                let (w, h) = auto_filter::layout::large_size();
                (w, TITLE_H + h)
            }
            // 絵がまだ来ていない: 自分の窓の大きさ。
            None => {
                let g = app.cur.view.plugin_editor_windows.get(&w.device_id);
                let (ew, eh) = g.map_or((LARGE_W, LARGE_H), |g| (g.width as f32, g.height as f32));
                ((ew * w.scale).round(), TITLE_H + (eh * w.scale).round())
            }
        },
    }
}

/// 画面の矩形 (動かしていなければ、開いたときのインスペクタの右)。
#[must_use]
pub fn window_rect(app: &AppData, window: DeviceWindow, screen: Rect) -> Rect {
    let (w, h) = window_size(app, window);
    let (x, y) = match window.pos {
        Some(pos) => pos,
        None => {
            let shift = CASCADE * window.cascade as f32;
            // 狭い本体窓では、全体が見える所まで左 / 上へ寄せる。
            let right = (screen.x + screen.w - w - 8.0).max(screen.x);
            let bottom = (screen.y + screen.h - h - 8.0).max(screen.y);
            ((window.beside_w + 16.0 + shift).min(right), (screen.y + PANEL_TOP + shift).min(bottom))
        }
    };
    floating_window::clamp_to_screen(Rect { x, y, w, h }, screen, w, h)
}

/// 画面の中身 (タイトルバーの下)。
#[must_use]
pub fn body_rect(window: Rect) -> Rect {
    Rect { y: window.y + TITLE_H, h: window.h - TITLE_H, ..window }
}

/// focus を持つ画面: 最後に押したか、開いたばかりのもの。本体の窓が前面に無ければ `None`。
///
/// タイトルバーの色・Ctrl+W と Esc が閉じる画面・キーを送るエディタは、全部これを見る。`focus` = daw-ui の答え (`Ui` /
/// `UiHost` の `focused_floating_window`)。
#[must_use]
pub fn focused(app: &AppData, focus: Option<WidgetId>) -> Option<u64> {
    device_of(app, focus.filter(|_| app.activity.main_focused)?)
}

/// daw-ui の窓 `window` に出している device。
fn device_of(app: &AppData, window: WidgetId) -> Option<u64> {
    app.shown_device_windows().map(|w| w.device_id).find(|id| floating_window_id(region_id(app, *id)) == window)
}

/// 開いたばかりの画面に focus を渡す (プラグインのエディタは、絵が出てから)。
fn focus_opened(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let Some(opened) = app.ui_ephemeral.focus_on_open else { return };
    // 確認の画面が閉じるのを待つ (それまでは、その中の欄が focus を持っている)。書き出しの絵は、手元の画面の代わりに受け取らない。
    if ui.is_dialog_open() || app.ui_ephemeral.capturing_screen {
        return;
    }
    let id = opened.device_id;
    // 待っている間に、閉じた / 別のタブへ移った。
    let gone = opened.project != app.pk() || !app.device_window_open(id);
    if !gone {
        if !app.shown_device_windows().any(|w| w.device_id == id) {
            return;
        }
        // 使っている最中の文字の欄とエディタからは、キーを奪わない。
        let editor = ui.focused_floating_window().and_then(|w| accepts_input(app, device_of(app, w)?));
        if ui.focused_widget().is_none() && editor.is_none() {
            ui.focus_floating_window(region_id(app, id));
        }
    }
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.ui_ephemeral.focus_on_open.take_if(|d| *d == opened);
    }));
}

/// 押した画面を一番上へ。
fn raise_pressed(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let Some(device_id) = ui.pressed_floating_window().and_then(|w| device_of(app, w)) else { return };
    if app.shown_device_windows().next_back().is_some_and(|top| top.device_id != device_id) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.raise_device_window(device_id)));
    }
}

/// 背景より前に呼ぶ (重なりの順 = 予約の順)。
pub fn reserve(app: &AppData, ui: &mut Ui<'_, AppData>, screen: Rect) {
    for w in app.shown_device_windows() {
        let id = region_id(app, w.device_id);
        // 選択肢の一覧は画面の外へはみ出すので、開いている間は全体を占有する。
        if ui.floating_region_has_popup(&id) {
            ui.reserve_floating_region_exclusive(&id, screen);
        } else {
            ui.reserve_floating_region(&id, window_rect(app, w, screen));
        }
        ui.floating_region_takes_focus(&id, &id);
        if app.editor_panel(w.device_id).is_some() {
            let corner = corner_id(app, w.device_id);
            ui.reserve_floating_region(&corner, corner_rect(window_rect(app, w, screen), screen));
            ui.floating_region_takes_focus(&corner, &id);
        }
    }
    // メニューは、どの画面よりも上。
    for (device_id, popup) in shown_popups(app, screen) {
        let id = popup_id(app, popup.window.xid);
        ui.reserve_floating_region(&id, popup.window.rect);
        ui.floating_region_takes_focus(&id, region_id(app, device_id));
    }
}

fn corner_id(app: &AppData, device_id: u64) -> impl std::hash::Hash + use<> {
    ("device_window_corner", app.cur.key, device_id)
}

/// エディタの大きさを変える掴み所。プラグイン自身の角の掴み所を隠さないよう、ほとんどを画面の外に置く。
/// 画面が本体の窓からはみ出していても掴めるよう、本体の窓の中へ寄せる。
fn corner_rect(window: Rect, screen: Rect) -> Rect {
    const INSIDE: f32 = 3.0;
    Rect {
        x: (window.x + window.w - INSIDE).min(screen.x + screen.w - CORNER),
        y: (window.y + window.h - INSIDE).min(screen.y + screen.h - CORNER),
        w: CORNER,
        h: CORNER,
    }
}

/// 角を掴んだときの、画面の中身の矩形と倍率。
#[derive(Default)]
struct CornerGrab {
    start: Option<(Rect, f32)>,
    /// 最後にプラグインへ頼んだ大きさと、そのときの絵の大きさ・時刻。
    asked: Option<Asked>,
}

struct Asked {
    size: (u32, u32),
    picture: (u32, u32),
    at: Instant,
}

/// プラグインが描き直すのを、次の大きさを頼む前に待つ上限 (描き直しの重いプラグインに、途中の大きさを積まない)。
const RESIZE_WAIT: Duration = Duration::from_millis(100);

/// 角のドラッグ: プラグイン自身のリサイズ。`Ctrl` を押して始めたら、縦横比を保った絵の拡大縮小。
fn draw_corner(app: &AppData, ui: &mut Ui<'_, AppData>, w: DeviceWindow, screen: Rect) {
    let device_id = w.device_id;
    let window = window_rect(app, w, screen);
    let corner = corner_rect(window, screen);
    let drag = ui.take_drag_in_rect(corner_id(app, device_id), corner);
    if drag.is_some() || ui.pointer().pos.is_some_and(|(x, y)| corner.contains(x, y)) {
        ui.set_cursor(CursorIcon::NwseResize);
        for i in 0..3 {
            let at = 1.0 + 3.0 * i as f32;
            let dot = Rect { x: corner.x + 3.0 + at, y: corner.y + 3.0 + at, w: 2.0, h: 2.0 };
            ui.panel(("device_window_grip", device_id, i), dot, app.theme.core.text, 0.0);
        }
    }
    let Some(d) = drag else { return };
    let grab_id = WidgetId::ROOT.child(("device_window_corner_grab", device_id));
    if matches!(d.kind, DragKind::Started) {
        *ui.widget_state(grab_id) = CornerGrab { start: Some((body_rect(window), w.scale)), asked: None };
    }
    let grab: &mut CornerGrab = ui.widget_state(grab_id);
    let Some((body, scale)) = grab.start else { return };
    // 押しただけなら何もしない (引いてから戻したときは、元の大きさを頼む)。
    if d.delta == (0.0, 0.0) && grab.asked.is_none() && w.scale == scale {
        return;
    }
    let (width, height) = (body.w + d.delta.0, body.h + d.delta.1);
    if !d.start_modifiers.ctrl {
        let px = |v: f32| (v / scale).round().max(1.0) as u32;
        let size = (px(width), px(height));
        let picture = app.editor_panel(device_id).map_or((0, 0), |e| e.picture.size);
        let ready = grab.asked.as_ref().is_none_or(|a| {
            let settled = a.picture != picture || a.at.elapsed() >= RESIZE_WAIT || matches!(d.kind, DragKind::Released);
            a.size != size && settled
        });
        if ready {
            grab.asked = Some(Asked { size, picture, at: Instant::now() });
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.move_device_window(device_id, window);
                app.resize_plugin_editor(device_id, size);
            }));
        }
        return;
    }
    // 対角線の向きに動かした分。
    let ratio = (width * body.w + height * body.h) / (body.w * body.w + body.h * body.h);
    let next = clamp_scale(scale * ratio);
    if next != w.scale {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.move_device_window(device_id, window);
            app.scale_device_window(device_id, next);
        }));
    }
}

fn popup_id(app: &AppData, xid: u32) -> impl std::hash::Hash + use<> {
    ("device_window_popup", app.cur.key, xid)
}

/// 画面に出すメニュー 1 枚。
#[derive(Clone, Copy)]
struct ShownPopup {
    window: Shown,
    picture: EditorPicture,
    /// 画面からはみ出さないようにずらした、親の左上からの位置 (プラグインの px)。ずらしていなければ `None`。
    moved: Option<(i32, i32)>,
}

/// 開いているメニュー (下から上) と、そのエディタの device。
fn shown_popups(app: &AppData, screen: Rect) -> Vec<(u64, ShownPopup)> {
    let mut out: Vec<(u64, ShownPopup)> = Vec::new();
    for w in app.shown_device_windows() {
        let Some(editor) = app.editor_panel(w.device_id) else { continue };
        let body = body_rect(window_rect(app, w, screen));
        for p in &editor.popups {
            let parent = out.iter().find(|(_, o)| o.window.xid == p.parent).map(|(_, o)| o.window.rect);
            let origin = parent.unwrap_or(body);
            let rect = place_popup(origin, parent.is_some(), p.at, p.picture.size, w.scale, screen);
            let at = (((rect.x - origin.x) / w.scale).round() as i32, ((rect.y - origin.y) / w.scale).round() as i32);
            let window = Shown { xid: p.xid, rect, scale: w.scale };
            out.push((w.device_id, ShownPopup { window, picture: p.picture, moved: (at != p.at).then_some(at) }));
        }
    }
    out
}

/// メニューを置く矩形。画面の右へはみ出すサブメニューは親の左へ折り返し、残りは内側へ寄せる。
fn place_popup(parent: Rect, submenu: bool, at: (i32, i32), size: (u32, u32), scale: f32, screen: Rect) -> Rect {
    let (w, h) = (size.0 as f32 * scale, size.1 as f32 * scale);
    let (mut x, y) = (parent.x + at.0 as f32 * scale, parent.y + at.1 as f32 * scale);
    if submenu && x + w > screen.x + screen.w && parent.x - w >= screen.x {
        x = parent.x - w;
    }
    Rect {
        x: x.min(screen.x + screen.w - w).max(screen.x),
        y: y.min(screen.y + screen.h - h).max(screen.y),
        w,
        h,
    }
}

/// [`draw`] の代わりに呼ぶ (画面全体が塞がれている間)。エディタの、押しているボタンを放す。
pub fn release_input(app: &AppData, ui: &mut Ui<'_, AppData>) {
    Router::default().finish(app, ui);
}

/// 背景の後に呼ぶ。
pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, screen: Rect) {
    focus_opened(app, ui);
    if app.shown_device_windows().next().is_none() {
        release_input(app, ui);
        return;
    }
    let mut router = Router::default();
    let scope = app.live_param_scope();
    let focused = focused(app, ui.focused_floating_window());
    for w in app.shown_device_windows() {
        ui.with_floating_region(region_id(app, w.device_id), |ui| {
            let body = draw_window(app, ui, w, focused == Some(w.device_id), &scope, screen);
            if let Some(editor) = accepts_input(app, w.device_id) {
                router.offer(ui, Shown { xid: editor.xid, rect: body, scale: w.scale });
            }
        });
        if app.editor_panel(w.device_id).is_some() {
            ui.with_floating_region(corner_id(app, w.device_id), |ui| draw_corner(app, ui, w, screen));
        }
    }
    for (device_id, p) in shown_popups(app, screen) {
        ui.with_floating_region(popup_id(app, p.window.xid), |ui| {
            ui.push_textured_quad(TexturedQuad::new(p.window.rect, p.picture.texture));
            // 自分の窓にも出しているエディタのメニューは、窓の側だけが動かす。
            if accepts_input(app, device_id).is_none() {
                return;
            }
            router.offer(ui, p.window);
            if let Some(at) = p.moved {
                let xid = p.window.xid;
                ui.push_edit(Edit::mutate(move |_: &mut AppData| crate::editor_link::place_popup(xid, at)));
            }
        });
    }
    raise_pressed(app, ui);
    router.finish(app, ui);
}

/// 本体の中で操作するエディタ (自分の窓にも出しているときは、操作は窓の側)。
pub(crate) fn accepts_input(app: &AppData, device_id: u64) -> Option<&EditorPanel> {
    app.editor_panel(device_id).filter(|_| app.editor_in_main(device_id))
}

fn draw_window(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    w: DeviceWindow,
    focused: bool,
    scope: &LiveParamScope,
    screen: Rect,
) -> Rect {
    let device_id = w.device_id;
    let committed = window_rect(app, w, screen);
    let mut rect = committed;
    let shown_w = committed.w.min(screen.x + screen.w - committed.x);
    let title_drag = Rect { w: shown_w - CLOSE_W, h: TITLE_H, ..committed };
    if let Some(d) = ui.take_drag_in_rect(("device_window_move", app.cur.key, device_id), title_drag) {
        let moved = Rect { x: committed.x + d.delta.0, y: committed.y + d.delta.1, ..committed };
        rect = floating_window::clamp_to_screen(moved, screen, committed.w, committed.h);
        // 押しただけでは位置を決めない (決めると、次からインスペクタの隣に出なくなる)。
        if matches!(d.kind, DragKind::Released) && d.delta != (0.0, 0.0) {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.move_device_window(device_id, rect)));
        }
    }
    let title = app.device_window_title(device_id);
    // 本体の窓より広くても、✕ は見える所に置く。
    let rect = Rect { w: rect.w.min(screen.x + screen.w - rect.x), ..rect };
    floating_window::draw_focusable_chrome(ui, &app.theme.core, ("device_window", device_id), rect, &title, focused, move |app| {
        app.close_device_window(device_id);
    });
    let body = Rect { w: committed.w, ..body_rect(rect) };
    if let Some(editor) = app.editor_panel(device_id) {
        ui.push_textured_quad(TexturedQuad::new(body, editor.picture.texture));
    } else {
        draw_own(app, ui, device_id, scope, body);
    }
    body
}

/// daw_gui 自身が描く画面の中身。
fn draw_own(app: &AppData, ui: &mut Ui<'_, AppData>, device_id: u64, scope: &LiveParamScope, body: Rect) {
    let (surface, bg) = (ParamSurface::DeviceWindow, app.theme.core.panel);
    match app.own_window(device_id) {
        Some(OwnWindow::Fm4) => {
            if let Some(panel) = fm4::Panel::new(app, device_id, surface, scope, bg) {
                fm4::draw_large(app, ui, &panel, body);
            }
        }
        Some(OwnWindow::AutoFilter) => {
            let Some((device, owner_id)) = app.par_device_node(device_id) else { return };
            let owner = ParamOwner::resolve(app.cur.song_doc.song(), owner_id);
            let Some((dev, owner)) = device.as_native().zip(owner) else { return };
            if let Some(panel) = auto_filter::Panel::new(app, dev, owner, scope, surface, bg) {
                auto_filter::draw_large(app, ui, &panel, body);
            }
        }
        None => {}
    }
}
