//! Mixer の格子の右端の、シーンの見出しの列 (横スクロールしない)。見出しの中身・見た目・運び方はランチャー帯と同じ
//! (`launcher::scene_head`) で、ここは縦に並べて、押した / 離した場所を解くだけ。

use daw_ui_core::{Ui, WidgetId};
use daw_ui_platform::CursorIcon;
use daw_ui_renderer::{Color, Rect, RectCommand};

use crate::app::AppData;
use crate::event_launcher::{LauncherEvent, LauncherPane};
use crate::state::RenameSurface;
use crate::view::mixer_launcher::{self as ml, CELL_H, View};
use crate::widgets::arrangement::launcher::LauncherSceneView;
use crate::widgets::arrangement::launcher::cell_face::INLINE_NAME_FONT;
use crate::widgets::arrangement::launcher::scene_head::{self, SceneDragSession};
use crate::widgets::select_modifier::SelectModifier;

fn drag_wid() -> WidgetId {
    WidgetId::ROOT.child(b"mixer_scene_drag")
}

/// `rect` = 列 (`ml::head_height` の高さ)、`pane` = Mixer の面。
pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, rect: Rect, pane: Rect) {
    let grid = Rect { h: ml::grid_height(app), ..rect };
    fill(ui, rect, app.theme.core.panel);
    let on_head = ml::hovered(ui, grid, view.handle);
    crate::view::launcher_bridge::mirror_scene_hover(app, ui, LauncherPane::Mixer, on_head);
    if grid.h > 0.0 {
        fill(ui, grid, view.style.header_bg);
        for i in view.first_row..view.first_row + view.rows {
            head(app, ui, view, i, grid);
        }
        drag(ui, view, grid, pane);
        ml::draw_all_buttons(ui, view, Rect { y: rect.y + grid.h, h: ml::buttons_height(app), ..rect });
    }
}

fn fill(ui: &mut Ui<'_, AppData>, rect: Rect, fill: Color) {
    ui.push_rect(RectCommand { rect, fill, border: Color::TRANSPARENT, border_width: 0.0, radius: [0.0; 4], clip_rect: None });
}

/// 上から `index` 番目の行の上端。
#[allow(clippy::cast_precision_loss)]
fn row_y(view: &View<'_>, grid: Rect, index: usize) -> f32 {
    grid.y + (index as f32 - view.first_row as f32) * CELL_H
}

/// 見出し 1 つ。まだ無いシーンの行にも、帯と同じ番号と ▶ を出す (▶ は全部の行を止める)。
fn head(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, index: usize, grid: Rect) {
    let placeholder;
    let scene = if let Some(s) = view.scenes.get(index) {
        s
    } else {
        placeholder = LauncherSceneView::placeholder(index, view.style.header_bg);
        &placeholder
    };
    let r = Rect { x: grid.x + 2.0, y: row_y(view, grid, index) + 1.0, w: grid.w - 4.0, h: CELL_H - 2.0 };
    let launch = scene_head::launch_rect(r);
    let play_id = WidgetId::ROOT.child((b"mixer_launcher_scene", index));
    let touch = (ml::hovered(ui, launch, view.handle), ml::holding(ui, play_id));
    ui.heavy(("mixer_launcher_scene", index), |hctx| {
        scene_head::push_scene_head(hctx, r, scene, &view.style, touch, INLINE_NAME_FONT);
    });
    let m = ui.pointer().modifiers;
    let play = LauncherEvent::LaunchScene { scene_id: scene.id, pressed: true, immediate: m.alt };
    ml::press_launch(app, ui, play_id, launch, view.handle, play);
    // ▶ の外 = 選ぶ / 運ぶ (まだ無いシーンは掴めない)。
    let over_launch = |pos: Option<(f32, f32)>| pos.is_some_and(|(x, y)| launch.contains(x, y));
    if scene.id != 0 {
        if ml::hovered(ui, r, view.handle) && !over_launch(ui.hover_pos()) {
            ui.set_cursor(CursorIcon::Move);
        }
        let pos = ui.pointer().pos;
        if !over_launch(pos)
            && ml::pressed(ui, drag_wid(), r, view.handle)
            && let Some(pos) = pos
        {
            let session = SceneDragSession::begin(scene.id, pos, m);
            *ui.widget_state(drag_wid()) = Some(session);
        }
    }
    crate::view::launcher_bridge::scene_menu(app, ui, (scene.id, index), r, RenameSurface::Mixer);
}

/// 掴んでいる見出しを進める: 動かさずに離した = 選ぶ、Mixer の中で離した = 並べ替え (入る境目に線)。Esc と、
/// 離したのを見られなかった掴みは捨てる。掴んだ見出しがスクロールで隠れても続く。
fn drag(ui: &mut Ui<'_, AppData>, view: &View<'_>, grid: Rect, pane: Rect) {
    let dropped = ui.drag_cancel_requested() || ui.press_taken_from(drag_wid());
    let pointer = ui.pointer();
    let slot: &mut Option<SceneDragSession> = ui.widget_state(drag_wid());
    if dropped {
        *slot = None;
    }
    let Some(d) = slot.as_mut() else {
        return;
    };
    let released = pointer.primary_just_released;
    if !released && let Some(pos) = pointer.pos {
        d.follow(pos, pointer.modifiers);
    }
    let d = *d;
    if released {
        *slot = None;
    }
    if !d.moved() {
        if released {
            let modifier = SelectModifier::from_modifiers(d.last_shift, d.last_ctrl);
            ml::send(ui, LauncherEvent::SelectScene { scene_id: d.scene_id, modifier });
        }
        return;
    }
    let (x, y) = d.last_mouse;
    if !pane.contains(x, y) {
        return;
    }
    // 段が格子より低いと、格子の下は見えていない。
    let seen_h = grid.h.min(pane.y + pane.h - grid.y);
    #[allow(clippy::cast_precision_loss)]
    let gap = scene_head::reorder_gap(y - grid.y, seen_h, CELL_H, view.first_row as f32, view.scenes.len());
    if released {
        if let Some(scene_ids) = d.reorder(&view.scenes, gap) {
            ml::send(ui, LauncherEvent::MoveScenes { scene_ids, gap: gap as usize });
        }
        return;
    }
    ui.set_cursor(CursorIcon::Move);
    let h = view.style.reorder_drop_indicator_h;
    let line = row_y(view, grid, gap as usize).clamp(grid.y, grid.y + seen_h);
    fill(ui, Rect { x: pane.x, y: line - h * 0.5, w: pane.w, h }, view.style.reorder_drop_indicator);
}
