//! Mixer の格子 (Bitwig の Mix ビューの Clip Launcher、`docs/plan_midi_devices_launchpad.md` Q2-Q7)。
//!
//! ストリップの上に積む。縦の列 = トラック (ストリップと同じ列)、横の行 = シーン:
//!
//! ```text
//! | ▶ セル | ▶ セル | … | ▶ シーン |   ← 格子 (開いているときだけ。多いシーンは格子の中で縦スクロール)
//! |══════════════════════════════|   ← 境目 (ドラッグで格子とフェーダーの高さを分け合う)
//! | 鳴っている名前 ■ | …    | ■ 全停止 |   ← 常設の帯 (クリックで格子の開閉、全トラック一括)
//! | strip | strip | …               (ここから下が既存のストリップ)
//! ```
//!
//! - 開閉は EQ / Comp の帯と同じ規則 (`docs/plan_channel_strip.md` §4): 開いた格子の高さぶん Mixer の段を上へ
//!   伸ばす (`view::right_column` が [`grid_height`] を足す)。フェーダーの位置と長さは開閉で変わらない。
//! - 境目のドラッグは **Mixer の段の上端を動かさず**、格子とフェーダーで高さを分け合う: 格子が伸びたぶんだけ
//!   Mixer の段の高さの記憶 (`PanelLayout::mixer_frac`) を縮めて、上へ足す量の増加を打ち消す。
//! - 操作はランチャー帯と同じ `LauncherEvent` を出す (同じセル / 同じ選択 / 同じ編集面)。
//! - 右端のシーンの列は横スクロールしない。

use std::collections::HashMap;

use daw_ui_core::{Edit, Orientation, Ui, WidgetId};
use daw_ui_renderer::{Color, Rect, RectCommand};

use crate::app::{AppData, AppEvent};
use crate::event_launcher::{LauncherEvent, LauncherRow};
use crate::handler::launcher::LauncherRowLive;
use crate::view::track_color;
use crate::widgets::select_modifier::SelectModifier;

/// 格子 1 行 (シーン 1 つ) の高さ (px)。
pub const CELL_H: f32 = 20.0;
/// 常設の帯の高さ (px)。
pub const BAND_H: f32 = 20.0;
/// 右端のシーンの列の幅 (px、ストリップ 1 本と同じ)。
pub const SCENE_COL_W: f32 = 80.0;
/// 境目のつかみ代の高さ (px)。
const HANDLE_H: f32 = 6.0;
/// 格子の行数の既定 (Launchpad の 8×8 と同じ) と上限。
pub const DEFAULT_ROWS: u32 = 8;
pub const MAX_ROWS: u32 = 64;
/// 格子を伸ばしても、ストリップ (フェーダー) に必ず残す高さ (px)。
const MIN_STRIP_ROOM: f32 = 220.0;
/// ▶ の幅 (px)。
const LAUNCH_W: f32 = 16.0;
const FONT: f32 = 10.0;
/// 受け持ち枠の線の太さ (px)。
const RING_W: f32 = 2.0;

/// 開いている格子の高さ (閉じていれば 0)。Mixer の段を上へ伸ばす量 (`view::right_column` が使う)。
#[must_use]
pub fn grid_height(app: &AppData) -> f32 {
    if app.cur.view.mixer_launcher_open {
        #[allow(clippy::cast_precision_loss)]
        let rows = app.ui_prefs.mixer_launcher_rows.clamp(1, MAX_ROWS) as f32;
        rows * CELL_H
    } else {
        0.0
    }
}

/// ストリップの上に積む高さ (格子 + 常設の帯)。
#[must_use]
pub fn head_height(app: &AppData) -> f32 {
    grid_height(app) + BAND_H
}

/// 1 フレーム分の見え方。
pub struct View {
    scenes: Vec<SceneView>,
    cols: HashMap<u32, ColView>,
    /// 格子の最初に見えているシーンの位置。
    first_row: usize,
    /// 見えている行数。
    rows: usize,
    blink: bool,
    /// 境目のつかみ代 ([`boundary_rect`])。セルの ▶ / ドラッグはここで press を取らない (後勝ちの press の
    /// 取り合いで、セルを撃つのと境目のドラッグが両方始まらないように)。
    pub handle: Rect,
}

