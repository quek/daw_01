//! Automation Editor — オートメーションクリップの編集面。
//!
//! Audio Editor と同じくエディタの段のクリップのタブで Piano Roll を置き換える。セッションのセルは曲の
//! 時間軸に位置を持たずレーンに描けないので、これがセルの点に触る唯一の場所になる。
//! アレンジのクリップも同じ面で開ける (名前帯のダブルクリック)。
//!
//! 操作はレーンと同じ: ダブルクリック = 点の追加 / ドラッグ = 移動 / 点のダブルクリック =
//! 数値入力 / Alt+クリック = 削除 / Alt+線のドラッグ = 曲げる / Alt+線のダブルクリック =
//! 直線に戻す / 右クリック = カーブの形。点の編集はレーンと同じ AppEvent を出す。
//!
//! 座標は **クリップの窓ローカル拍** (窓の左端 = 0)。点の編集イベントが受ける座標と同じ。
//! 線の形・当たり判定・点と線のドラッグは、レーンと同じ `curve` / `point_drag` を通す。

use std::borrow::Cow;
use std::sync::Arc;

use common::model::{AutomationClipKey, AutomationPoint, AutomationPointKey, AutomationTarget, same_span};
use common::snap::{CLICK_SLOP_PX, SnapConfig};
use daw_ui_core::{Edit, Ui, WidgetId};
use daw_ui_platform::Modifiers;
use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect, RectCommand};

use crate::app::{AppData, AppEvent, MoveAutomationPointEntry};
use crate::state::param_texts::TextSite;
use crate::view::{automation_point_menu, automation_value_input};
use crate::view::clip_ruler::{self, RulerView, HEADER_H, PAD, RULER_H};
use crate::view::{snap, track_color};
use crate::widgets::arrangement::curve::{self, LinePlot, SegmentBend};
use crate::widgets::arrangement::point_drag::{self, DraggedPoint, PointDrag};
use crate::widgets::arrangement::ArrangementStyle;

/// 値域の上下の余白。上端 / 下端の点の丸が切れず、掴める。
const PLOT_V_PAD: f32 = 10.0;
/// 表示の拍の範囲の左右に、ruler と面を続けて描く余白。端の拍の点の丸が切れない。
const PLOT_H_PAD: f32 = 6.0;
/// 点の右クリックメニューの id。点ごとに開かず 1 枚にする (当たりが重なる点で同時に開かない)。
pub const POINT_MENU_ID: &str = "automation_editor_point_menu";

/// 面の配置。テストが画面座標を出すのにも使う。
#[derive(Clone, Copy, Debug)]
pub struct EditorLayout {
    /// 表示の拍の範囲 (描くのは、左右へ [`PLOT_H_PAD`] ずつ広い)。
    pub ruler: Rect,
    /// ドラッグ / ダブルクリックを受ける領域。
    pub body: Rect,
    /// 値域 (上端 = norm 1、下端 = norm 0) と、表示の拍の範囲 (ruler と同じ幅)。`body` の内側。
    pub plot: Rect,
}

impl EditorLayout {
    #[must_use]
    pub fn new(area: Rect) -> Self {
        let w = (area.w - PAD * 2.0).max(0.0);
        let body_y = area.y + HEADER_H + RULER_H;
        let body = Rect {
            x: area.x + PAD - PLOT_H_PAD,
            y: body_y,
            w: w + PLOT_H_PAD * 2.0,
            h: (area.h - HEADER_H - RULER_H - PAD).max(0.0),
        };
        let ruler = Rect { x: area.x + PAD, y: area.y + HEADER_H, w, h: RULER_H };
        Self {
            ruler,
            body,
            plot: Rect {
                x: ruler.x,
                y: body.y + PLOT_V_PAD,
                w: ruler.w,
                h: (body.h - PLOT_V_PAD * 2.0).max(2.0),
            },
        }
    }
}

