//! カメラのレーンの帯 (`docs/plan_daw_screen_mv.md` §5.9)。コードトラックの帯の直下に曲で 1 本、縦スクロールしても上に残る。
//!
//! 箱 1 つ = ショット 1 つで、次のショットの頭まで続く (最初のショットより前は、同じ見た目なので薄く伸ばす)。ドラッグで
//! 切り替わる時刻を動かし、クリックで選び、ダブルクリックで改名 (何も無い所なら今の画面を置く)、右クリックでメニュー。
//! 選択は `CameraState::selected` で画面の選択とは別 — 帯を触っただけでカメラは外れない。

use std::sync::Arc;

use common::model::{FollowMode, Shot};
use daw_ui_core::color::composite_over;
use daw_ui_core::{CursorIcon, Edit, Ui, WidgetId};
use daw_ui_renderer::{Color, GlyphArea, Rect};

use crate::widgets::release_rewind::{RewindAxes, accept_release_pos};
use crate::app::{AppData, AppEvent};
use crate::event_camera::CameraEvent;
use crate::state::camera::CameraMode;
use crate::state::{RenameSurface, RenameTarget};
use crate::widgets::arrangement::draw::{push_filled_rect, push_section_border, push_selection_ring};
use crate::widgets::arrangement::frame::ArrangementFrame;
use crate::widgets::arrangement::geometry::{CLIP_CLICK_DRAG_SLOP_PX, header_resize_splitter_at, px_to_beat, section_rect_from};
use super::chord_lane::controls;

const LANE_H: f32 = 20.0;
const MENU_ID: &str = "camera_lane_menu";
/// 右クリックメニューの追従方式の並び。
const FOLLOWS: [(FollowMode, &str); 3] =
    [(FollowMode::Off, "固定"), (FollowMode::Scroll, "連続"), (FollowMode::Page, "ページ")];

/// 帯の高さ (隠していれば 0)。
#[must_use]
pub(in crate::widgets::arrangement) fn lane_h(app: &AppData) -> f32 {
    if app.cur.view.look.camera_lane { LANE_H } else { 0.0 }
}

/// ショットのドラッグ 1 回。
#[derive(Clone, Copy)]
struct ShotDrag {
    id: u32,
    start: f64,
    anchor_x: f32,
    last_x: f32,
    /// release フレームの modifier は先に落ちうるので、継続フレームの値を持つ。
    last_alt: bool,
}

impl ShotDrag {
    fn is_click(self) -> bool {
        !self.last_alt && (self.last_x - self.anchor_x).abs() < CLIP_CLICK_DRAG_SLOP_PX
    }

    /// 離したときの頭の拍 (描画と確定が同じ値を使う)。
    fn target(self, f: &ArrangementFrame<'_>) -> f64 {
        if self.is_click() {
            return self.start;
        }
        let raw = f64::from(self.last_x - self.anchor_x) * f.beat_per_px;
        let delta = f.view.snap.snap_delta_at_pivot(self.start, raw, self.last_alt, f.zoom_x_px_per_beat);
        (self.start + delta).max(0.0)
    }
}

#[derive(Default)]
struct LaneState {
    drag: Option<ShotDrag>,
}

/// 帯に並ぶ箱 1 つ。
struct ShotBox {
    /// `CameraTrack::shots` の添字。`None` = 最初のショットより前。
    index: Option<usize>,
    /// 並び順 (名前の無いショットの番号)。
    order: usize,
    rect: Rect,
}

fn state_id(f: &ArrangementFrame<'_>) -> WidgetId {
    f.wid.child(b"camera_lane")
}

fn send(ui: &mut Ui<'_, AppData>, ev: AppEvent) {
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(ev)));
}

fn begin_rename(id: u32) -> AppEvent {
    AppEvent::BeginRename { target: RenameTarget::Shot(id), surface: RenameSurface::Header }
}

fn follow_label(mode: FollowMode) -> &'static str {
    FOLLOWS.iter().find(|(m, _)| *m == mode).map_or("", |(_, l)| l)
}