/// 格子と常設の帯の境目のつかみ代 (格子が閉じていれば幅 0)。`pane` = Mixer の面。
#[must_use]
pub fn boundary_rect(app: &AppData, pane: Rect) -> Rect {
    let grid_h = grid_height(app);
    if grid_h <= 0.0 {
        return Rect { x: pane.x, y: pane.y, w: 0.0, h: 0.0 };
    }
    Rect { x: pane.x, y: pane.y + grid_h - HANDLE_H * 0.5, w: pane.w, h: HANDLE_H }
}

struct SceneView {
    id: u32,
    name: String,
    color: Color,
}

struct ColView {
    cells: HashMap<u32, CellView>,
    live: LauncherRowLive,
    /// 自分のセルを持てる行か (純粋なグループトラックは持たない、`row_accepts_cells`)。
    takes_cells: bool,
}

struct CellView {
    clip_id: u32,
    name: String,
    color: Color,
    muted: bool,
}

/// 縦スクロールの下限 (最初に見える行の最大): 最後のシーンの下に、少なくとも 1 行の空きの行が見えるところまで
/// (空きの行にセルを作ると、その行までのシーンが生える — ランチャー帯の空きプレースホルダ列と同じ)。
fn max_first_row(scenes: usize, rows: usize) -> usize {
    (scenes + 1).saturating_sub(rows)
}

/// `track_ids` = 並べているストリップの順。
#[must_use]
pub fn build(app: &AppData, track_ids: &[u32]) -> View {
    let song = app.cur.song_doc.song();
    let disabled = app.disabled_track_ids();
    let scenes: Vec<SceneView> = song
        .scenes
        .iter()
        .enumerate()
        .map(|(i, s)| SceneView {
            id: s.id,
            name: s.display_name(i),
            color: track_color::to_renderer(track_color::effective_scene_color(s)),
        })
        .collect();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rows = app.ui_prefs.mixer_launcher_rows.clamp(1, MAX_ROWS) as usize;
    let first_row = app.cur.view.mixer_launcher_scroll.min(max_first_row(scenes.len(), rows));
    // 組むセルは毎フレーム描くものだけ: 開いていれば見えている行、閉じていれば帯に出す鳴っているセル。
    let shown: Vec<u32> = if app.cur.view.mixer_launcher_open {
        scenes.iter().skip(first_row).take(rows).map(|s| s.id).collect()
    } else {
        Vec::new()
    };
    let cols = track_ids
        .iter()
        .filter_map(|id| song.track_by_id(*id))
        .map(|t| {
            let live = app.launcher_row_live(t.id, 0, t.launcher, |id| {
                t.session_clips
                    .iter()
                    .find(|sc| sc.clip.id == id)
                    .map(|sc| (sc.clip.length_beats, sc.launch.looping))
            });
            let playing = live.playback.playing_clip_id();
            let cells: HashMap<u32, CellView> = t
                .session_clips
                .iter()
                .filter(|sc| shown.contains(&sc.scene_id) || playing == Some(sc.clip.id))
                .map(|sc| {
                    let color = track_color::to_renderer(track_color::effective_clip_color(t, &sc.clip));
                    let view = CellView {
                        clip_id: sc.clip.id,
                        name: crate::widgets::arrangement::view_build::clip_display_label(&sc.clip, song).to_string(),
                        color: crate::widgets::arrangement::view_build::clip_color_for(color, !disabled.contains(&t.id)),
                        muted: sc.clip.muted,
                    };
                    (sc.scene_id, view)
                })
                .collect();
            let takes_cells = crate::handler::launcher_cells::row_accepts_cells(song, LauncherRow::Track(t.id));
            (t.id, ColView { cells, live, takes_cells })
        })
        .collect();
    let blink = app.cur.transport.playhead_beat.is_none_or(|b| f64::from(b).rem_euclid(1.0) < 0.5);
    View { scenes, cols, first_row, rows, blink, handle: Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 } }
}

/// 押したままの ▶ (離しで `pressed: false` を出す相手)。
#[derive(Default)]
struct Held {
    target: Option<HeldTarget>,
}