/// 1 フレーム分の解決済みの入力。
struct Frame<'a> {
    key: AutomationClipKey,
    layout: EditorLayout,
    /// 窓の左端の song 拍 (セルは契約上 0)。スナップはレーンと同じく song 拍で掛ける。
    clip_start: f64,
    clip_len: f64,
    is_cell: bool,
    view_start: f64,
    view_len: f64,
    /// ズームで寄れる限界の表示幅 (拍、アレンジと同じ px / 拍 の上限)。
    min_view_len: f64,
    target: &'a AutomationTarget,
    default_value: f64,
    /// 線を描く面 (拍 0 = クリップの左端)。
    plot: LinePlot,
    points: Vec<AutomationPoint>,
    selected: &'a [AutomationPointKey],
    snap: SnapConfig,
    style: ArrangementStyle,
    /// 曲線と点の色 (レーン面の上で読める明度に寄せた、クリップの実効色)。
    ink: Color,
}

impl Frame<'_> {
    fn ruler_view(&self) -> RulerView {
        RulerView { start_song: self.clip_start + self.view_start, len_beats: self.view_len, pad: PLOT_H_PAD }
    }

    fn zoom_view(&self) -> clip_ruler::ZoomView {
        clip_ruler::ZoomView {
            start: self.view_start,
            len: self.view_len,
            origin: 0.0,
            total: self.clip_len.max(crate::app_types::MIN_AUDIO_EDITOR_VIEW_LEN_BEATS),
            min_len: self.min_view_len,
        }
    }

    /// 窓ローカル拍を、窓の中へ収めて snap する。
    #[allow(clippy::cast_possible_truncation)]
    fn snapped_beat(&self, beat: f64, alt: bool) -> f64 {
        let abs = self.snap.snap_beat(self.clip_start + beat, alt, self.plot.px_per_beat as f32);
        (abs - self.clip_start).clamp(0.0, self.clip_len.max(0.0))
    }

    fn point_key(&self, p: &AutomationPoint) -> AutomationPointKey {
        AutomationPointKey { clip: self.key, point: p.id }
    }

    /// `points` のうち窓の中の点。窓の外の点は描かず、掴めもしない (線の形にだけ効く)。
    fn shown<'p>(&self, points: &'p [AutomationPoint]) -> impl Iterator<Item = &'p AutomationPoint> {
        let len = self.clip_len;
        points.iter().filter(move |p| common::model::window_shows(p.time_beat, len))
    }

    fn point_at(&self, pos: (f32, f32)) -> Option<AutomationPointKey> {
        let shown = self.shown(&self.points).map(|p| (self.point_key(p), self.plot.at(p)));
        point_drag::point_at(pos, shown, self.selected, &self.style)
    }

    fn segment_at(&self, pos: (f32, f32)) -> Option<SegmentBend> {
        self.plot.segment_at(self.key, &self.points, (0.0, self.clip_len), pos, &self.style)
    }

    /// 線のうち見えている拍の範囲 (左右の余白まで)。
    fn window(&self) -> (f64, f64) {
        let body = self.layout.body;
        (self.plot.beat(body.x).max(0.0), self.plot.beat(body.x + body.w).min(self.clip_len))
    }

    fn point_rect(&self, p: &AutomationPoint, radius: f32) -> Rect {
        let (x, y) = self.plot.at(p);
        Rect { x: x - radius, y: y - radius, w: radius * 2.0, h: radius * 2.0 }
    }
}

