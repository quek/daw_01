//! クリップ編集面 (Audio Editor / Automation Editor) が共有する見出し・ruler・グリッド。
//! ruler は曲全体の絶対 bar 番号を出し、arrangement と同じ操作で seek / ループ範囲を動かす。セルを開いているときは、そのセルの
//! ホームを置く ([`RulerTarget::Cell`])。

use std::hash::Hash;

use common::snap::SnapConfig;
use common::time::{TimeDisplay, TimeMapping};
use daw_ui_core::{DragKind, Edit, Modifiers, Ui, ViewportState1D, WidgetId};
use daw_ui_renderer::Rect;

use crate::app::AppData;
use crate::event_launcher::LauncherCellKey;
use crate::view::snap;
use crate::widgets::arrangement::ArrangementStyle;
use crate::widgets::ruler_ops::{LoopOwner, RulerAxis, RulerDrag, draw_home_marker, draw_loop_band};
use crate::widgets::time_grid::{BarBeatGridStyle, GridLines, TimeGridExt, TimeRulerStyle};
use crate::widgets::zoom_drag::{ZoomDrag, zoom_drag};

/// クリップ編集面の、横の表示範囲 (拍) と、それが動ける範囲。
#[derive(Clone, Copy)]
pub(crate) struct ZoomView {
    /// いま映している範囲の左端と長さ。
    pub start: f64,
    pub len: f64,
    /// 映せる範囲 (クリップの窓) の左端と長さ。
    pub origin: f64,
    pub total: f64,
    /// 寄れる限界の表示幅 ([`AppData::clip_editor_min_view_len`])。
    pub min_len: f64,
}

impl ZoomView {
    /// 長さを `len` にし、窓の中で `frac` (0..1) にある所に拍 `anchor` が来るように置く。戻り値は新しい `(start, len)`。
    fn place(self, len: f64, anchor: f64, frac: f64) -> (f64, f64) {
        let len = len.clamp(self.min_len.min(self.total), self.total);
        let end = self.origin + (self.total - len).max(0.0);
        ((anchor - frac * len).clamp(self.origin, end), len)
    }

    /// Ctrl+wheel: `frac` (ポインタの位置) にある拍を保ったまま、長さを `exp(sy·0.005)` 分の 1 にする。
    pub(crate) fn wheel(self, sy: f32, frac: f64) -> (f64, f64) {
        self.place(self.len / f64::from((sy * 0.005).exp()), self.start + frac * self.len, frac)
    }

    /// ホイールボタンのドラッグ (`widgets::zoom_drag`): `press` の中で引いた範囲を `plot` (表示範囲の描画幅) いっぱいに映す。
    /// 離したフレームだけ新しい `(start, len)` を返す。
    pub(crate) fn drag(self, ui: &mut Ui<'_, AppData>, id: &'static str, press: Rect, plot: Rect) -> Option<(f64, f64)> {
        let ZoomDrag::Done(area) = zoom_drag::<()>(ui, id, press, plot, |_| None) else { return None };
        let (x0, x1) = area.x?;
        let beat = |px: f32| self.start + f64::from((px - plot.x) / plot.w.max(1.0)) * self.len;
        Some(self.place(beat(x1) - beat(x0), (beat(x0) + beat(x1)) * 0.5, 0.5))
    }
}

/// ruler が映す範囲。`start_song` は左端の song 拍。
#[derive(Clone, Copy)]
pub(crate) struct RulerView {
    pub start_song: f64,
    pub len_beats: f64,
    /// 範囲の左右に、同じ縮尺のまま続けて描く余白 (px)。余白を押しても、指す拍は範囲の端まで。
    pub pad: f32,
}

/// ruler の操作が何に効くか。
#[derive(Clone, Copy)]
pub(crate) enum RulerTarget {
    /// 曲の再生位置とループ範囲。
    Song,
    /// 開いているセルのホーム。`window` = セルのループ (この ruler の拍)。
    Cell { cell: LauncherCellKey, window: (f64, f64) },
}

/// `view` を映す `rect` を、余白 ([`RulerView::pad`]) まで広げたもの。
fn widened(rect: Rect, view: RulerView) -> (Rect, RulerView) {
    let pad = view.pad;
    let beats = f64::from(pad / rect.w.max(1.0)) * view.len_beats;
    (
        Rect { x: rect.x - pad, w: rect.w + pad * 2.0, ..rect },
        RulerView { start_song: view.start_song - beats, len_beats: view.len_beats + beats * 2.0, pad: 0.0 },
    )
}