/// 見えている箱。`moving` = ドラッグ中のショットと、その行き先。
fn boxes(app: &AppData, f: &ArrangementFrame<'_>, moving: Option<(u32, f64)>) -> Vec<ShotBox> {
    let shots = &app.cur.song_doc.song().camera.shots;
    let mut heads: Vec<(f64, usize)> = shots.iter().enumerate().map(|(i, s)| (s.start_beat, i)).collect();
    if let Some((id, beat)) = moving
        && let Some(i) = shots.iter().position(|s| s.id == id)
    {
        heads[i].0 = beat;
        heads.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    let end = f.view.start_beat + f.view.len_beats;
    let mut out = Vec::new();
    if let Some(&(first, _)) = heads.first()
        && first > f.view.start_beat
    {
        out.push(ShotBox { index: None, order: 0, rect: section_rect_from(0.0, first, f.view, f.camera_rect) });
    }
    for (order, &(start, i)) in heads.iter().enumerate() {
        let next = heads.get(order + 1).map_or(end.max(start), |h| h.0);
        if next > f.view.start_beat && start < end {
            let rect = section_rect_from(start, next - start, f.view, f.camera_rect);
            out.push(ShotBox { index: Some(i), order, rect });
        }
    }
    out
}

/// 帯の `x` にあるショット。
fn shot_at_x<'a>(app: &'a AppData, f: &ArrangementFrame<'_>, x: f32) -> Option<&'a Shot> {
    let hit = boxes(app, f, None).into_iter().rev().find(|b| x >= b.rect.x && x < b.rect.x + b.rect.w)?;
    app.cur.song_doc.song().camera.shots.get(hit.index?)
}

/// いま効いているショット (強調する)。カメラが画面を持っている間と、書き出す絵の中だけ。
fn active_shot(app: &AppData) -> Option<u32> {
    let shown = app.cur.camera.mode == CameraMode::Following || app.ui_ephemeral.capturing_screen;
    let beat = app.cur.transport.playhead_beat.unwrap_or(0.0);
    shown.then(|| app.cur.song_doc.song().camera.shot_at(beat).map(|s| s.id)).flatten()
}

/// 帯の 1 フレーム。`chord_lane::run` と同じ位置で呼ぶ (描画はプレイヘッド / ループ帯より奥、カーソルは後勝ち)。
pub(in crate::widgets::arrangement) fn run(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    if f.camera_rect.h <= 0.0 {
        return;
    }
    // 改名中は入力欄 (この帯の上) に譲る。
    let renaming = matches!(app.cur.peph.inline_rename.as_ref().map(|r| r.target), Some(RenameTarget::Shot(_)));
    if !renaming {
        press(ui, app, f);
    }
    let (drag, released) = advance(ui, app, f);
    draw(ui, app, f, drag);
    if let Some(d) = released
        && !d.is_click()
    {
        send(ui, AppEvent::Camera(CameraEvent::MoveShot { id: d.id, beat: d.target(f) }));
    }
    if !renaming
        && let Some((x, _)) = ui.take_double_click_in_rect(f.camera_rect)
    {
        match shot_at_x(app, f, x) {
            Some(s) => send(ui, begin_rename(s.id)),
            None => send(ui, AppEvent::Camera(CameraEvent::PutShot { beat: Some(beat_at(f, x)) })),
        }
    }
    menu(ui, app, f);
    let over = f.hover_pos.is_some_and(|(x, y)| f.camera_rect.contains(x, y) && shot_at_x(app, f, x).is_some());
    if drag.is_some() || over {
        ui.set_cursor(CursorIcon::Move);
    }
}

fn beat_at(f: &ArrangementFrame<'_>, x: f32) -> f64 {
    let raw = px_to_beat(x, f.camera_rect.x, f.camera_rect.w, f.view).max(0.0);
    f.view.snap.snap_beat(raw, f.pointer.modifiers.alt, f.zoom_x_px_per_beat).max(0.0)
}

fn press(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    let Some((x, y)) = f.pointer.pos.filter(|_| f.pointer.primary_just_pressed) else { return };
    if !f.camera_rect.contains(x, y)
        || ui.has_open_popups()
        || header_resize_splitter_at(f.rect, f.header_w, f.style, x, y)
    {
        return;
    }
    ui.claim_press(state_id(f));
    let drag = shot_at_x(app, f, x).map(|s| ShotDrag {
        id: s.id,
        start: s.start_beat,
        anchor_x: x,
        last_x: x,
        last_alt: f.pointer.modifiers.alt,
    });
    let st: &mut LaneState = ui.widget_state(state_id(f));
    st.drag = drag;
    let id = drag.map(|d| d.id);
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.select_shot(id)));
}