fn build_frame<'a>(app: &'a AppData, key: AutomationClipKey, area: Rect) -> Option<Frame<'a>> {
    let song = app.cur.song_doc.song();
    let lane = song.automation_lane_by_key(key.track, key.lane)?;
    let clip = lane.clip_by_id(key.clip)?;
    let (view_start, view_len, clip_len) = app.automation_editor_view(key)?;
    let layout = EditorLayout::new(area);
    let style = ArrangementStyle::from_theme(&app.theme);
    let px_per_beat = f64::from(layout.plot.w.max(1.0)) / view_len.max(1e-9);
    let base = track_color::to_renderer(track_color::effective_automation_clip_color(lane, clip));
    let ink = if lane.enabled {
        app.theme.core.adapt_on(style.automation_lane_bg, base)
    } else {
        style.automation_lane_disabled_color
    };
    Some(Frame {
        key,
        layout,
        clip_start: clip.start_beat,
        clip_len,
        is_cell: app.automation_editor_is_cell(key),
        view_start,
        view_len,
        min_view_len: app.clip_editor_min_view_len(layout.plot.w),
        target: &lane.target,
        default_value: lane.default_value,
        plot: LinePlot {
            range: app.target_scale(&lane.target),
            x0: f64::from(layout.plot.x) - view_start * px_per_beat,
            px_per_beat,
            top: layout.plot.y,
            h: layout.plot.h,
        },
        points: curve::clip_points(song, clip),
        selected: &app.cur.selection.selected_automation_points,
        snap: snap::arrange_snap_config(app),
        style,
        ink,
    })
}

// ============================================================
// ドラッグの session
// ============================================================

#[derive(Clone, Copy)]
struct LassoDrag {
    anchor: (f32, f32),
    last: (f32, f32),
    mods: Modifiers,
}

#[derive(Clone, Copy)]
enum Session {
    Point(PointDrag),
    Bend(SegmentBend),
    Lasso(LassoDrag),
}

#[derive(Default)]
struct EditorState {
    session: Option<(AutomationClipKey, Session)>,
}

fn state_wid() -> WidgetId {
    WidgetId::ROOT.child(b"automation_editor_state")
}

/// 点の行き先。離す前の見た目と確定が同じものを使う。
fn point_moves(fr: &Frame<'_>, d: &PointDrag) -> Vec<MoveAutomationPointEntry> {
    let find = |key: &AutomationPointKey| {
        let p = fr.shown(&fr.points).find(|p| fr.point_key(p) == *key)?;
        let (clip_start, clip_len, range) = (fr.clip_start, fr.clip_len, fr.plot.range);
        Some(DraggedPoint { key: *key, beat: p.time_beat, clip_start, clip_len, value: p.value, range })
    };
    let together: Vec<DraggedPoint> = d.together(fr.selected).iter().filter_map(find).collect();
    d.moves(&fr.plot, fr.snap, &together)
}

fn rect_of(a: (f32, f32), b: (f32, f32)) -> Rect {
    Rect { x: a.0.min(b.0), y: a.1.min(b.1), w: (a.0 - b.0).abs(), h: (a.1 - b.1).abs() }
}

/// press の振り分け。優先順はレーンと同じ: 点 (Alt なら即削除) → Alt+線 = 曲げる → 投げ縄。
fn press(ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, pos: (f32, f32), mods: Modifiers) -> Option<Session> {
    if let Some(point) = fr.point_at(pos) {
        if mods.alt {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::DeleteAutomationPoints { points: vec![point] });
            }));
            return None;
        }
        return Some(Session::Point(PointDrag::grab(point, pos, mods)));
    }
    if mods.alt
        && !mods.shift
        && !mods.ctrl
        && let Some(segment) = fr.segment_at(pos)
    {
        return Some(Session::Bend(segment));
    }
    Some(Session::Lasso(LassoDrag { anchor: pos, last: pos, mods }))
}

/// ドラッグの途中経過を session へ。
fn advance(s: &mut Session, pos: (f32, f32), mods: Modifiers, release: bool) {
    match s {
        Session::Point(d) => d.follow(pos, mods.alt, release),
        Session::Bend(b) => b.bend.follow(pos.1, release),
        Session::Lasso(l) => {
            if !release || pos != l.anchor {
                l.last = pos;
            }
        }
    }
}

fn commit(ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, s: Session) {
    match s {
        Session::Point(d) => d.commit(ui, point_moves(fr, &d), fr.shown(&fr.points)),
        Session::Bend(b) => curve::set_curve(ui, b.point, b.bend.changed()),
        Session::Lasso(l) => commit_lasso(ui, fr, &l),
    }
}