#[derive(Clone, Copy)]
enum HeldTarget {
    Cell(crate::event_launcher::LauncherCellKey),
    Scene(u32),
}

fn held_wid() -> WidgetId {
    WidgetId::ROOT.child(b"mixer_launcher_held")
}

fn send(ui: &mut Ui<'_, AppData>, ev: LauncherEvent) {
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Launcher(ev))));
}

/// 離したフレームなら、押したままの ▶ を離す。**Mixer を描かないフレームも含めて毎フレーム** root が呼ぶ
/// (押したまま Mixer の段を閉じると、Mixer の描画の中だけで見ていては離しを取り落とし、
/// Gate / Repeat のセルが握られたまま鳴り続ける)。
pub fn release_held(ui: &mut Ui<'_, AppData>) {
    if !ui.pointer().primary_just_released {
        return;
    }
    let Some(target) = ui.widget_state::<Held>(held_wid()).target.take() else {
        return;
    };
    send(
        ui,
        match target {
            HeldTarget::Cell(cell) => LauncherEvent::LaunchCell { cell, pressed: false, immediate: false },
            HeldTarget::Scene(scene_id) => LauncherEvent::LaunchScene { scene_id, pressed: false, immediate: false },
        },
    );
}

/// ▶ の press。押したら撃って、離すまで覚える。`avoid` (境目のつかみ代) の上では取らない。
fn press_launch(ui: &mut Ui<'_, AppData>, id: WidgetId, rect: Rect, avoid: Rect, target: HeldTarget) {
    let pointer = ui.pointer();
    let inside = !ui.has_open_popups()
        && pointer.pos.is_some_and(|(x, y)| rect.contains(x, y) && !avoid.contains(x, y));
    if !(pointer.primary_just_pressed && inside) {
        return;
    }
    ui.claim_press(id);
    let immediate = pointer.modifiers.alt;
    send(
        ui,
        match target {
            HeldTarget::Cell(cell) => LauncherEvent::LaunchCell { cell, pressed: true, immediate },
            HeldTarget::Scene(scene_id) => LauncherEvent::LaunchScene { scene_id, pressed: true, immediate },
        },
    );
    // 押して離したのが同じフレーム (重いフレーム) なら、ここで離す (`release_held` はこのフレームでもう済んでいる)。
    if pointer.primary_just_released {
        send(
            ui,
            match target {
                HeldTarget::Cell(cell) => LauncherEvent::LaunchCell { cell, pressed: false, immediate: false },
                HeldTarget::Scene(scene_id) => LauncherEvent::LaunchScene { scene_id, pressed: false, immediate: false },
            },
        );
    } else {
        ui.widget_state::<Held>(held_wid()).target = Some(target);
    }
}

/// 走行中セルの再生位置 (下端の溝 + バー + セルを横切る縦線)。形と色はランチャー帯と同じ 1 本
/// (`launcher::progress::progress_shapes`)。
fn push_progress(app: &AppData, ui: &mut Ui<'_, AppData>, cell: Rect, fill: Color, t: f32, clip: Rect) {
    use crate::widgets::arrangement::launcher::progress::{ProgressShapes, progress_shapes};
    let Some(s) = progress_shapes(&app.theme.core, cell, fill, t) else {
        return;
    };
    let ProgressShapes { groove, groove_color, bar, color, playhead } = s;
    push_box(ui, groove, groove_color, Color::TRANSPARENT, clip);
    push_box(ui, bar, color, Color::TRANSPARENT, clip);
    ui.push_rect(RectCommand {
        rect: playhead,
        fill: color,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [0.0; 4],
        clip_rect: Some(clip),
    });
}

fn push_box(ui: &mut Ui<'_, AppData>, rect: Rect, fill: Color, border: Color, clip: Rect) {
    ui.push_rect(RectCommand {
        rect,
        fill,
        border,
        border_width: if border.a > 0.0 { 1.0 } else { 0.0 },
        radius: [3.0; 4],
        clip_rect: Some(clip),
    });
}

