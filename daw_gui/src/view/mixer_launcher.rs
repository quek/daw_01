//! Mixer の格子 (Bitwig の Mix ビューの Clip Launcher、`docs/plan_midi_devices_launchpad.md` Q2-Q7)。
//!
//! ストリップの上に積む。縦の列 = トラック (ストリップと同じ列) とオートメーションレーン、横の行 = シーン:
//!
//! ```text
//! | ▶ セル | ▶ レーン | ▶ セル | … | ▶ レーン | ▶ シーン |   ← 格子 (開いているときだけ。多いシーンは格子の中で縦スクロール)
//! |═══════════════════════════════════════════════|   ← 境目 (ドラッグで格子とフェーダーの高さを分け合う)
//! | ■ ▶| | ■ ▶| | ■ ▶| | … | ■ ▶| | 全部の ■ ▶| |   ← ボタンの段 (止める / アレンジへ返す。格子と一緒に開閉する)
//! | 鳴っている名前 | … |        | …  |     |        |   ← 常設の帯 (クリックで格子とボタンの段の開閉)
//! | strip | (空き) | strip | …    | (空き)              (ここから下が既存のストリップ)
//! ```
//!
//! - 列の並び (トラックの右隣にアレンジで開いているレーン、マスターのレーンはシーンの列の左隣で横スクロール
//!   しない) は `view::mixer_columns` の 1 本 (r.md #164)。セルのビューはランチャー帯と同じ組み立て
//!   (`launcher::build::track_cell_view` / `lane_cell_view`)。
//!
//! - 開閉は EQ / Comp の帯と同じ規則 (`docs/plan_channel_strip.md` §4): 開いた格子とボタンの段の高さぶん Mixer の段を
//!   上へ伸ばす (`view::right_column` が [`fold_height`] を足す)。閉じると常設の帯だけが残る。フェーダーの位置と長さは開閉で変わらない。
//! - 境目のドラッグは **Mixer の段の上端を動かさず**、格子とフェーダーで高さを分け合う: 格子が伸びたぶんだけ
//!   Mixer の段の高さの記憶 (`PanelLayout::mixer_frac`) を縮めて、上へ足す量の増加を打ち消す。
//! - 操作はランチャー帯と同じ `LauncherEvent` を出す (同じセル / 同じ選択 / 同じ編集面)。
//! - 右端のシーンの列は横スクロールしない。

use std::collections::HashMap;

use daw_ui_core::{Edit, Orientation, Ui, WidgetId};
use daw_ui_renderer::{Color, Rect, RectCommand};

use crate::app::{AppData, AppEvent};
use crate::event_launcher::{LauncherCellKey, LauncherEvent, LauncherPane, LauncherRow};
use crate::handler::launcher::LauncherRowLive;
use crate::state::{LauncherFocus, RenameTarget};
use crate::view::mixer_columns::{MixerColumn, MixerColumns, STRIP_GAP, STRIP_WIDTH};
use crate::view::{mouse_hold, push_event};
use crate::widgets::arrangement::ArrangementStyle;
use crate::widgets::arrangement::launcher::build::{CellShares, group_columns, lane_cell_view, track_cell_view};
use crate::widgets::arrangement::launcher::cell_face::{CellBody, CellDraw, CellFace, INLINE_NAME_FONT as FONT, draw_filled_cell, draw_take_cell, queued_for_cell};
use crate::widgets::arrangement::launcher::parts::{self, CellTouch};
use crate::widgets::arrangement::launcher::reveal::rename_to_reveal;
use crate::widgets::arrangement::launcher::scene_head::scene_views;
use crate::widgets::arrangement::launcher::{GroupColumns, LauncherCellView, LauncherSceneView, MAX_SCROLL_SCENES, QueuedView};
use crate::widgets::select_modifier::SelectModifier;

/// 格子 1 行 (シーン 1 つ) の高さ (px)。
pub const CELL_H: f32 = 20.0;
/// 常設の帯の高さ (px)。
pub const BAND_H: f32 = 20.0;
/// 右端のシーンの列の幅 (px、ストリップ 1 本と同じ)。
pub const SCENE_COL_W: f32 = 80.0;
/// 格子の下の、止める ■ と返す ▶| の段の、開いているときの高さ (px)。いまの高さは [`buttons_height`]。
pub const BUTTON_ROW_H: f32 = 20.0;
/// 2 つのボタンの間 (px)。
const BUTTON_GAP: f32 = 2.0;
/// 境目のつかみ代の高さ (px)。
const HANDLE_H: f32 = 6.0;
/// 格子の行数の既定 (Launchpad の 8×8 と同じ) と上限。
pub const DEFAULT_ROWS: u32 = 8;
pub const MAX_ROWS: u32 = 64;
/// 格子を伸ばしても、ストリップ (フェーダー) に必ず残す高さ (px)。
const MIN_STRIP_ROOM: f32 = 220.0;
/// 受け持ち枠の線の太さ (px)。
const RING_W: f32 = 2.0;

/// 開いている格子の高さ (閉じていれば 0)。
#[must_use]
pub fn grid_height(app: &AppData) -> f32 {
    if app.cur.view.look.mixer_launcher_open {
        #[allow(clippy::cast_precision_loss)]
        let rows = app.ui_prefs.mixer_launcher_rows.clamp(1, MAX_ROWS) as f32;
        rows * CELL_H
    } else {
        0.0
    }
}

/// ボタンの段の高さ (格子を閉じていれば 0 — 段ごと無くなり、押せる所も残らない)。
#[must_use]
pub fn buttons_height(app: &AppData) -> f32 {
    if app.cur.view.look.mixer_launcher_open { BUTTON_ROW_H } else { 0.0 }
}

/// 格子と一緒に開閉する高さ (格子 + ボタンの段)。Mixer の段を上へ伸ばす量 (`mixer_strips::extra_head_height`)。
#[must_use]
pub fn fold_height(app: &AppData) -> f32 {
    grid_height(app) + buttons_height(app)
}

/// ストリップの上に積む高さ (格子 + ボタンの段 + 常設の帯)。
#[must_use]
pub fn head_height(app: &AppData) -> f32 {
    fold_height(app) + BAND_H
}