fn commit_lasso(ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, l: &LassoDrag) {
    let dist = (l.last.0 - l.anchor.0).abs() + (l.last.1 - l.anchor.1).abs();
    let (shift, ctrl) = (l.mods.shift, l.mods.ctrl);
    let inside: Vec<AutomationPointKey> = if dist < CLICK_SLOP_PX {
        // 空きの短いクリック: 修飾なしなら選択解除、修飾付きなら誤クリックとして何もしない。
        if shift || ctrl {
            return;
        }
        Vec::new()
    } else {
        let r = rect_of(l.anchor, l.last);
        let in_lasso = |p: &&AutomationPoint| {
            let (x, y) = fr.plot.at(p);
            r.contains(x, y)
        };
        fr.shown(&fr.points).filter(in_lasso).map(|p| fr.point_key(p)).collect()
    };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        let prev = &app.cur.selection.selected_automation_points;
        let added = inside.iter().copied().filter(|k| !prev.contains(k));
        let next: Vec<AutomationPointKey> = if shift {
            prev.iter().copied().chain(added).collect()
        } else if ctrl {
            prev.iter().copied().filter(|k| !inside.contains(k)).chain(added).collect()
        } else {
            inside
        };
        app.handle_event(AppEvent::SelectAutomationPoints(next));
    }));
}

/// 掴んだものがまだあるか (開いているクリップが変わった / 点が消えたら捨てる)。
fn session_is_live(fr: &Frame<'_>, clip: AutomationClipKey, s: &Session) -> bool {
    let held = match s {
        Session::Point(d) => d.point,
        Session::Bend(b) => b.point,
        Session::Lasso(_) => return clip == fr.key,
    };
    fr.points.iter().any(|p| fr.point_key(p) == held)
}

/// press / 途中経過 / release を 1 本に。戻り値はこのフレームの描画に使う session
/// (release のフレームも返す — Edit はフレーム末に適用されるので、ここで model を描くと 1 フレーム元へ戻る)。
///
/// press は **消費しない** (`take_drag_in_rect` を使わない)。後で描く数値入力欄の「外クリックで
/// 確定」と、メニューの「外クリックで閉じる」はどちらも同じ press を見る。代わりに、popup が
/// 開いているときと入力欄の上の press はここで受けない (レーンと同じガード)。
fn run_session(ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, input: Option<Rect>) -> Option<Session> {
    let wid = state_wid();
    let pointer = ui.pointer();
    let mut session = ui
        .widget_state::<EditorState>(wid)
        .session
        .filter(|(k, s)| session_is_live(fr, *k, s))
        .map(|(_, s)| s);
    // 離したのを見られなかったドラッグ (浮かぶ窓の上で離した / 掴んだまま別のタブへ移った) も続けない。
    if ui.drag_cancel_requested() || ui.primary_idle() {
        session = None;
    }
    if pointer.primary_just_pressed {
        session = None;
        if let Some(pos) = pointer.pos.filter(|&(x, y)| {
            fr.layout.body.contains(x, y)
                && !ui.has_open_popups()
                && !input.is_some_and(|r| r.contains(x, y))
        }) {
            ui.claim_press(wid);
            session = press(ui, fr, pos, pointer.modifiers);
        }
    } else if let (Some(s), Some(pos)) = (session.as_mut(), pointer.pos) {
        advance(s, pos, pointer.modifiers, pointer.primary_just_released);
    }
    let shown = session;
    // 離したフレームに確定する。
    if pointer.primary_just_released && let Some(s) = session.take() {
        commit(ui, fr, s);
    }
    ui.widget_state::<EditorState>(wid).session = session.map(|s| (fr.key, s));
    shown
}