/// 描画 + 操作 (アレンジ / ピアノロールと同じ [`RulerDrag`])。`snap` = グリッドへの寄せ方。
pub(crate) fn draw(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    id: impl Hash + Copy,
    rect: Rect,
    view: RulerView,
    snap: SnapConfig,
    target: RulerTarget,
) {
    if rect.w <= 0.0 || view.len_beats <= 0.0 {
        return;
    }
    let p = &app.theme.core;
    let (outer, shown) = widened(rect, view);
    let (mapping, viewport) = mapping_and_viewport(app, shown);
    // 右の余白に、欠けた字だけが覗かないようにする。
    let style = TimeRulerStyle { min_label_room_px: view.pad * 2.0, ..TimeRulerStyle::from_palette(p) };
    ui.time_ruler(("clip_ruler", id), outer, mapping, viewport, style);

    let axis = RulerAxis {
        rect: outer,
        start_beat: shown.start_song,
        len_beats: shown.len_beats,
        snap,
        reach: Some((view.start_song, view.start_song + view.len_beats)),
    };
    // ループ範囲とセルのホームは、引いている間は予告。
    let preview = operate(app, ui, id, &axis, target);
    let (band, home) = match target {
        RulerTarget::Song => {
            (preview.loop_range.or_else(|| app.cur.transport.loop_region.range()), app.cur.transport.home_beat)
        }
        RulerTarget::Cell { cell, window } => {
            (None, preview.cell_home.or_else(|| Some(window.0 + app.cell_home_phase(cell)?)))
        }
    };
    let style = ArrangementStyle::from_theme(&app.theme);
    ui.heavy(("clip_ruler_marks", id), |hctx| {
        if let Some(range) = band {
            draw_loop_band(hctx, &axis, range, style.loop_band, style.loop_handle, style.loop_handle_w);
        }
        // r.md #121: ホーム印 (Space が再生を始める位置)。
        if let Some(home) = home {
            draw_home_marker(hctx, &axis, home, style.playhead_color);
        }
    });
}

/// 引いている途中の予告 (この ruler の拍)。
#[derive(Default)]
struct Preview {
    loop_range: Option<(f64, f64)>,
    cell_home: Option<f64>,
}

/// ポインタの操作。
fn operate(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    id: impl Hash + Copy,
    axis: &RulerAxis,
    target: RulerTarget,
) -> Preview {
    let wid = WidgetId::ROOT.child(("clip_ruler_state", id));
    // 速いクリックは、押すのと離すのが同じフレームに届く。
    let up = ui.pointer().primary_just_released;
    // 浮かぶ窓の上では位置が無い。その間は動かさない。
    let px = ui.pointer().pos.map(|(x, _)| x);
    let drag = ui.take_drag_in_rect(("clip_ruler_drag", id), axis.rect);
    let escaped = ui.drag_cancel_requested();
    let state: &mut RulerDrag = ui.widget_state(wid);
    let mut preview = Preview::default();
    let seek = match drag.filter(|_| !escaped) {
        None => state.cancel(escaped),
        Some(drag) => {
            let released = drag.kind == DragKind::Released || up;
            let seek = if drag.kind == DragKind::Started {
                press(app, state, axis, target, drag.anchor.0, drag.start_modifiers)
            } else {
                px.and_then(|px| state.follow(axis, px, drag.modifiers.alt, released))
            };
            preview.loop_range = state.loop_range(axis);
            if let RulerTarget::Cell { window, .. } = target {
                preview.cell_home = state.mark(axis, window);
            }
            if released {
                *state = RulerDrag::default();
                commit(ui, &preview, target);
            }
            seek
        }
    };
    if let Some(beat) = seek {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.seek_playhead_to(beat)));
    }
    preview
}

/// ruler の `px` を押した。戻り値は曲の再生位置を置く拍。
fn press(
    app: &AppData,
    drag: &mut RulerDrag,
    axis: &RulerAxis,
    target: RulerTarget,
    px: f32,
    held: Modifiers,
) -> Option<f64> {
    let transport = &app.cur.transport;
    match target {
        RulerTarget::Song => {
            drag.press(axis, LoopOwner::Song, transport.loop_region.range(), transport.playhead_beat, px, held)
        }
        // ここに映るのはセルのループの中だけなので、ループ範囲 (`Shift`) は引けない。
        RulerTarget::Cell { .. } => {
            if !held.shift {
                drag.press_mark(px, held);
            }
            None
        }
    }
}

/// 離した: 予告していた範囲とホームを確定する。
fn commit(ui: &mut Ui<'_, AppData>, preview: &Preview, target: RulerTarget) {
    if let Some(range) = preview.loop_range {
        let event = LoopOwner::Song.commit_event(range);
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
    }
    if let (RulerTarget::Cell { cell, window }, Some(beat)) = (target, preview.cell_home) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.place_cell_home(cell, beat - window.0)));
    }
}