/// ストリップ 1 本ぶんの列 (格子 + 常設の帯)。ストリップの横スクロールの中から、ストリップと同じ `x` で呼ぶ。
/// `top` = 格子の上端、`clip` = 格子と帯の見えている範囲 (シーンの列を除く)。
#[allow(clippy::too_many_arguments)]
pub fn draw_column(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View, track_id: u32, x: f32, w: f32, top: f32, clip: Rect) {
    let Some(col) = view.cols.get(&track_id) else {
        return;
    };
    let grid_h = grid_height(app);
    if grid_h > 0.0 {
        // シーンが足りない行は空きの行 (ランチャー帯の空きプレースホルダ列と同じ — セルを作ると
        // handler が `Song::ensure_scene_at` でシーンを生やす)。
        for i in view.first_row..view.first_row + view.rows {
            #[allow(clippy::cast_precision_loss)]
            let y = top + (i - view.first_row) as f32 * CELL_H;
            let scene_id = view.scenes.get(i).map_or(0, |s| s.id);
            draw_cell(app, ui, view, col, track_id, scene_id, i, Rect { x, y, w, h: CELL_H });
        }
    }
    draw_band(app, ui, col, track_id, Rect { x, y: top + grid_h, w, h: BAND_H }, clip);
}

#[allow(clippy::too_many_arguments)]
fn draw_cell(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View,
    col: &ColView,
    track_id: u32,
    scene_id: u32,
    scene_index: usize,
    slot: Rect,
) {
    let p = &app.theme.core;
    let r = Rect { x: slot.x + 1.0, y: slot.y + 1.0, w: slot.w - 2.0, h: slot.h - 2.0 };
    let row = LauncherRow::Track(track_id);
    // 部品の id は表示位置で作る (空きの行はシーンの id が無い = 0 で重なる)。
    let wid = WidgetId::ROOT.child((b"mixer_launcher_cell", track_id, scene_index));
    let Some(cell) = col.cells.get(&scene_id).filter(|_| scene_id != 0) else {
        // 空セル: 押すとキーボードの焦点を置く (選ぶ実体が無い、ランチャー帯と同じ)。ダブルクリックで作る。
        push_box(ui, r, p.window_bg, p.border, r);
        let inside = !ui.has_open_popups() && ui.pointer().pos.is_some_and(|(x, y)| r.contains(x, y));
        if ui.primary_click(wid, inside).clicked {
            send(ui, LauncherEvent::FocusCell { row, scene_index });
        }
        if col.takes_cells && !ui.has_open_popups() && ui.take_double_click_in_rect(r).is_some() {
            send(ui, LauncherEvent::CreateCell { row, scene_index });
        }
        if col.takes_cells {
            crate::view::launcher_bridge::cell_menu(ui, None, row, scene_index, r);
        }
        return;
    };
    let key = crate::handler::launcher_cells::cell_key_in_row(row, cell.clip_id);
    let fill = if cell.muted { Color { a: cell.color.a * 0.45, ..cell.color } } else { cell.color };
    push_box(ui, r, fill, Color::TRANSPARENT, r);
    let ink = p.ink_for(fill);
    let launch = Rect { w: LAUNCH_W.min(r.w), ..r };
    let queued = col.live.queued.is_some_and(|(id, _)| id == cell.clip_id);
    // ▶: 予約中は点滅 (押しても変化が無いと「押せていない」としか読めない)。
    let glyph_color = if queued && view.blink { p.meter_green } else { ink };
    ui.label_at_clipped(("mixer_launcher_play", track_id, scene_index), "▶", launch, FONT, glyph_color);
    let label = Rect { x: launch.x + launch.w, w: (r.w - launch.w - 2.0).max(0.0), ..r };
    ui.label_at_clipped(("mixer_launcher_name", track_id, scene_index), &cell.name, label, FONT, ink);
    if col.live.playback.playing_clip_id() == Some(cell.clip_id) {
        let ring = p.adapt_on(fill, p.meter_green);
        ui.push_rect(RectCommand { rect: r, fill: Color::TRANSPARENT, border: ring, border_width: 2.0, radius: [3.0; 4], clip_rect: Some(r) });
        if let Some(t) = col.live.progress {
            push_progress(app, ui, r, fill, t, r);
        }
    }
    if app.cur.selection.selected_launcher_cells.contains(&key) {
        ui.push_rect(RectCommand { rect: r, fill: Color::TRANSPARENT, border: p.accent, border_width: 2.0, radius: [3.0; 4], clip_rect: None });
    }
    // 入力: ▶ = 撃つ (離すまで握る)、本体 = 選ぶ / ドラッグで運ぶ、本体のダブルクリック = エディタを開く、
    // 右クリック = ランチャー帯と同じメニュー。
    press_launch(ui, wid.child(b"play"), launch, view.handle, HeldTarget::Cell(key));
    let body = Rect { x: launch.x + launch.w, w: (r.w - launch.w).max(0.0), ..r };
    // 境目のつかみ代の上で押したなら、ドラッグを始めない (始まった後は掴んだまま続ける)。
    let pointer = ui.pointer();
    let on_handle = pointer.primary_just_pressed && pointer.pos.is_some_and(|(x, y)| view.handle.contains(x, y));
    if !ui.has_open_popups()
        && !on_handle
        && let Some(d) = ui.take_drag_in_rect(("mixer_launcher_cell_drag", track_id, scene_index), body)
    {
        ui.widget_state::<CellDrag>(drag_wid()).active = Some((key, row, scene_index, d));
    }
    if !ui.has_open_popups() && ui.take_double_click_in_rect(body).is_some() {
        send(ui, LauncherEvent::OpenCellEditor(key));
    }
    crate::view::launcher_bridge::cell_menu(ui, Some(key), row, scene_index, r);
}