fn double_click(ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, input: Option<Rect>) {
    if ui.has_open_popups() {
        return;
    }
    let Some(pos) = ui.take_double_click_in_rect(fr.layout.body) else {
        return;
    };
    if input.is_some_and(|r| r.contains(pos.0, pos.1)) {
        return;
    };
    let event = if let Some(key) = fr.point_at(pos) {
        AppEvent::BeginEditAutomationPointValue { key }
    } else {
        let alt = ui.pointer().modifiers.alt;
        // 線の上の Alt+ダブルクリック = 直線に戻す。既に直線でも消費する (点を足す経路へ落とすと
        // 「戻すつもりが点が増えた」になる)。
        if alt && let Some(segment) = fr.segment_at(pos) {
            curve::set_curve(ui, segment.point, segment.bend.straightened());
            return;
        }
        let time_beat = fr.snapped_beat(fr.plot.beat(pos.0), alt);
        let value = fr.plot.range.value_at_height(fr.plot.height_at(pos.1));
        AppEvent::AddAutomationPoint { clip: fr.key, time_beat, value }
    };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
}

/// 素 wheel = 横スクロール / Shift = 3 倍速 / Ctrl = ポインタ位置を保ったズーム
/// (Audio Editor と同じ)。
fn wheel(ui: &mut Ui<'_, AppData>, fr: &Frame<'_>) {
    if ui.has_open_popups() {
        return;
    }
    let (sx, sy) = ui.take_scroll_in_rect(fr.layout.body);
    if sx.abs() <= 0.001 && sy.abs() <= 0.001 {
        return;
    }
    let plot = fr.layout.plot;
    let pointer = ui.pointer();
    let m = pointer.modifiers;
    let key = fr.key;
    let view = fr.zoom_view();
    let clip_ruler::ZoomView { start, len, total, .. } = view;
    let (new_start, new_len) = if m.ctrl {
        let frac = pointer
            .pos
            .map_or(0.5, |(px, _)| f64::from(((px - plot.x) / plot.w.max(1.0)).clamp(0.0, 1.0)));
        view.wheel(sy, frac)
    } else if m.alt {
        return;
    } else {
        let speed = if m.shift { 3.0 } else { 1.0 };
        let dx = -f64::from(sx + sy) / fr.plot.px_per_beat * speed;
        ((start + dx).clamp(0.0, (total - len).max(0.0)), len)
    };
    if !same_span((new_start, new_len), (start, len)) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SetAutomationEditorView { key, start_beat: new_start, len_beats: new_len });
        }));
    }
}

/// ホイールボタンのドラッグ: 引いた範囲を幅いっぱいに (ルーラーからでも引ける)。
fn zoom_area(ui: &mut Ui<'_, AppData>, fr: &Frame<'_>) {
    let EditorLayout { ruler, body, plot } = fr.layout;
    let press = Rect { y: ruler.y, h: body.y + body.h - ruler.y, ..body };
    let area = Rect { x: plot.x, w: plot.w, ..body };
    if let Some((start_beat, len_beats)) = fr.zoom_view().drag(ui, "automation_editor", press, area) {
        let key = fr.key;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SetAutomationEditorView { key, start_beat, len_beats });
        }));
    }
}

// ============================================================
// 描画
// ============================================================

/// 縦の値の目安: 上端・下端の値を左に、レーンの既定値 (横線) の値を右に出す。面が小さくて重なるものは出さない。
fn draw_value_scale(app: &AppData, ui: &mut Ui<'_, AppData>, fr: &Frame<'_>) {
    const FONT: f32 = 10.0;
    const H: f32 = FONT * 1.2;
    const GAP: f32 = 2.0;
    // 縦は面の端、横は拍の範囲の端に寄せる。
    let body = Rect { x: fr.layout.plot.x, w: fr.layout.plot.w, ..fr.layout.body };
    if body.h < (H + GAP) * 3.0 {
        return;
    }
    let text_at = |height: f64| app.value_text(fr.target, fr.plot.range.value_at_height(height), TextSite::Fixed);
    let color = app.theme.core.text_dim;
    let (max, min) = (text_at(1.0), text_at(0.0));
    let left_w = ui.measure_text(&max, FONT).max(ui.measure_text(&min, FONT)) + 6.0;
    if left_w > body.w {
        return;
    }
    ui.label_at("automation_editor_max", &max, body.x + 6.0, body.y + GAP, FONT, color);
    ui.label_at("automation_editor_min", &min, body.x + 6.0, body.y + body.h - H - GAP, FONT, color);

    let text = format!("既定 {}", app.value_text(fr.target, fr.default_value, TextSite::Base));
    let w = ui.measure_text(&text, FONT) + 6.0;
    if left_w + 8.0 + w > body.w {
        return;
    }
    // 線の上に置く。上端に近ければ線の下。
    let line_y = fr.plot.y(fr.default_value);
    let y = if line_y - H - GAP < fr.plot.top { line_y + GAP } else { line_y - H - GAP };
    ui.label_at("automation_editor_default", &text, body.x + body.w - w, y, FONT, color);
}