/// `view` を ruler とグリッドの座標に写す (2 つは必ず同じ範囲を指す)。
fn mapping_and_viewport(app: &AppData, view: RulerView) -> (TimeMapping, ViewportState1D) {
    let song = app.cur.song_doc.song();
    let mapping = TimeMapping {
        sample_rate: f64::from(app.ipc.sample_rate.max(1)),
        tempo_bpm: f64::from(song.bpm.max(1.0)),
        time_sig: (song.time_sig.0.max(1), song.time_sig.1.max(1)),
        display: TimeDisplay::BarBeat,
    };
    let spb = mapping.samples_per_beat();
    (mapping, ViewportState1D::new(view.start_song * spb, view.len_beats.max(1e-6) * spb))
}

/// 編集面の左右の余白。
pub(crate) const PAD: f32 = 12.0;
/// 見出しの行の高さ。直下が ruler。
pub(crate) const HEADER_H: f32 = snap::EDITOR_BAR_H;
pub(crate) const RULER_H: f32 = 20.0;

/// 面 `area` の上端の行に、左からスナップの ON / OFF・グリッド間隔 (ピアノロールの帯と同じ所)・見出し (`subject` = 何を
/// 開いているか、長さ)、右端に「閉じる」を出す。
/// 閉じるを押したら `true`。長い名前はその手前で省略し、スナップの欄は入らない幅なら出さない。
pub(crate) fn draw_header(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    id: &'static str,
    area: Rect,
    subject: &str,
    len_beats: f64,
) -> bool {
    // ボタンは見出しの行の内側に収める。はみ出すと直後の ruler に塗り潰され、その帯の click が
    // 「ボタン + ruler の seek」の二重発火になる。
    const CLOSE_W: f32 = 60.0;
    let close = Rect { x: area.x + area.w - PAD - CLOSE_W, y: area.y + 2.0, w: CLOSE_W, h: HEADER_H - 4.0 };
    let (gap, h) = (snap::EDITOR_BAR_PAD, snap::EDITOR_BAR_BUTTON_H);
    let toggle = Rect { x: area.x + gap, y: area.y + (HEADER_H - h) * 0.5, w: snap::EDITOR_TOGGLE_W, h };
    let unit = Rect { x: toggle.x + toggle.w + gap, w: snap::EDITOR_UNIT_W, ..toggle };
    let fits = unit.x + unit.w + gap <= close.x;
    if fits {
        snap::draw_editor_toggle(app, ui, toggle);
        snap::draw_editor_unit(app, ui, unit);
    }
    // 端数があるときだけ小数を出す (16.00 → 16)。
    let len = format!("{len_beats:.2}");
    let len = len.trim_end_matches('0').trim_end_matches('.');
    let color = ui.palette().text;
    let x = if fits { unit.x + unit.w + PAD } else { area.x + PAD };
    ui.label_at_clipped(
        (id, "title"),
        &format!("{subject}  ({len} 拍)"),
        Rect { x, y: area.y + 6.0, w: (close.x - 8.0 - x).max(1.0), h: 14.0 * 1.2 },
        14.0,
        color,
    );
    ui.button_at_clicked((id, "close"), "閉じる", close)
}

/// 編集面の地と小節 / 拍のグリッド (ruler と同じ範囲)。`snap` = この面の操作が掛けるスナップ (細分線を決める)。
pub(crate) fn draw_grid(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    id: &'static str,
    body: Rect,
    view: RulerView,
    snap: SnapConfig,
    style: &ArrangementStyle,
) {
    let (body, view) = widened(body, view);
    ui.panel((id, "bg"), body, style.automation_lane_bg, 0.0);
    let (mapping, viewport) = mapping_and_viewport(app, view);
    #[allow(clippy::cast_possible_truncation)]
    let zoom = (f64::from(body.w) / view.len_beats.max(1e-6)) as f32;
    let p = &app.theme.core;
    let lines = GridLines::from_snap(
        &snap,
        zoom,
        crate::view::snap::subgrid_interval_beats(snap, zoom),
        style.sub_line,
        style.sub_line_width_px,
    );
    let grid_style = BarBeatGridStyle {
        bar_color: style.bar_line,
        beat_color: style.beat_line,
        bar_line_width: style.bar_line_width_px,
        beat_line_width: style.beat_line_width_px,
        ..BarBeatGridStyle::from_palette(p)
    };
    ui.bar_beat_grid((id, "grid"), body, mapping, viewport, grid_style, lines);
}