/// このフレームに掴んでいるセル (掴んだセル, その行, その列, ドラッグ)。行き先は全部の列を描いた後で決める
/// ([`finish_cell_drag`] — 列の位置はストリップの横スクロールの外で分かる)。
#[derive(Default)]
struct CellDrag {
    active: Option<(crate::event_launcher::LauncherCellKey, LauncherRow, usize, daw_ui_core::DragInfo)>,
}

fn drag_wid() -> WidgetId {
    WidgetId::ROOT.child(b"mixer_launcher_cell_drag_state")
}

/// ドラッグをクリックと分ける移動量 (px、ランチャー帯の `CELL_DRAG_SLOP_PX` と同じ)。
const DRAG_SLOP: f32 = 4.0;

/// 掴んでいるセルの行き先を決める: 動かさずに離した = 選ぶ、動かして離した = 運ぶ (ランチャー帯と同じ修飾:
/// 素で移動 / Ctrl でリンク複製 / Ctrl+Shift で独立複製)。運んでいる間は行き先に枠を出す。
/// `origin_x` = 1 本目のストリップの左端 (横スクロール込み)、`track_ids` = 並べているストリップの順。
#[allow(clippy::too_many_arguments)]
pub fn finish_cell_drag(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View,
    grid: Rect,
    origin_x: f32,
    pitch: f32,
    strip_w: f32,
    track_ids: &[u32],
) {
    let Some((from, row, scene_index, d)) = ui.widget_state::<CellDrag>(drag_wid()).active.take() else {
        return;
    };
    let released = d.kind == daw_ui_core::DragKind::Released;
    if d.delta.0.hypot(d.delta.1) < DRAG_SLOP {
        if released {
            let m = d.start_modifiers;
            send(ui, LauncherEvent::SelectCell { cell: from, modifier: SelectModifier::from_modifiers(m.shift, m.ctrl) });
            send(ui, LauncherEvent::FocusCell { row, scene_index });
        }
        return;
    }
    let (x, y) = d.current;
    if !grid.contains(x, y) || pitch <= 0.0 {
        return;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let col = ((x - origin_x) / pitch).floor().max(0.0) as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let to_scene_index = view.first_row + ((y - grid.y) / CELL_H).floor().max(0.0) as usize;
    let Some(&to_track) = track_ids.get(col) else {
        return;
    };
    if !released {
        #[allow(clippy::cast_precision_loss)]
        let ghost = Rect {
            x: origin_x + col as f32 * pitch,
            y: grid.y + (to_scene_index - view.first_row) as f32 * CELL_H,
            w: strip_w,
            h: CELL_H,
        };
        ui.push_rect(RectCommand {
            rect: ghost,
            fill: Color::TRANSPARENT,
            border: app.theme.core.accent,
            border_width: 2.0,
            radius: [3.0; 4],
            clip_rect: Some(grid),
        });
        return;
    }
    let m = d.start_modifiers;
    let mode = match (m.ctrl, m.shift) {
        (true, true) => crate::event_launcher::LauncherDropMode::CopyIndependent,
        (true, false) => crate::event_launcher::LauncherDropMode::CopyLinked,
        _ => crate::event_launcher::LauncherDropMode::Move,
    };
    let moves = vec![crate::event_launcher::LauncherCellMove { from, to_row: LauncherRow::Track(to_track), to_scene_index }];
    send(ui, LauncherEvent::MoveCells { moves, mode });
}

/// 常設の帯 1 本: いま鳴っているクリップの名前と進み、右端に ■ (行を止める)。帯のクリックで格子の開閉。
fn draw_band(app: &AppData, ui: &mut Ui<'_, AppData>, col: &ColView, track_id: u32, slot: Rect, clip: Rect) {
    let p = &app.theme.core;
    let r = Rect { x: slot.x, y: slot.y + 1.0, w: slot.w, h: slot.h - 2.0 };
    let playing = col.live.playback.playing_clip_id().and_then(|id| col.cells.values().find(|c| c.clip_id == id));
    let stop = Rect { x: r.x + r.w - LAUNCH_W, w: LAUNCH_W, ..r };
    let body = Rect { w: (r.w - LAUNCH_W).max(0.0), ..r };
    match playing {
        Some(c) => {
            push_box(ui, body, c.color, Color::TRANSPARENT, clip);
            let ink = p.ink_for(c.color);
            let text = Rect { x: body.x + 4.0, w: (body.w - 4.0).max(0.0), ..body };
            ui.label_at_clipped(("mixer_launcher_band", track_id), &c.name, text, FONT, ink);
            if let Some(t) = col.live.progress {
                push_progress(app, ui, body, c.color, t, clip);
            }
        }
        None => push_box(ui, body, p.header, p.border, clip),
    }
    // ■: ランチャーが握っている行だけ (アレンジ主導の行を止めると、鳴っていたアレンジまで黙る)。
    if col.live.playback.is_launcher() {
        ui.label_at_clipped(("mixer_launcher_stop", track_id), "■", stop, FONT, p.text);
        let inside = !ui.has_open_popups() && ui.pointer().pos.is_some_and(|(x, y)| stop.contains(x, y) && clip.contains(x, y));
        if ui.primary_click(WidgetId::ROOT.child((b"mixer_launcher_stop", track_id)), inside).clicked {
            let immediate = ui.pointer().modifiers.alt;
            send(ui, LauncherEvent::StopRow { row: LauncherRow::Track(track_id), immediate });
        }
    }
    let inside = !ui.has_open_popups() && ui.pointer().pos.is_some_and(|(x, y)| body.contains(x, y) && clip.contains(x, y));
    if ui.primary_click(WidgetId::ROOT.child((b"mixer_launcher_band", track_id)), inside).clicked {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.cur.view.mixer_launcher_open = !app.cur.view.mixer_launcher_open));
    }
}