fn push_line(ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, line: &[(f32, f32)], color: Color, width: f32) {
    if line.len() >= 2 {
        ui.push_lines(curve::line_batch(line, color, width, fr.layout.body));
    }
}

/// `end` で終わる区間だけを強調色で重ねる (Alt で曲げられる区間 / 曲げている最中の区間)。
fn push_segment_accent(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    fr: &Frame<'_>,
    points: &[AutomationPoint],
    end: AutomationPointKey,
    accent: Color,
) {
    let line = fr.plot.line_to(points, end.point, fr.window());
    let color = app.theme.core.adapt_on(fr.style.automation_lane_bg, accent);
    push_line(ui, fr, &line, color, fr.style.automation_curve_line_width_px * 1.5);
}

/// model の点列にドラッグの途中経過を重ねたもの (描くのはこちら、確定は離したとき)。
fn displayed_points<'f>(fr: &'f Frame<'_>, session: Option<&Session>) -> Cow<'f, [AutomationPoint]> {
    let mut points = match session {
        Some(Session::Point(_) | Session::Bend(_)) => fr.points.clone(),
        _ => return Cow::Borrowed(&fr.points),
    };
    match session {
        Some(Session::Point(d)) => point_drag::apply(&mut points, fr.key, &point_moves(fr, d)),
        Some(Session::Bend(b)) => {
            for p in points.iter_mut().filter(|p| p.id == b.point.point) {
                p.curve = b.bend.curve;
            }
        }
        _ => {}
    }
    Cow::Owned(points)
}

fn push_points(app: &AppData, ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, points: &[AutomationPoint]) {
    let p = &app.theme.core;
    let (normal_r, sel_r) = (
        fr.style.automation_point_radius_px,
        fr.style.automation_point_radius_selected_px,
    );
    let normal_edge = p.ink_for(fr.ink);
    let sel_fill = fr.style.automation_point_selected_fill;
    let sel_edge = p.ink_for(sel_fill);
    // 選択中の点は非選択の上に描く (当たり判定の同距離の優先と揃える)。
    for (selected, r, fill, border) in [(false, normal_r, fr.ink, normal_edge), (true, sel_r, sel_fill, sel_edge)] {
        for pt in fr.shown(points).filter(|pt| fr.selected.contains(&fr.point_key(pt)) == selected) {
            ui.push_rect(RectCommand {
                rect: fr.point_rect(pt, r),
                fill,
                border,
                border_width: 1.0,
                radius: [r; 4],
                clip_rect: Some(fr.layout.body),
            });
        }
    }
}