/// 1 フレーム分の見え方。
pub struct View<'a> {
    pub(super) scenes: Vec<LauncherSceneView>,
    pub(super) cols: HashMap<LauncherRow, ColView>,
    /// 格子の最初に見えているシーンの位置。
    pub(super) first_row: usize,
    /// 描く行数 (段が格子より低いときは、一部でも見えている行まで)。
    pub(super) rows: usize,
    /// `rows` のうち、段の中に丸ごと見えている行数。
    visible_rows: usize,
    blink: bool,
    /// セルの中身 (音声の時間の軸) を解くテンポ。
    tempo_map: common::audio_render::TempoMap<'a>,
    /// 共有セルの印 (名前の左の `⇌` / 連動ハイライト)・曲線の太さ・選択の枠。アレンジ / ランチャー帯と同じトークン。
    pub(super) style: ArrangementStyle,
    /// 選択と同じ枠を描くキーボードの焦点 (`AppData::launcher_focus_ring`。空セルの上だけ描く)。
    focus: Option<LauncherFocus>,
    /// 境目のつかみ代 ([`boundary_rect`])。セルの ▶ / ドラッグはここで press を取らない (後勝ちの press の
    /// 取り合いで、セルを撃つのと境目のドラッグが両方始まらないように)。
    pub handle: Rect,
}

/// 格子とボタンの段の境目のつかみ代 (格子が閉じていれば幅 0)。`pane` = Mixer の面。
#[must_use]
pub fn boundary_rect(app: &AppData, pane: Rect) -> Rect {
    let grid_h = grid_height(app);
    if grid_h <= 0.0 {
        return Rect { x: pane.x, y: pane.y, w: 0.0, h: 0.0 };
    }
    Rect { x: pane.x, y: pane.y + grid_h - HANDLE_H * 0.5, w: pane.w, h: HANDLE_H }
}

pub(super) struct ColView {
    /// シーン id → セル (ランチャー帯と同じビュー)。
    cells: HashMap<u32, LauncherCellView>,
    live: LauncherRowLive,
    /// 自分のセルを持てる行か (純粋なグループトラックは持たない、`row_accepts_cells`)。
    pub(super) takes_cells: bool,
    /// ランチャーが握れる行か (テンポ / 拍子のレーンは握れない)。止める ■ を出す条件で、純粋なグループにも出る。
    launchable: bool,
    /// 録音待機のトラックか (空セルの記号が ● になる)。
    armed: bool,
    /// 純粋なグループなら、まとめセルの縞。自分のセルは (残っていても) 出さない。
    group: Option<GroupColumns>,
    /// 録音中の場所。
    takes: crate::widgets::arrangement::launcher::TakeViews,
    /// 実効的に無効なトラックの列か (列を丸ごと沈める)。
    disabled: bool,
}

/// 縦スクロールの下限 (最初に見える行の最大)。最後のシーンの下にも空きの行が続き (そこにセルを作ると、その行までの
/// シーンが生える)、届く範囲はランチャー帯の横スクロールと同じ。
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn max_first_row(scenes: usize, rows: usize) -> usize {
    (scenes + 1).max(MAX_SCROLL_SCENES as usize).saturating_sub(rows)
}

/// `columns` = 並べている列 (トラック / レーン / マスターのレーン)、`pane_h` = Mixer の段の、格子が見える高さ (横スクロールバーを除く)。
#[must_use]
pub fn build<'a>(app: &'a AppData, columns: &MixerColumns, pane_h: f32) -> View<'a> {
    let scenes = scene_views(app);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rows = (app.ui_prefs.mixer_launcher_rows.clamp(1, MAX_ROWS) as usize).min((pane_h / CELL_H).ceil().max(1.0) as usize);
    // 段が格子より低いときは、丸ごと見えている行だけを数える (数えないと、隠れた行までスクロールできない)。
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let visible_rows = ((pane_h / CELL_H).max(1.0) as usize).min(rows);
    let first_row = app.cur.view.look.mixer_launcher_scroll.min(max_first_row(scenes.len(), visible_rows));
    // 組むセルは毎フレーム描くものだけ: 開いていれば見えている行、閉じていれば帯に出す鳴っているセル。
    let shown: Vec<u32> = if app.cur.view.look.mixer_launcher_open {
        scenes.iter().skip(first_row).take(rows).map(|s| s.id).collect()
    } else {
        Vec::new()
    };
    // 共有マーク (`⇌`) / 連動ハイライトの表 (ランチャー帯と同じ数え方。参照数は編集世代ごとのキャッシュ)。
    let refcounts = app.content_refcounts();
    let active_groups = crate::widgets::arrangement::view_build::active_share_groups(app, &refcounts);
    let ctx = ColCtx {
        app,
        shown: &shown,
        disabled: &app.disabled_track_ids(),
        shares: CellShares { refcounts: &refcounts, active_groups: &active_groups },
    };
    let cols = columns.rows().filter_map(|row| Some((row, col_view(&ctx, row)?))).collect();
    let blink = app.launcher_blink();
    let style = ArrangementStyle::from_theme(&app.theme);
    let focus = app.launcher_focus_ring();
    let tempo_map = app.cell_wave_tempo();
    View { scenes, cols, first_row, rows, visible_rows, blink, tempo_map, style, focus, handle: Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 } }
}

/// [`col_view`] が列ごとに引く、1 フレームに 1 度だけ組むもの。
struct ColCtx<'a> {
    app: &'a AppData,
    /// 見えている行のシーン id (格子が閉じていれば空)。
    shown: &'a [u32],
    /// 実効的に無効なトラック (セルを灰色にする)。
    disabled: &'a std::collections::HashSet<u32>,
    shares: CellShares<'a>,
}