/// 格子の上のホイール = 行 (シーン) のスクロール。ストリップの横スクロールより先に呼ぶ (先に取らないと横へ流れる)。
/// 縦に動かせないとき (シーンが格子に収まっている) はホイールを取らない (ストリップの横スクロールへ渡す)。
pub fn take_wheel(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View, grid: Rect) {
    let max_first = max_first_row(view.scenes.len(), view.rows);
    if grid.h <= 0.0 || max_first == 0 {
        return;
    }
    let (_, dy) = ui.take_scroll_in_rect(grid);
    if dy == 0.0 {
        return;
    }
    #[allow(clippy::cast_possible_truncation)]
    let step = (dy / CELL_H).round().abs().max(1.0) as usize;
    let first = if dy > 0.0 { view.first_row.saturating_sub(step) } else { (view.first_row + step).min(max_first) };
    if first != app.cur.view.mixer_launcher_scroll {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.view.mixer_launcher_scroll = first));
    }
}

/// 右端のシーンの列 (横スクロールしない): 格子の行ごとに ▶ + 名前、帯の段に ■ (全部止める)。
pub fn draw_scene_column(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View, rect: Rect) {
    let p = &app.theme.core;
    ui.push_rect(RectCommand { rect, fill: p.panel, border: Color::TRANSPARENT, border_width: 0.0, radius: [0.0; 4], clip_rect: None });
    let grid_h = grid_height(app);
    if grid_h > 0.0 {
        for (i, scene) in view.scenes.iter().enumerate().skip(view.first_row).take(view.rows) {
            #[allow(clippy::cast_precision_loss)]
            let y = rect.y + (i - view.first_row) as f32 * CELL_H;
            let r = Rect { x: rect.x + 2.0, y: y + 1.0, w: rect.w - 4.0, h: CELL_H - 2.0 };
            push_box(ui, r, scene.color, Color::TRANSPARENT, rect);
            let ink = p.ink_for(scene.color);
            let launch = Rect { w: LAUNCH_W, ..r };
            ui.label_at_clipped(("mixer_launcher_scene_play", scene.id), "▶", launch, FONT, ink);
            let label = Rect { x: launch.x + launch.w, w: (r.w - launch.w).max(0.0), ..r };
            ui.label_at_clipped(("mixer_launcher_scene_name", scene.id), &scene.name, label, FONT, ink);
            press_launch(
                ui,
                WidgetId::ROOT.child((b"mixer_launcher_scene", scene.id)),
                launch,
                view.handle,
                HeldTarget::Scene(scene.id),
            );
            // 名前の上の右クリック = ランチャー帯の列見出しと同じメニュー (名前を変更 / 色 / 複製 / 取り込む / 削除)。
            crate::view::launcher_bridge::scene_menu(app, ui, scene.id, r, crate::state::RenameSurface::Mixer);
        }
    }
    let band = Rect { x: rect.x + 2.0, y: rect.y + grid_h + 1.0, w: rect.w - 4.0, h: BAND_H - 2.0 };
    push_box(ui, band, p.header, p.border, rect);
    ui.label_at_clipped("mixer_launcher_stop_all", "■ 全停止", Rect { x: band.x + 6.0, ..band }, FONT, p.text);
    let inside = !ui.has_open_popups() && ui.pointer().pos.is_some_and(|(x, y)| band.contains(x, y));
    if ui.primary_click(WidgetId::ROOT.child(b"mixer_launcher_stop_all"), inside).clicked {
        let immediate = ui.pointer().modifiers.alt;
        send(ui, LauncherEvent::StopAllRows { immediate });
    }
}