fn draw_body(app: &AppData, ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, session: Option<&Session>) {
    let body = fr.layout.body;
    let p = &app.theme.core;
    let grid = Rect { x: fr.layout.plot.x, w: fr.layout.plot.w, ..body };
    clip_ruler::draw_grid(app, ui, "automation_editor", grid, fr.ruler_view(), fr.snap, &fr.style);
    draw_value_scale(app, ui, fr);
    // レーンの既定値 (クリップの外 / セルが鳴っていないときの値)。
    let default_y = fr.plot.y(fr.default_value);
    ui.push_lines(LineBatch {
        segments: Arc::from(vec![LineSegment {
            a: [body.x, default_y],
            b: [body.x + body.w, default_y],
            color: fr.style.automation_default_line_color,
        }]),
        line_width_px: fr.style.automation_default_line_width_px,
        clip_rect: Some(body),
    });

    let points = displayed_points(fr, session);
    push_line(ui, fr, &fr.plot.line(&points, fr.window()), fr.ink, fr.style.automation_curve_line_width_px);
    // 曲げている区間のプレビュー / Alt で曲げられる区間の強調。
    match session {
        Some(Session::Bend(b)) => {
            push_segment_accent(app, ui, fr, &points, b.point, fr.style.automation_curve_bend_preview_color);
        }
        None if ui.pointer().modifiers.alt => {
            if let Some(pos) = ui.pointer().pos.filter(|&(x, y)| body.contains(x, y))
                && fr.point_at(pos).is_none()
                && let Some(segment) = fr.segment_at(pos)
            {
                push_segment_accent(app, ui, fr, &points, segment.point, fr.style.automation_curve_bend_hover_color);
            }
        }
        _ => {}
    }
    push_points(app, ui, fr, &points);

    if points.is_empty() {
        // 左右の端は値の目安が使うので、中央に出す。
        let hint = "ダブルクリックで点を追加";
        let w = ui.measure_text(hint, 12.0);
        ui.label_at(
            "automation_editor_empty",
            hint,
            body.x + ((body.w - w) * 0.5).max(0.0),
            body.y + 8.0,
            12.0,
            p.text_dim,
        );
    }
    if let Some(Session::Lasso(l)) = session {
        ui.push_rect(RectCommand {
            rect: rect_of(l.anchor, l.last),
            fill: p.selection_warm.with_alpha(0.15),
            border: p.selection_warm.with_alpha(0.7),
            border_width: 1.0,
            radius: [0.0; 4],
            clip_rect: Some(body),
        });
    }
    if let Some(beat) = app.automation_editor_playhead_beat(fr.key) {
        let local = beat - fr.clip_start;
        if local >= fr.view_start && local <= fr.view_start + fr.view_len {
            let x = fr.plot.x(local);
            ui.push_lines(LineBatch {
                segments: Arc::from(vec![LineSegment {
                    a: [x, body.y],
                    b: [x, body.y + body.h],
                    color: app.theme.daw.playhead.with_alpha(0.9),
                }]),
                line_width_px: 1.5,
                clip_rect: Some(body),
            });
        }
    }
}

fn draw_header(app: &AppData, ui: &mut Ui<'_, AppData>, fr: &Frame<'_>, area: Rect) {
    let song = app.cur.song_doc.song();
    let name = song
        .automation_lane_by_key(fr.key.track, fr.key.lane)
        .and_then(|l| l.clip_by_id(fr.key.clip))
        .map_or_else(String::new, |c| song.content_name(c.content_id).to_string());
    let label = app.automation_target_label(fr.key.track, fr.target);
    let subject = if name.is_empty() { label } else { format!("{label} / {name}") };
    if clip_ruler::draw_header(ui, "automation_editor", area, &subject, fr.clip_len) {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.close_automation_editor()));
    }
}

/// 点の右クリックメニュー。右クリックした位置に一番近い点に効く。
fn point_menu(app: &AppData, ui: &mut Ui<'_, AppData>, fr: &Frame<'_>) {
    let clicked = ui.take_secondary_click_in_rect(fr.layout.body);
    let clicked = clicked.and_then(|pos| Some((pos, fr.point_at(pos)?)));
    #[allow(clippy::cast_possible_truncation)]
    let zoom_x = fr.plot.px_per_beat as f32;
    automation_point_menu::draw(app, ui, POINT_MENU_ID, clicked, zoom_x);
}