/// 列 1 本 (トラック / レーン) のビュー。組むセルは毎フレーム描くものだけ — 見えている行のセルと、
/// 常設の帯に名前を出す鳴っているセル。
fn col_view(ctx: &ColCtx<'_>, row: LauncherRow) -> Option<ColView> {
    let app = ctx.app;
    let song = app.cur.song_doc.song();
    let keep = |scene_id: u32, clip_id: u32, playing: Option<u32>| {
        ctx.shown.contains(&scene_id) || playing == Some(clip_id)
    };
    let (live, cells, launchable, armed, group) = match row {
        LauncherRow::Track(id) => {
            let t = song.track_by_id(id)?;
            let group = song.track_is_pure_group(id).then(|| group_columns(app, id, ctx.disabled));
            let live = if group.is_some() {
                app.group_row_live(id)
            } else {
                app.launcher_row_live(id, 0, t.launcher, |cid| {
                    t.session_clip_by_id(cid).map(|sc| (sc.clip.length_beats, sc.launch.looping))
                })
            };
            let playing = live.playback.playing_clip_id();
            let enabled = !ctx.disabled.contains(&id);
            let rgb = crate::view::track_color::effective_track_color(&app.ui_prefs.track_color_rules, t);
            let cells = t
                .session_clips
                .iter()
                .filter(|_| group.is_none())
                .filter(|sc| keep(sc.scene_id, sc.clip.id, playing))
                .map(|sc| (sc.scene_id, track_cell_view(app, rgb, sc, enabled, ctx.shares)))
                .collect();
            (live, cells, true, t.armed, group)
        }
        LauncherRow::Lane(k) => {
            let lane = song.automation_lane_by_key(k.track, k.lane)?;
            let live = app.launcher_row_live(k.track, k.lane, lane.launcher, |cid| {
                lane.session_clips.iter().find(|sc| sc.clip.id == cid).map(|sc| (sc.clip.length_beats, sc.launch.looping))
            });
            let playing = live.playback.playing_clip_id();
            let cells = lane
                .session_clips
                .iter()
                .filter(|sc| keep(sc.scene_id, sc.clip.id, playing))
                .map(|sc| (sc.scene_id, lane_cell_view(app, lane, sc, ctx.shares)))
                .collect();
            (live, cells, lane.target.accepts_launcher_cells(), false, None)
        }
    };
    let takes_cells = crate::handler::launcher_cells::row_accepts_cells(song, row);
    let disabled = ctx.disabled.contains(&row.track_id());
    let takes = match row {
        LauncherRow::Track(id) => app.cell_take_views(id),
        LauncherRow::Lane(_) => Default::default(),
    };
    Some(ColView { cells, live, takes_cells, launchable, armed, group, takes, disabled })
}

pub(super) fn send(ui: &mut Ui<'_, AppData>, ev: LauncherEvent) {
    push_event(ui, AppEvent::Launcher(ev));
}

/// ボタンや空セルの press: このフレームに `rect` の上で押したか (`avoid` = 境目のつかみ代の上では取らない)。
/// 離したときでなく押した瞬間に効かせる (ランチャー帯と同じ)。
pub(super) fn pressed(ui: &mut Ui<'_, AppData>, id: WidgetId, rect: Rect, avoid: Rect) -> bool {
    let pointer = ui.pointer();
    let inside = pointer.pos.is_some_and(|(x, y)| rect.contains(x, y) && !avoid.contains(x, y));
    let hit = pointer.primary_just_pressed && inside && !ui.has_open_popups();
    if hit {
        ui.claim_press(id);
    }
    hit
}

/// `rect` に乗っているか (popup の下・ドラッグの通り道・境目のつかみ代の上は光らない = 押せる場所だけ光る)。
pub(super) fn hovered(ui: &Ui<'_, AppData>, rect: Rect, avoid: Rect) -> bool {
    !ui.has_open_popups() && ui.hover_pos().is_some_and(|(x, y)| rect.contains(x, y) && !avoid.contains(x, y))
}

/// `rect` のうち、境目のつかみ代 `handle` より上の部分 (境目のダブルクリックで最後の行のセルを作らない / 開かない)。
fn above(rect: Rect, handle: Rect) -> Rect {
    if handle.h <= 0.0 || handle.y >= rect.y + rect.h || handle.y + handle.h <= rect.y {
        return rect;
    }
    Rect { h: (handle.y - rect.y).max(0.0), ..rect }
}

/// `id` の記号を押したままか。
pub(super) fn holding(ui: &Ui<'_, AppData>, id: WidgetId) -> bool {
    ui.pointer().primary_pressed && ui.press_owner() == Some(id)
}