/// 格子の境目の `resize_handle` の id。
const BOUNDARY_ID: &str = "mixer_launcher_boundary";

/// Mixer を描かないフレームに root が呼ぶ: 格子の境目を掴んだまま Mixer が閉じても、離しを見て掴みを終える
/// (呼ばないと掴みが残り、次に Mixer を開いたとき押していないのに境目が付いてくる)。
pub fn forget_boundary_drag(ui: &mut Ui<'_, AppData>) {
    let _ = ui.resize_handle(BOUNDARY_ID, Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }, Orientation::Vertical);
}

/// 格子と常設の帯の境目のドラッグ (Q6)。格子の高さを 1 行単位で変え、伸ばしたぶんだけ Mixer の段の高さの記憶を
/// 縮めて段の上端を動かさない (= フェーダーが縮む)。`pane` = Mixer の面、`column_h` = 右カラムの高さ (段の高さの
/// 割合の分母)。
pub fn drag_boundary(app: &AppData, ui: &mut Ui<'_, AppData>, pane: Rect, column_h: f32) {
    let handle = boundary_rect(app, pane);
    // 格子が閉じていても (幅 0 の rect で) 呼ぶ — 掴んだまま格子が閉じても、離しを見て掴みを終える。
    let Some(d) = ui.resize_handle(BOUNDARY_ID, handle, Orientation::Vertical) else {
        return;
    };
    if handle.w <= 0.0 || column_h <= 0.0 {
        return;
    }
    let boundary = d.handle_origin.1 + HANDLE_H * 0.5;
    let room = (pane.h - BAND_H - MIN_STRIP_ROOM - crate::view::mixer_strips::extra_head_height_without_launcher(app)).max(CELL_H);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max_rows = ((room / CELL_H).floor() as u32).clamp(1, MAX_ROWS);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rows = (((boundary - pane.y) / CELL_H).round().max(1.0) as u32).min(max_rows);
    let now = app.ui_prefs.mixer_launcher_rows.clamp(1, MAX_ROWS);
    let released = d.released;
    if rows == now && !released {
        return;
    }
    #[allow(clippy::cast_precision_loss)]
    let delta_frac = (rows as f32 - now as f32) * CELL_H / column_h;
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.ui_prefs.mixer_launcher_rows = rows;
        let p = app.cur.view.panels;
        app.cur.view.panels = common::model::PanelLayout { mixer_frac: p.mixer_frac - delta_frac, ..p }.sanitized();
        if released {
            app.persist_app_config();
        }
    }));
}

