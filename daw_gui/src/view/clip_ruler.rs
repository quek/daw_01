//! クリップ編集面 (Audio Editor / Automation Editor) が共有する見出し・ruler・グリッド。
//! ruler は曲全体の絶対 bar 番号を出し、arrangement と同じ操作で seek / ループ範囲を動かす。

use std::hash::Hash;

use common::snap::SnapConfig;
use common::time::{TimeDisplay, TimeMapping};
use daw_ui_core::{DragKind, Edit, Ui, ViewportState1D};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::widgets::arrangement::ArrangementStyle;
use crate::widgets::ruler_ops::draw_home_marker;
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

/// `view` を映す `rect` を、余白 ([`RulerView::pad`]) まで広げたもの。
fn widened(rect: Rect, view: RulerView) -> (Rect, RulerView) {
    let pad = view.pad;
    let beats = f64::from(pad / rect.w.max(1.0)) * view.len_beats;
    (
        Rect { x: rect.x - pad, w: rect.w + pad * 2.0, ..rect },
        RulerView { start_song: view.start_song - beats, len_beats: view.len_beats + beats * 2.0, pad: 0.0 },
    )
}

/// 描画 + 操作 (plain drag = 連続 seek / Shift+drag = release でループ範囲)。
/// `interactive = false` なら表示だけ (セルは song の時間軸に居ないので seek の意味が無い)。
pub(crate) fn draw(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    id: impl Hash + Copy,
    rect: Rect,
    view: RulerView,
    interactive: bool,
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
    if !interactive {
        return;
    }

    // ----- 既存 loop region overlay (ruler 上に半透明バンド) -----
    // arrangement view と同色の cyan、 view 範囲との交差のみ描画。
    if let Some((lstart, lend)) = app.cur.transport.loop_region.range() {
        let RulerView { start_song, len_beats, .. } = shown;
        let visible_start = lstart.max(start_song);
        let visible_end = lend.min(start_song + len_beats);
        if visible_end > visible_start {
            #[allow(clippy::cast_possible_truncation)]
            let nstart = ((visible_start - start_song) / len_beats) as f32;
            #[allow(clippy::cast_possible_truncation)]
            let nend = ((visible_end - start_song) / len_beats) as f32;
            ui.push_rect(daw_ui_renderer::RectCommand {
                rect: Rect {
                    x: outer.x + nstart * outer.w,
                    y: outer.y,
                    w: ((nend - nstart) * outer.w).max(1.0),
                    h: outer.h,
                },
                fill: p.loop_band.with_alpha(0.18),
                border: p.loop_band.with_alpha(0.55),
                border_width: 1.0,
                radius: [0.0; 4],
                clip_rect: Some(outer),
            });
        }
    }

    // r.md #121: ホーム印 (Space が再生を始める位置)。アレンジ / ピアノロールと同じ ▽ を、ループの帯より手前に。
    // セルは song の時間軸に居ないので、上の `interactive` で返している。
    if let Some(home) = app.cur.transport.home_beat {
        ui.heavy(("clip_ruler_home", id), |hctx| {
            draw_home_marker(hctx, home, shown.start_song, shown.len_beats, outer, app.theme.daw.playhead);
        });
    }

    // ----- 操作 (arrangement と同じ操作感) -----
    let Some(drag) = ui.take_drag_in_rect(("clip_ruler_drag", id), outer) else {
        return;
    };
    let to_song_beat = |x_px: f32| -> f64 {
        let local_x = (x_px - rect.x).clamp(0.0, rect.w);
        (view.start_song + f64::from(local_x / rect.w) * view.len_beats).max(0.0)
    };
    let cur_beat = to_song_beat(drag.current.0);
    if drag.start_modifiers.shift {
        // Shift+drag: release frame に commit。
        if drag.kind == DragKind::Released {
            let anchor_beat = to_song_beat(drag.anchor.0);
            let (start, end) =
                if anchor_beat <= cur_beat { (anchor_beat, cur_beat) } else { (cur_beat, anchor_beat) };
            if (end - start).abs() > 1e-6 {
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::SetLoopRange { start, end });
                }));
            }
        }
    } else if drag.kind != DragKind::Released {
        // 素 drag / 単発 click: Started + Continuing で連続 seek。
        // seek_playhead_to は「停止で戻るホーム」も更新する。
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.seek_playhead_to(cur_beat);
        }));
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
pub(crate) const HEADER_H: f32 = 24.0;
pub(crate) const RULER_H: f32 = 20.0;

/// 面 `area` の上端の行に、見出し (`subject` = 何を開いているか、長さ) と右端の「閉じる」を出す。
/// 閉じるを押したら `true`。長い名前はボタンの手前で省略する。
pub(crate) fn draw_header(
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
    // 端数があるときだけ小数を出す (16.00 → 16)。
    let len = format!("{len_beats:.2}");
    let len = len.trim_end_matches('0').trim_end_matches('.');
    let color = ui.palette().text;
    let x = area.x + PAD;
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