/// ▶ の press。押したら `launch` を撃って、離しを預ける (`view::mouse_hold`)。
pub(super) fn press_launch(app: &AppData, ui: &mut Ui<'_, AppData>, id: WidgetId, rect: Rect, avoid: Rect, launch: LauncherEvent) {
    if !pressed(ui, id, rect, avoid) {
        return;
    }
    let press = app.held_press(std::slice::from_ref(&launch));
    send(ui, launch);
    mouse_hold::hold(ui, press);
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

/// セルの名前。共有 (linked) セルはランチャー帯と同じく名前の左に `⇌` (`share_group_link_glyph`)。
fn cell_label<'a>(view: &View<'_>, cell: &'a LauncherCellView) -> std::borrow::Cow<'a, str> {
    if cell.linked {
        format!("{}{}", view.style.share_group_link_glyph, cell.name).into()
    } else {
        (*cell.name).into()
    }
}

/// 選択の枠 (と、空セルに居るキーボードの焦点の枠 — 焦点と選択は 1 つ)。ランチャー帯のセルと同じ 2 重リング
/// (`selection_ring_rects`)。
fn push_selection_ring(ui: &mut Ui<'_, AppData>, view: &View<'_>, r: Rect) {
    for rect in crate::widgets::arrangement::draw::selection_ring_rects(r, &view.style, 3.0, None) {
        ui.push_rect(rect);
    }
}

/// `r` の中で縦中央になる 1 行ぶんの矩形 (`label_at_clipped` は矩形の左上から描く)。
fn text_row(r: Rect) -> Rect {
    let h = (FONT * 1.2).min(r.h);
    Rect { y: r.y + (r.h - h) * 0.5, h, ..r }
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

/// 列 1 本 (トラック / レーンの格子 + 常設の帯)。トラックとそのレーンの列はストリップの横スクロールの中から
/// ストリップと同じ `x` で、マスターのレーンの列は [`draw_master_lanes`] から呼ぶ。
/// `col.x` = 画面の左端、`top` = 格子の上端、`clip` = 格子と帯の見えている範囲 (シーンの列を除く)。
pub fn draw_column(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, columns: &MixerColumns, col: MixerColumn, top: f32, clip: Rect) {
    let Some(cv) = view.cols.get(&col.row) else {
        return;
    };
    let (x, w, row) = (col.x, col.w, col.row);
    let grid_h = grid_height(app);
    if grid_h > 0.0 {
        // シーンが足りない行は空きの行 (ランチャー帯の空きプレースホルダ列と同じ — セルを作ると
        // handler が `Song::ensure_scene_at` でシーンを生やす)。
        for i in view.first_row..view.first_row + view.rows {
            #[allow(clippy::cast_precision_loss)]
            let y = top + (i - view.first_row) as f32 * CELL_H;
            let scene_id = view.scenes.get(i).map_or(0, |s| s.id);
            draw_cell(app, ui, view, columns, (row, cv), scene_id, i, Rect { x, y, w, h: CELL_H }, clip);
        }
    }
    let buttons_h = buttons_height(app);
    if buttons_h > 0.0 {
        draw_row_buttons(ui, view, cv, row, Rect { x, y: top + grid_h, w, h: buttons_h }, clip);
    }
    draw_band(app, ui, view, cv, row, Rect { x, y: top + fold_height(app), w, h: BAND_H }, clip);
    if cv.disabled {
        // ストリップと同じ暗幕と斜線 (操作はそのまま効く)。
        crate::view::mixer_strips::push_disabled_shade(app, ui, Rect { x, y: top, w, h: head_height(app) });
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_cell(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    columns: &MixerColumns,
    (row, col): (LauncherRow, &ColView),
    scene_id: u32,
    scene_index: usize,
    slot: Rect,
    clip: Rect,
) {
    let p = &app.theme.core;
    let r = Rect { x: slot.x + 1.0, y: slot.y + 1.0, w: slot.w - 2.0, h: slot.h - 2.0 };
    // 部品の id は表示位置で作る (空きの行はシーンの id が無い = 0 で重なる)。
    let wid = WidgetId::ROOT.child((b"mixer_launcher_cell", row, scene_index));
    // 記号 (▶ / ■ / ●) の押せる範囲と、その右の本体。帯のセルと同じ分け方。
    let launch = parts::launch_hit_rect(r, &view.style);
    let body = Rect { x: launch.x + launch.w, w: (r.w - launch.w).max(0.0), ..r };
    let play_id = wid.child(b"play");
    let touch = CellTouch {
        launch_hover: hovered(ui, launch, view.handle),
        body_hover: hovered(ui, body, view.handle),
        held: holding(ui, play_id),
    };
    let face = CellFace {
        app,
        tempo_map: &view.tempo_map,
        style: &view.style,
        grid: clip,
        ground: p.window_bg,
        blink: view.blink,
        body: CellBody::BehindName,
    };
    let Some(cell) = col.cells.get(&scene_id).filter(|_| scene_id != 0) else {
        ui.push_rect(RectCommand { rect: slot, fill: p.window_bg, border: Color::TRANSPARENT, border_width: 0.0, radius: [0.0; 4], clip_rect: None });
        let stripes = col.group.as_ref().and_then(|g| g.get(&scene_id)).is_some_and(|c| !c.stripes.is_empty());
        if let Some(take) = col.takes.get(&scene_index).copied().filter(|_| !stripes) {
            ui.heavy(("mixer_launcher_take", row, scene_index), |hctx| draw_take_cell(hctx, &face, r, take, touch));
        } else if let Some(group) = &col.group {
            let column = group.get(&scene_id);
            let name = view.scenes.get(scene_index).map_or("", |s| &*s.name);
            let name_w = ui.measure_text(name, FONT);
            let mut ink = None;
            ui.heavy(("mixer_launcher_group", row, scene_index), |hctx| {
                ink = parts::push_group_cell(hctx, &view.style, r, p.window_bg, column, touch, name_w);
            });
            if let Some(ink) = ink {
                let label = Rect { w: (body.w - 2.0).max(0.0), ..body };
                ui.label_at_clipped(("mixer_launcher_name", row, scene_index), name, text_row(label), FONT, ink);
            }
        } else if col.launchable {
            ui.heavy(("mixer_launcher_empty", row, scene_index), |hctx| {
                parts::push_empty_cell(hctx, &view.style, r, p.window_bg, col.armed, touch);
            });
        }
        // 焦点が居れば選択と同じ枠。
        if view.focus == Some(LauncherFocus { row, scene_index }) {
            push_selection_ring(ui, view, r);
        }
        empty_cell_input(app, ui, view, (row, col), (play_id, wid), (scene_id, scene_index), [r, launch, body]);
        return;
    };
    let key = crate::handler::launcher_cells::cell_key_in_row(row, cell.clip_id);
    let playing = col.live.playback.playing_clip_id() == Some(cell.clip_id);
    let queued = col.live.queued.map(|(clip_id, remaining_beats)| QueuedView { clip_id, remaining_beats });
    let draw = CellDraw {
        rect: r,
        clip: match key {
            LauncherCellKey::Track(k) => Some(k),
            LauncherCellKey::Lane(_) => None,
        },
        touch,
        playing,
        progress: if playing { col.live.progress } else { None },
        queued: queued_for_cell(queued, cell.clip_id, playing),
        selected: app.cur.selection.selected_launcher_cells.contains(&key),
    };
    ui.push_rect(RectCommand { rect: slot, fill: p.window_bg, border: Color::TRANSPARENT, border_width: 0.0, radius: [0.0; 4], clip_rect: None });
    ui.heavy(("mixer_launcher_cell", row, scene_index), |hctx| draw_filled_cell(hctx, &face, draw, cell));
    // 入力: ▶ = 撃つ (離すまで握る)、本体 = 選ぶ / ドラッグで運ぶ、本体のダブルクリック = エディタを開く、
    // 右クリック = ランチャー帯と同じメニュー。
    let immediate = ui.pointer().modifiers.alt;
    let play = LauncherEvent::PressSlot { row, scene_index, immediate };
    press_launch(app, ui, play_id, launch, view.handle, play);
    crate::view::mixer_cell_drag::press(app, ui, view, columns, (row, scene_index, cell.clip_id), body);
    if !ui.has_open_popups() && ui.take_double_click_in_rect(above(body, view.handle)).is_some() {
        send(ui, LauncherEvent::OpenCellEditor(key));
    }
    crate::view::launcher_bridge::cell_menu(app, ui, Some(key), row, scene_index, r, crate::state::RenameSurface::Mixer);
}

/// 空セルとまとめセルの入力。記号 = 録音待機なら録り、ほかは行を止める (まとめセルは子孫を一斉に撃つ)、本体 = 位置を選ぶ (ダブルクリックで作る)。どちらも押した瞬間に、押した時点の
/// 修飾で (掴む実体が無いので drag と区別しない。子のセルがあるまとめセルの本体だけは掴める)。ランチャーが握れない行には何もしない。`[r, launch, body]` = セル・記号の押せる範囲・その右。
fn empty_cell_input(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    (row, col): (LauncherRow, &ColView),
    (play_id, body_id): (WidgetId, WidgetId),
    (scene_id, scene_index): (u32, usize),
    [r, launch, body]: [Rect; 3],
) {
    if !col.launchable {
        return;
    }
    let m = ui.pointer().modifiers;
    if let (Some(_), LauncherRow::Track(group)) = (&col.group, row) {
        let play = crate::view::launcher_bridge::launch_group_event(group, scene_id, scene_index, m.alt);
        press_launch(app, ui, play_id, launch, view.handle, play);
    } else {
        press_launch(app, ui, play_id, launch, view.handle, LauncherEvent::PressSlot { row, scene_index, immediate: m.alt });
    }
    // まとめセルは、受け持つセルがあれば掴める (動かさずに離せば位置を選ぶ)。
    if col.group.as_ref().and_then(|g| g.get(&scene_id)).is_some_and(|c| !c.stripes.is_empty()) {
        crate::view::mixer_cell_drag::press_group(app, ui, view, (row, scene_index, scene_id), body);
    } else if pressed(ui, body_id, body, view.handle) {
        let modifier = SelectModifier::from_modifiers(m.shift, m.ctrl);
        send(ui, LauncherEvent::SelectSlot { row, scene_index, modifier, pane: LauncherPane::Mixer });
    }
    if !col.takes_cells || col.takes.contains_key(&scene_index) {
        return;
    }
    if !ui.has_open_popups() && ui.take_double_click_in_rect(above(body, view.handle)).is_some() {
        send(ui, LauncherEvent::CreateCell { row, scene_index });
    }
    crate::view::launcher_bridge::cell_menu(app, ui, None, row, scene_index, r, crate::state::RenameSurface::Mixer);
}

/// 格子の在り処 (`view::mixer_cell_drag` / [`draw_rings`] が列の画面 x を解くのに使う)。
#[derive(Clone, Copy)]
pub struct GridPlace {
    /// 横スクロールの格子 (トラックとそのレーンの列) の見えている範囲。
    pub grid: Rect,
    /// 1 本目のストリップの左端の画面 x (横スクロール込み)。
    pub origin_x: f32,
    /// マスターのレーンの列の格子 (固定域の見えている範囲。列が無ければ幅 0)。
    pub master: Rect,
    /// 固定域の中身の左端の画面 x (固定域の横スクロール込み)。
    pub master_origin_x: f32,
}

impl GridPlace {
    /// 画面の点 `(x, y)` にある列 (画面 x に直したもの) と、その列を切る格子。
    fn column_at(self, columns: &MixerColumns, x: f32, y: f32) -> Option<(MixerColumn, Rect)> {
        if self.grid.contains(x, y) {
            let c = columns.scrolled_at(x - self.origin_x)?;
            return Some((MixerColumn { x: self.origin_x + c.x, ..c }, self.grid));
        }
        if self.master.contains(x, y) {
            let c = columns.master_at(x - self.master_origin_x)?;
            return Some((MixerColumn { x: self.master_origin_x + c.x, ..c }, self.master));
        }
        None
    }

    /// 行 (列) `row` の、上から `scene_index` 番目のセルの升目と、それを切る格子 (スクロールで隠れていても返す)。
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn rect_of(self, view: &View<'_>, columns: &MixerColumns, row: LauncherRow, scene_index: usize) -> Option<(Rect, Rect)> {
        let at = |cols: &[MixerColumn]| cols.iter().find(|c| c.row == row).copied();
        let (col, origin, clip) = match at(&columns.scrolled) {
            Some(c) => (c, self.origin_x, self.grid),
            None => (at(&columns.master)?, self.master_origin_x, self.master),
        };
        let y = clip.y + (scene_index as f32 - view.first_row as f32) * CELL_H;
        Some((Rect { x: origin + col.x, y, w: col.w, h: CELL_H }, clip))
    }

    /// 最後の列の右に作る `n` 本目のトラックの、上から `scene_index` 番目のセルの升目と、それを切る格子。
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn new_track_rect(self, view: &View<'_>, columns: &MixerColumns, n: usize, scene_index: usize) -> (Rect, Rect) {
        let x = self.origin_x + columns.gap_line_x(columns.track_count()) + STRIP_GAP * 0.5 + n as f32 * (STRIP_WIDTH + STRIP_GAP);
        let y = self.grid.y + (scene_index as f32 - view.first_row as f32) * CELL_H;
        (Rect { x, y, w: STRIP_WIDTH, h: CELL_H }, self.grid)
    }

    /// 画面の点 `(x, y)` にあるセルの位置 (セルの間に隙間は無い)。
    pub(super) fn slot_at(self, view: &View<'_>, columns: &MixerColumns, x: f32, y: f32) -> Option<LauncherFocus> {
        let (col, _) = self.column_at(columns, x, y)?;
        Some(LauncherFocus { row: col.row, scene_index: self.scene_at(view, y) })
    }

    /// 格子の `y` にある行のシーンの位置 (まだ無いシーンも含む)。
    pub(super) fn scene_at(self, view: &View<'_>, y: f32) -> usize {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let line = ((y - self.grid.y) / CELL_H).floor().max(0.0) as usize;
        view.first_row + line
    }
}

/// ポインタの下の列とセルを `AppData` へ移す (貼り付け先・`Ctrl+A`・矢印・`S`・同じ中身の強調が読む)。`whole` =
/// 縦を Mixer の全体に広げた [`GridPlace`] (ストリップの上も列に数える)。
pub fn mirror_pointer(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, columns: &MixerColumns, place: GridPlace, whole: GridPlace) {
    let pos = ui.hover_pos();
    // 境目のつかみ代の上はセルでない (押しても境目が取る)。popup の下も同じ。
    let on_cell = pos.filter(|&(x, y)| !ui.has_open_popups() && !view.handle.contains(x, y));
    // ランチャーが握れない行 (テンポ / 拍子のレーン) にセルは無い。
    let slot = on_cell
        .and_then(|(x, y)| place.slot_at(view, columns, x, y))
        .filter(|s| view.cols.get(&s.row).is_some_and(|c| c.launchable));
    crate::view::launcher_bridge::mirror_hover(app, ui, LauncherPane::Mixer, slot);
    let column = pos
        .and_then(|(x, y)| whole.column_at(columns, x, y))
        .map(|(c, _)| c.row.track_id())
        .filter(|id| *id != common::model::MASTER_TRACK_ID);
    if app.cur.peph.mixer_hovered_column != column {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.peph.mixer_hovered_column = column));
    }
}

/// ボタンの段の 1 列分: ■ (行を止める) と ▶| (アレンジへ返す) を半分ずつ。段はシーンと一緒にスクロールせず、格子と
/// 一緒に開閉する。ランチャーが握れない行には出さない。■ はアレンジの行でも効く (止めればアレンジのクリップが黙る)。
fn draw_row_buttons(ui: &mut Ui<'_, AppData>, view: &View<'_>, col: &ColView, row: LauncherRow, slot: Rect, clip: Rect) {
    if !col.launchable {
        return;
    }
    let queued = |id: u32| view.blink && col.live.queued.is_some_and(|(q, _)| q == id);
    let look = ButtonsLook {
        stop_blink: queued(common::audio_bridge::LAUNCHER_QUEUED_STOP),
        return_lit: col.live.playback.is_launcher(),
        return_blink: queued(common::audio_bridge::LAUNCHER_QUEUED_ARRANGER),
    };
    let immediate = ui.pointer().modifiers.alt;
    let events = [LauncherEvent::StopRow { row, immediate }, LauncherEvent::RowToArranger { row }];
    draw_button_pair(ui, view, WidgetId::ROOT.child((b"mixer_launcher_row_buttons", row)), slot, clip, look, events);
}

/// [`draw_button_pair`] の光り方。
#[derive(Clone, Copy, Default)]
struct ButtonsLook {
    stop_blink: bool,
    return_lit: bool,
    return_blink: bool,
}

/// ■ と ▶| を `slot` に半分ずつ並べ、押した瞬間に `[止める, 返す]` を送る。境目のつかみ代の上では取らない。
fn draw_button_pair(
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    id: WidgetId,
    slot: Rect,
    clip: Rect,
    look: ButtonsLook,
    [stop, back]: [LauncherEvent; 2],
) {
    let p = ui.palette();
    let r = Rect { y: slot.y + 1.0, h: slot.h - 2.0, ..slot };
    let w = ((r.w - BUTTON_GAP) * 0.5).max(0.0);
    let left = Rect { w, ..r };
    let right = Rect { x: r.x + r.w - w, w, ..r };
    for (i, (r, event)) in [(left, stop), (right, back)].into_iter().enumerate() {
        let hit = r.intersect(clip);
        let over = hovered(ui, hit, view.handle);
        let bg = if over { p.control } else { p.header };
        push_box(ui, r, bg, p.border, clip);
        ui.heavy((id, i), |hctx| {
            hctx.with_clip_rect(clip, |hctx| {
                if i == 0 {
                    parts::push_stop_button(hctx, r, bg, over, look.stop_blink);
                } else {
                    parts::push_return_button(hctx, &view.style, r, bg, over, look.return_lit, look.return_blink);
                }
            });
        });
        if pressed(ui, id.child(i), hit, view.handle) {
            send(ui, event);
        }
    }
}

/// 常設の帯 1 本: いま鳴っているクリップの名前と進み。クリックで格子とボタンの段の開閉。
fn draw_band(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, col: &ColView, row: LauncherRow, slot: Rect, clip: Rect) {
    let p = &app.theme.core;
    let r = Rect { x: slot.x, y: slot.y + 1.0, w: slot.w, h: slot.h - 2.0 };
    let playing = col.live.playback.playing_clip_id().and_then(|id| col.cells.values().find(|c| c.clip_id == id));
    match playing {
        Some(c) => {
            push_box(ui, r, c.color, Color::TRANSPARENT, clip);
            if let Some(t) = col.live.progress {
                push_progress(app, ui, r, c.color, t, clip);
            }
            // 名前は進み具合の上に、格子のセルの名前と同じ色で。
            let ink = parts::strong_ink(p, c.color);
            let text = Rect { x: r.x + 4.0, w: (r.w - 4.0).max(0.0), ..r };
            ui.label_at_clipped(("mixer_launcher_band", row), &cell_label(view, c), text_row(text), FONT, ink);
        }
        None => push_box(ui, r, p.header, p.border, clip),
    }
    let inside = !ui.has_open_popups() && ui.pointer().pos.is_some_and(|(x, y)| r.contains(x, y) && clip.contains(x, y));
    if ui.primary_click(WidgetId::ROOT.child((b"mixer_launcher_band", row)), inside).clicked {
        *ui.widget_state(band_toggle_id()) = BandToggle::Toggled;
        crate::view::push_event(ui, crate::app::AppEvent::Launcher(LauncherEvent::ToggleMixerGrid));
    }
}

/// 帯で開閉した直後の、同じ場所のもう 1 回のクリック。段の上端が動かないと、開いた格子か、閉じて上がってきたストリップが
/// ポインタの下へ来るので、ダブルクリックの 2 回目がセルやボタンに当たる。
#[derive(Default, PartialEq)]
enum BandToggle {
    #[default]
    None,
    /// 開閉した (次の press を見ている)。
    Toggled,
    /// 2 回目の press を取った (離しを待っている)。
    Taken,
}

fn band_toggle_id() -> WidgetId {
    WidgetId::ROOT.child(b"mixer_launcher_band_toggle")
}

/// 開閉した直後の 2 回目のクリックを、押した時も離した時も Mixer の中の何にも渡さない (帯に当たった 2 回目は帯が受けて、
/// もう一度開閉する)。その間 `true`。`area` = Mixer の面、`fold_h` = 帯より上の高さ。列を描く前に、毎フレーム 1 回だけ呼ぶ。
#[must_use]
pub fn take_band_double_click(ui: &mut Ui<'_, AppData>, area: Rect, fold_h: f32) -> bool {
    let pointer = ui.pointer();
    let mut state = std::mem::take(ui.widget_state::<BandToggle>(band_toggle_id()));
    if state == BandToggle::Toggled && pointer.primary_just_pressed {
        let above = Rect { h: fold_h, ..area };
        let below_y = area.y + fold_h + BAND_H;
        let below = Rect { y: below_y, h: (area.y + area.h - below_y).max(0.0), ..area };
        let second = [above, below].into_iter().any(|r| ui.take_double_click_press_in_rect(r).is_some());
        state = if second { BandToggle::Taken } else { BandToggle::None };
    }
    let taken = state == BandToggle::Taken;
    if taken && (pointer.primary_just_pressed || pointer.primary_just_released) {
        let _ = ui.take_double_click_in_rect(area);
        ui.consume_pointer_click();
    }
    if !(taken && pointer.primary_just_released) {
        *ui.widget_state(band_toggle_id()) = state;
    }
    taken
}

/// 格子の上のホイール: 縦 = 行 (シーン) のスクロール、横 (横ホイール / Shift+ホイール) = 列。ストリップの横スクロールより
/// 先に呼ぶ (先に取らないと縦も横へ流れる)。縦横の大きい方だけを使い (タッチパッドで横に送る間の縦のぶれで行を流さない)、
/// 1 行に満たない縦の量は次へ持ち越す。戻り値 = 列を動かす量 (px、ホイールの向き。呼び手が横スクロールへ足す)。
pub fn take_wheel(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, grid: Rect) -> f32 {
    if grid.h <= 0.0 {
        return 0.0;
    }
    let shift = ui.pointer().modifiers.shift;
    let (dx, dy) = match ui.take_scroll_in_rect(grid) {
        (dx, dy) if dx.abs() > dy.abs() => (dx, 0.0),
        (_, dy) if shift => (dy, 0.0),
        (_, dy) => (0.0, dy),
    };
    #[derive(Default)]
    struct Rest(f32);
    let rest = &mut ui.widget_state::<Rest>(WidgetId::ROOT.child(b"mixer_launcher_wheel_rest")).0;
    if dy != 0.0 {
        // 向きを変えたら、前の向きの残りは捨てる。
        let sum = if *rest * dy < 0.0 { dy } else { *rest + dy };
        *rest = sum % CELL_H;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let step = (sum / CELL_H).abs() as usize;
        let max_first = max_first_row(view.scenes.len(), view.visible_rows);
        let first = if dy > 0.0 { view.first_row.saturating_sub(step) } else { (view.first_row + step).min(max_first) };
        if first != app.cur.view.look.mixer_launcher_scroll {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.view.look.mixer_launcher_scroll = first));
        }
    }
    dx
}