/// この面が出す数値入力の点の画面位置。ビューの外へ出たら `None` (入力を取り消す)。
fn editing_point_rect(fr: &Frame<'_>, edit_key: AutomationPointKey) -> Option<Rect> {
    let p = fr.points.iter().find(|p| fr.point_key(p) == edit_key)?;
    let shown = fr.layout.plot;
    let x = fr.plot.x(p.time_beat);
    (x >= shown.x && x <= shown.x + shown.w)
        .then(|| fr.point_rect(p, fr.style.automation_point_radius_px))
}

/// 編集中の点の数値入力 / ドラッグ中の現値。
fn draw_point_overlays(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    fr: &Frame<'_>,
    session: Option<&Session>,
    area: Rect,
) {
    if let Some(edit_key) = app.cur.peph.editing_automation_point
        && app.automation_editor_owns_point(edit_key)
    {
        automation_value_input::draw_value_input(app, ui, edit_key, editing_point_rect(fr, edit_key), area.y);
    }
    if let Some(Session::Point(d)) = session
        && let Some(moved) = point_moves(fr, d).iter().find(|m| m.key == d.point)
    {
        automation_value_input::draw_drag_readout(app, ui, fr.target, moved.value, d.last_mouse, area);
    }
}

/// ポインタ下の拍を貼り付けの基準として publish する (本体の外では `None`)。本体の px/拍も (`Ctrl+U` の点の格子)。
fn publish_hover(app: &AppData, ui: &mut Ui<'_, AppData>, fr: &Frame<'_>) {
    let body = fr.layout.body;
    let pointer = ui.pointer();
    let hover = pointer
        .pos
        .filter(|&(x, y)| body.contains(x, y))
        .map(|(x, _)| fr.snapped_beat(fr.plot.beat(x), pointer.modifiers.alt));
    #[allow(clippy::cast_possible_truncation)]
    let px_per_beat = Some(fr.plot.px_per_beat as f32);
    if app.cur.peph.automation_editor_hover_beat != hover || app.cur.peph.automation_editor_px_per_beat != px_per_beat {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.cur.peph.automation_editor_hover_beat = hover;
            app.cur.peph.automation_editor_px_per_beat = px_per_beat;
        }));
    }
}

/// `app.automation_editor_target()` が `Some` のときエディタの段のクリップのタブから呼ばれる。
pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) {
    ui.panel("automation_editor_bg", area, app.theme.core.panel, 0.0);
    let Some(key) = app.automation_editor_target() else {
        return;
    };
    let Some(fr) = build_frame(app, key, area) else {
        return;
    };
    draw_header(app, ui, &fr, area);
    clip_ruler::draw(
        app,
        ui,
        "automation_editor",
        fr.layout.ruler,
        fr.ruler_view(),
        !fr.is_cell,
    );
    let editing = app
        .cur.peph
        .editing_automation_point
        .filter(|k| app.automation_editor_owns_point(*k));
    if fr.layout.plot.w <= 0.0 || fr.layout.body.h <= 0.0 {
        // 本体が描けないなら入力欄も出せない。開いたままにせず取り消す。
        if let Some(edit_key) = editing {
            automation_value_input::draw_value_input(app, ui, edit_key, None, area.y);
        }
        return;
    }
    let input = editing
        .and_then(|k| editing_point_rect(&fr, k))
        .map(|r| automation_value_input::input_rect(r, area.y));
    wheel(ui, &fr);
    let session = run_session(ui, &fr, input);
    double_click(ui, &fr, input);
    publish_hover(app, ui, &fr);
    draw_body(app, ui, &fr, session.as_ref());
    draw_point_overlays(app, ui, &fr, session.as_ref(), area);
    zoom_area(ui, &fr);
    point_menu(app, ui, &fr);
}

/// 毎フレーム呼ぶ (エディタの段が閉じていても)。対象のクリップが消えていたら本当に閉じる。
/// 残しておくと、undo でクリップが戻った瞬間に、別のものを見ているタブがエディタへ変わる。
pub fn clear_stale_target(app: &AppData, ui: &mut Ui<'_, AppData>) {
    if app.cur.peph.automation_editor_clip.is_some() && app.automation_editor_target().is_none() {
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.close_automation_editor();
        }));
    }
}