/// ドラッグを進め、`(生きているドラッグ, このフレームで離したドラッグ)` を返す。
fn advance(
    ui: &mut Ui<'_, AppData>,
    app: &AppData,
    f: &ArrangementFrame<'_>,
) -> (Option<ShotDrag>, Option<ShotDrag>) {
    let cancelled = ui.drag_cancel_requested();
    let p = f.pointer;
    let st: &mut LaneState = ui.widget_state(state_id(f));
    if cancelled || !(p.primary_pressed || p.primary_just_pressed || p.primary_just_released) {
        st.drag = None;
    }
    // 掴んでいる間に曲の側が動いた / 消えた (Undo) なら、古い頭からの差で確定しない。
    let camera = &app.cur.song_doc.song().camera;
    st.drag.take_if(|d| camera.shot_by_id(d.id).is_none_or(|s| !common::model::same_beat(s.start_beat, d.start)));
    let Some(d) = st.drag.as_mut() else { return (None, None) };
    if p.primary_just_released {
        // release は press の位置へ巻き戻って届くことがあるので、直前の位置で確定する。
        if let Some((x, _)) = p.pos.filter(|&(x, _)| accept_release_pos(true, RewindAxes::X { cur: x, anchor: d.anchor_x })) {
            d.last_x = x;
        }
        let d = st.drag.take();
        return (d, d);
    }
    if let Some((x, _)) = p.pos {
        d.last_x = x;
    }
    d.last_alt = p.modifiers.alt;
    (Some(*d), None)
}

fn draw(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>, drag: Option<ShotDrag>) {
    let items = boxes(app, f, drag.map(|d| (d.id, d.target(f))));
    // 選択枠は手元のもの (書き出す絵には出さない)。
    let selected = app.cur.camera.selected.filter(|_| !app.ui_ephemeral.capturing_screen);
    let active = active_shot(app);
    let shots = &app.cur.song_doc.song().camera.shots;
    let p = &app.theme.core;
    let quiet = composite_over(p.accent.with_alpha(0.12), p.panel_raised);
    let before_first = composite_over(p.accent.with_alpha(0.05), p.panel);
    ui.heavy(("arrangement_camera_lane", &f.id), |hctx| {
        let style = f.style;
        let text = |label: &str, left: f32, r: Rect, color: Color| GlyphArea {
            text: Arc::from(label),
            left,
            top: r.y + (r.h - style.clip_text_size) * 0.5,
            font_size: style.clip_text_size,
            line_height: style.clip_text_size * 1.2,
            color,
            clip_rect: Some(r),
            ..GlyphArea::default()
        };
        if f.camera_header_rect.w > 0.0 {
            let r = f.camera_header_rect;
            push_filled_rect(hctx, r, style.arranger_lane_bg);
            hctx.push_text(text("Camera", r.x + 4.0, r, style.arranger_label_color));
        }
        push_filled_rect(hctx, f.camera_rect, style.arranger_lane_bg);
        hctx.with_clip_rect(f.camera_rect, |hctx| {
            if items.is_empty() {
                let r = f.camera_rect;
                hctx.push_text(text("C: 今の画面をショットとして置く", r.x + 4.0, r, style.arranger_label_color));
            }
            for b in &items {
                let shot = b.index.map(|i| &shots[i]);
                let fill = match shot {
                    None => before_first,
                    Some(s) if active == Some(s.id) => p.accent,
                    Some(_) => quiet,
                };
                push_filled_rect(hctx, b.rect, fill);
                if shot.is_some_and(|s| selected == Some(s.id)) {
                    push_selection_ring(hctx, b.rect, style, 0.0, Some(b.rect));
                } else {
                    push_section_border(hctx, b.rect, style.clip_border, 1.0);
                }
                // 頭が画面の左へ出ていても、名前は見えている範囲の左端に出す。
                let left = b.rect.x.max(f.camera_rect.x) + 4.0;
                if let Some(s) = shot
                    && b.rect.x + b.rect.w - left > 8.0
                {
                    let follow = follow_label(s.look.follow);
                    let label = if s.name.is_empty() {
                        format!("ショット {} · {follow}", b.order + 1)
                    } else {
                        format!("{} · {follow}", s.name)
                    };
                    hctx.push_text(text(&label, left, b.rect, p.ink_for(fill)));
                }
            }
        });
    });
}