/// 右端の列の、ボタンの段: 全部止める ■ と全部をアレンジへ返す ▶|。`rect` = 段の右端の列の分。
pub(super) fn draw_all_buttons(ui: &mut Ui<'_, AppData>, view: &View<'_>, rect: Rect) {
    let slot = Rect { x: rect.x + 2.0, w: rect.w - 4.0, ..rect };
    let immediate = ui.pointer().modifiers.alt;
    let events = [LauncherEvent::StopAllRows { immediate }, LauncherEvent::AllToArranger];
    let id = WidgetId::ROOT.child(b"mixer_launcher_all_buttons");
    draw_button_pair(ui, view, id, slot, rect, ButtonsLook::default(), events);
    // 記号だけでは列のボタンと見分けにくいので、全部に効くことを吹き出しで言う。
    let half = Rect { w: slot.w * 0.5, ..slot };
    crate::view::hint::show(ui, half, "全部のトラックを止める");
    crate::view::hint::show(ui, Rect { x: slot.x + half.w, ..half }, "全部のトラックをアレンジに戻す");
}

/// 格子の境目の `resize_handle` の id。
const BOUNDARY_ID: &str = "mixer_launcher_boundary";

/// Mixer を描かないフレームに root が呼ぶ: 格子の境目を掴んだまま Mixer が閉じても、離しを見て掴みを終える
/// (呼ばないと掴みが残り、次に Mixer を開いたとき押していないのに境目が付いてくる)。
pub fn forget_boundary_drag(ui: &mut Ui<'_, AppData>) {
    let _ = ui.resize_handle(BOUNDARY_ID, Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }, Orientation::Vertical);
}