/// Launchpad の受け持ち範囲 (枠)。`origin_x` = 1 本目のストリップの左端 (横スクロール込み)、`n_tracks` = 並べている
/// ストリップの数 (Launchpad の列と同じ並び)。
#[allow(clippy::too_many_arguments)]
pub fn draw_rings(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View,
    grid: Rect,
    origin_x: f32,
    pitch: f32,
    strip_w: f32,
    n_tracks: usize,
) {
    if grid.h <= 0.0 {
        return;
    }
    for lp in &app.midi.launchpads {
        let ring = lp.ring.clamped(n_tracks, view.scenes.len());
        let tracks = n_tracks.saturating_sub(ring.track).min(crate::surface::launchpad::SIZE);
        let scenes = view.scenes.len().saturating_sub(ring.scene).min(crate::surface::launchpad::SIZE);
        if tracks == 0 || scenes == 0 {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        let rect = Rect {
            x: origin_x + ring.track as f32 * pitch - 1.0,
            y: grid.y + (ring.scene as f32 - view.first_row as f32) * CELL_H,
            w: (tracks as f32 - 1.0) * pitch + strip_w + 2.0,
            h: scenes as f32 * CELL_H,
        };
        ui.push_rect(RectCommand {
            rect,
            fill: Color::TRANSPARENT,
            border: app.theme.core.accent,
            border_width: RING_W,
            radius: [3.0; 4],
            clip_rect: Some(grid),
        });
    }
}

/// 枠が動いたフレームだけ、**動いた枠** が見えるまで格子の行とストリップの横をスクロールする (Q7「画面も追う」)。
/// `scroll_id` = ストリップの横スクロールの id。ストリップを描く前に呼ぶ。
#[allow(clippy::too_many_arguments)]
pub fn follow_ring(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View,
    scroll_id: &str,
    viewport_w: f32,
    pitch: f32,
    n_tracks: usize,
) {
    #[derive(Default)]
    struct Seen(u64);
    let generation = app.midi.ring_reveal_gen;
    let seen = ui.widget_state::<Seen>(WidgetId::ROOT.child(b"mixer_launcher_ring_follow"));
    if seen.0 == generation {
        return;
    }
    seen.0 = generation;
    if app.midi.launchpads.is_empty() {
        return;
    }
    let ring = app.midi.ring_reveal.clamped(n_tracks, view.scenes.len());
    let size = crate::surface::launchpad::SIZE;
    // 縦 (格子の行)。
    let first = if ring.scene < view.first_row {
        ring.scene
    } else if ring.scene + size.min(view.scenes.len()) > view.first_row + view.rows {
        (ring.scene + size).saturating_sub(view.rows).min(ring.scene)
    } else {
        view.first_row
    };
    if first != app.cur.view.mixer_launcher_scroll {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.view.mixer_launcher_scroll = first));
    }
    // 横 (ストリップ)。
    let (off_x, off_y) = ui.scroll_offset(scroll_id);
    #[allow(clippy::cast_precision_loss)]
    let (x0, x1) = (ring.track as f32 * pitch, (ring.track + size).min(n_tracks) as f32 * pitch);
    let next = if x0 < off_x {
        x0
    } else if x1 > off_x + viewport_w {
        (x1 - viewport_w).min(x0)
    } else {
        off_x
    };
    if (next - off_x).abs() > 0.5 {
        ui.set_scroll_offset(scroll_id, (next.max(0.0), off_y));
    }
}