fn menu(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    let clicked = ui.take_secondary_click_in_rect(f.camera_rect).map(|pos| (pos, shot_at_x(app, f, pos.0).map(|s| s.id), beat_at(f, pos.0)));
    // 閉じている間は項目を組まない。
    if clicked.is_none() && !ui.is_context_menu_open(MENU_ID) {
        return;
    }
    if let Some((_, id, beat)) = clicked {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.cur.camera.menu = Some((id, beat));
            if id.is_some() {
                app.select_shot(id);
            }
        }));
    }
    let Some((id, beat)) = clicked.map(|(_, id, beat)| (id, beat)).or(app.cur.camera.menu) else { return };
    let mut items: Vec<(String, AppEvent)> =
        vec![("ここに今の画面を置く".into(), AppEvent::Camera(CameraEvent::PutShot { beat: Some(beat) }))];
    if let Some(s) = id.and_then(|id| app.cur.song_doc.song().camera.shot_by_id(id)) {
        let id = s.id;
        items.push(("今の画面で更新".into(), AppEvent::Camera(CameraEvent::UpdateShot { id })));
        items.push(("名前を変更".into(), begin_rename(id)));
        for (follow, label) in FOLLOWS {
            let mark = if s.look.follow == follow { "✓ " } else { "　 " };
            items.push((format!("{mark}横の追従: {label}"), AppEvent::Camera(CameraEvent::SetShotFollow { id, follow })));
        }
        items.push(("削除".into(), AppEvent::Camera(CameraEvent::DeleteShot { id })));
    }
    let (labels, mut actions): (Vec<String>, Vec<AppEvent>) = items.into_iter().unzip();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    ui.context_menu_at(MENU_ID, clicked.map(|(pos, ..)| pos), &labels, move |i, ui| {
        if i < actions.len() {
            send(ui, actions.swap_remove(i));
        }
    });
}

/// `render::dispatch` の後に描くもの: 見出しのボタンと改名の入力欄。
pub(in crate::widgets::arrangement) fn after_render(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    if f.camera_rect.h <= 0.0 {
        return;
    }
    if let Some(r) = app.cur.peph.inline_rename.as_ref()
        && let RenameTarget::Shot(id) = r.target
        && let Some(i) = app.cur.song_doc.song().camera.shots.iter().position(|s| s.id == id)
        && let Some(b) = boxes(app, f, None).iter().find(|b| b.index == Some(i))
    {
        let x = b.rect.x.max(f.camera_rect.x);
        // 短いショットでも打てる幅を取る。
        let w = (b.rect.x + b.rect.w - x).clamp(80.0, 240.0);
        let rect = Rect { x: x + 2.0, y: b.rect.y + 1.0, w, h: b.rect.h - 2.0 };
        crate::view::rename_input::draw(app, ui, r.target, RenameSurface::Header, rect);
    }
    let r = f.camera_header_rect;
    if r.w < 116.0 {
        return;
    }
    let mut right = r.x + r.w - 2.0;
    if ui.button_at_clicked_sized("camera_lane_put", "＋", controls::take_right(&mut right, r, 18.0), controls::FONT) {
        send(ui, AppEvent::Camera(CameraEvent::PutShot { beat: None }));
    }
    let (label, on) = match app.cur.camera.mode {
        CameraMode::Off => ("OFF", false),
        CameraMode::Following => ("ON", true),
        // 手で動かしたので待っている。次の再生 / シークで戻る。
        CameraMode::Detached => ("待機", true),
    };
    let b = controls::take_right(&mut right, r, 34.0);
    let _ = ui.toggle_button_at("camera_lane_on", label, b, on, &controls::style(app), |_| {
        Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::Camera(CameraEvent::ToggleCamera)))
    });
}