/// 境目を掴んだときの行数と段の高さの割合。
#[derive(Clone, Copy)]
struct BoundaryGrab {
    rows: u32,
    frac: f32,
    /// Esc で取り消した。離すまで何もしない。
    cancelled: bool,
}

/// 格子とボタンの段の境目のドラッグ (Q6)。Esc で掴む前に戻る。格子の高さを 1 行単位で変え、伸ばしたぶんだけ Mixer の段の高さの記憶を
/// 縮めて段の上端を動かさない (= フェーダーが縮む。アレンジを畳んでいる間は記憶を変えない)。`pane` = Mixer の面、`column_h` = 右カラムの高さ (段の高さの
/// 割合の分母)。
pub fn drag_boundary(app: &AppData, ui: &mut Ui<'_, AppData>, pane: Rect, column_h: f32) {
    let handle = boundary_rect(app, pane);
    let grabbed_id = WidgetId::ROOT.child(b"mixer_launcher_boundary_grabbed");
    // 格子が閉じていても (幅 0 の rect で) 呼ぶ — 掴んだまま格子が閉じても、離しを見て掴みを終える。
    let Some(d) = ui.resize_handle(BOUNDARY_ID, handle, Orientation::Vertical) else {
        ui.remove_widget_state(grabbed_id);
        return;
    };
    if handle.w <= 0.0 || column_h <= 0.0 {
        return;
    }
    let boundary = d.handle_origin.1 + HANDLE_H * 0.5;
    let room = (pane.h - buttons_height(app) - BAND_H - MIN_STRIP_ROOM - crate::view::mixer_strips::extra_head_height_without_launcher(app)).max(CELL_H);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max_rows = ((room / CELL_H).floor() as u32).clamp(1, MAX_ROWS);
    let now = app.ui_prefs.mixer_launcher_rows.clamp(1, MAX_ROWS);
    // 余地が足りなくても、掴んだときの行数までは戻せる (掴んでいる間に減らした後でも)。
    let frac = app.cur.view.look.panels.mixer_frac;
    let cancel = ui.drag_cancel_requested();
    let grab = ui.widget_state::<Option<BoundaryGrab>>(grabbed_id).get_or_insert(BoundaryGrab { rows: now, frac, cancelled: false });
    let BoundaryGrab { rows: grabbed, frac, cancelled } = *grab;
    grab.cancelled |= cancel;
    if d.released {
        // 次のフレームにもう押し直していることがある。
        ui.remove_widget_state(grabbed_id);
    }
    if cancelled {
        return;
    }
    if cancel {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.ui_prefs.mixer_launcher_rows = grabbed;
            app.cur.view.look.panels.mixer_frac = frac;
        }));
        return;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rows = (((boundary - pane.y) / CELL_H).round().max(1.0) as u32).min(max_rows.max(grabbed));
    let released = d.released;
    if rows == now && !released {
        return;
    }
    #[allow(clippy::cast_precision_loss)]
    let delta_frac = (rows as f32 - now as f32) * CELL_H / column_h;
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.ui_prefs.mixer_launcher_rows = rows;
        let p = app.cur.view.look.panels;
        // アレンジを畳んでいる間は Mixer が残りを全部使い、段の上端は動かない。記憶を縮めると、戻したときにフェーダーが無くなる。
        if !p.arrangement_hidden() {
            app.cur.view.look.panels = common::model::PanelLayout { mixer_frac: p.mixer_frac - delta_frac, ..p }.sanitized();
        }
        if released {
            app.persist_app_config();
        }
    }));
}

/// Launchpad の受け持ち範囲 (枠)。列はトラック単位 (Launchpad の列 = 並べているストリップの順) で、枠の範囲に
/// 挟まったレーンの列は枠の中に入る (端のトラックの右隣のレーンは入らない — `MixerColumns::track_span`)。
pub fn draw_rings(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, columns: &MixerColumns, place: GridPlace) {
    let grid = place.grid;
    if grid.h <= 0.0 {
        return;
    }
    let n_tracks = columns.track_count();
    for lp in &app.midi.launchpads {
        let ring = lp.ring.clamped(n_tracks, view.scenes.len());
        let tracks = n_tracks.saturating_sub(ring.track).min(crate::surface::launchpad::SIZE);
        let scenes = view.scenes.len().min(crate::surface::launchpad::SIZE);
        if tracks == 0 || scenes == 0 {
            continue;
        }
        let Some((x0, x1)) = columns.track_span(ring.track, ring.track + tracks - 1) else {
            continue;
        };
        #[allow(clippy::cast_precision_loss)]
        let rect = Rect {
            x: place.origin_x + x0 - 1.0,
            y: grid.y + (ring.scene as f32 - view.first_row as f32) * CELL_H,
            w: x1 - x0 + 2.0,
            h: scenes as f32 * CELL_H,
        };
        ui.push_rect(RectCommand {
            rect,
            fill: Color::TRANSPARENT,
            border: app.theme.core.accent_line_on(app.theme.core.panel),
            border_width: RING_W,
            radius: [3.0; 4],
            clip_rect: Some(grid),
        });
    }
}

/// 枠が動いたフレームだけ、**動いた枠** が見えるまで格子の行とストリップの横をスクロールする (Q7「画面も追う」)。
/// `scroll_id` = ストリップの横スクロールの id。ストリップを描く前に呼ぶ。
pub fn follow_ring(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    columns: &MixerColumns,
    scroll_id: &str,
    viewport_w: f32,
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
    let n_tracks = columns.track_count();
    let ring = app.midi.ring_reveal.clamped(n_tracks, view.scenes.len());
    let size = crate::surface::launchpad::SIZE;
    // 縦 (格子の行)。
    reveal_rows(app, ui, view, ring.scene, ring.scene + size.min(view.scenes.len()));
    // 横 (ストリップ)。枠の範囲 = 端のトラックのストリップまで ([`draw_rings`] と同じ)。
    let last = (ring.track + size).min(n_tracks).saturating_sub(1);
    if let Some(span) = columns.track_span(ring.track, last) {
        reveal_x(ui, (scroll_id, viewport_w), span);
    }
}

/// 格子の行 `first..last` (シーンの表示位置) が見えるまで縦にスクロールする。
fn reveal_rows(app: &AppData, ui: &mut Ui<'_, AppData>, view: &View<'_>, first: usize, last: usize) {
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let next = daw_ui_core::reveal_offset(view.first_row as f32, view.visible_rows as f32, first as f32, last as f32) as usize;
    if next != app.cur.view.look.mixer_launcher_scroll {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.view.look.mixer_launcher_scroll = next));
    }
}

/// 横スクロール `(id, 窓の幅)` を、中身の x 範囲 `(x0, x1)` が見えるまで動かす (Mixer の横スクロールの追従の 1 本)。
pub(crate) fn reveal_x(ui: &mut Ui<'_, AppData>, (scroll_id, viewport_w): (&str, f32), (x0, x1): (f32, f32)) {
    let (off_x, off_y) = ui.scroll_offset(scroll_id);
    let next = daw_ui_core::reveal_offset(off_x, viewport_w, x0, x1);
    if (next - off_x).abs() > 0.5 {
        ui.set_scroll_offset(scroll_id, (next.max(0.0), off_y));
    }
}

/// 矢印で焦点を動かした直後のフレームだけ (`LauncherUiState::focus_reveal_pending`)、焦点のセルが見えるまで格子の行・
/// ストリップの横・マスターのレーンの固定域の横をスクロールし、追ったら印を下ろす (帯で動かしたときも — 焦点は両面で
/// 1 つ。帯の `launcher::reveal::follow_focus` と同じ規則)。`strips` / `master` = (横スクロールの id, 窓の幅)。
/// ストリップを描く前に呼ぶ。Mixer で改名を始めたシーンの見出し・
/// セル・トラックのストリップも見せる (畳んだグループの配下は列が無いので送らない)。
pub fn follow_focus(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    view: &View<'_>,
    columns: &MixerColumns,
    strips: (&str, f32),
    master: (&str, f32),
) {
    let reveal_column = |ui: &mut Ui<'_, AppData>, row: LauncherRow| {
        let find = |cols: &[MixerColumn]| cols.iter().find(|c| c.row == row).map(|c| (c.x, c.x + c.w));
        if let Some(span) = find(&columns.scrolled) {
            reveal_x(ui, strips, span);
        } else if let Some(span) = find(&columns.master) {
            reveal_x(ui, master, span);
        }
    };
    match rename_to_reveal(app, ui, LauncherPane::Mixer.surface()) {
        Some(RenameTarget::Scene(id)) => {
            if let Some(i) = app.cur.song_doc.song().scene_index(id) {
                reveal_rows(app, ui, view, i, i + 1);
            }
        }
        Some(RenameTarget::Track(id)) => reveal_column(ui, LauncherRow::Track(id)),
        Some(target) => {
            if let Some(at) = target.cell().and_then(|cell| app.launcher_slot_of(cell)) {
                reveal_rows(app, ui, view, at.scene_index, at.scene_index + 1);
                reveal_column(ui, at.row);
            }
        }
        None => {}
    }
    if !app.cur.launcher.focus_reveal_pending[LauncherPane::Mixer as usize] {
        return;
    }
    ui.push_edit(Edit::mutate(|app: &mut AppData| {
        app.cur.launcher.focus_reveal_pending[LauncherPane::Mixer as usize] = false;
    }));
    let Some(focus) = view.focus.filter(|_| grid_height(app) > 0.0) else {
        return;
    };
    reveal_rows(app, ui, view, focus.scene_index, focus.scene_index + 1);
    reveal_column(ui, focus.row);
}
