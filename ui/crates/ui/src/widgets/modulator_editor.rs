//! モジュレーター用グラフィカルエディタ (daw_01 / Bitwig 同等)。
//!
//! 3 つの widget を提供する。すべて **model 非依存** (no-Clone 不変条件を守り、線の式とノード座標を受け取り、
//! 編集は `*Action` を返す closure 経由で 1 要素だけ書き換える):
//!
//! - [`Ui::mseg_editor`] — 多段エンベロープ (MSEG) のカーブキャンバス。ノードを time+value でドラッグ、空白の
//!   ダブルクリックで点追加、区間の真ん中の手がかりを上下にドラッグして曲げ、ダブルクリックで直線へ戻す、
//!   Alt+クリック / 右クリック / Delete で削除、ライブ位相カーソル重畳。
//! - [`Ui::step_grid`] — ステップシーケンサのバーグリッド。ドラッグで値を描画、走査中ステップをハイライト。
//!   (どちらも、ドラッグ中の Esc で押す前に戻る)
//! - [`Ui::signal_preview`] — 読み取り専用の波形プレビュー (LFO / Random 用)。ポリライン + 位相カーソル。
//!
//! **線の式は呼び出し側のもの**: MSEG は評価と同じ関数 (`value_at`) を、LFO / Random は評価を 1 周期サンプルした列を
//! 渡す。曲げも「この点を通す」とだけ伝え、曲がりの量は呼び出し側が解く。描いた線と鳴る値が、別の式にならない。

use std::hash::Hash;

use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect, RectCommand};

use crate::click::NearestHit;
use crate::edit::Edit;
use crate::id::WidgetId;
use crate::polyline;
use crate::scenegraph::hash_inputs;
use crate::theme::{Palette, WaveformInk};
use crate::ui::Ui;
use crate::widgets::xy_point::{PointGrab, XyAxes};

/// MSEG の 1 ブレークポイント (描画 / hit-test 用の plain コピー)。
#[derive(Debug, Clone, Copy)]
pub struct MsegNode {
    pub time: f32,
    pub value: f32,
}

/// `mseg_editor` がこのフレームに検出した編集操作 (高々 1 つ)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MsegAction {
    /// ノード `index` を time/value へ移動 (両端の時間を固定し、隣のノードとの順を保つのは呼び出し側)。
    Move { index: usize, time: f32, value: f32 },
    /// 区間 `segment` (点 `segment`→`segment+1`) を、`(time, value)` を通る形に曲げる。`None` = 直線へ戻す。
    Bend { segment: usize, through: Option<(f32, f32)> },
    /// 空白ダブルクリックで time/value に点追加。
    Add { time: f32, value: f32 },
    /// 内側ノード `index` を削除。
    Delete { index: usize },
}

#[derive(Debug, Clone, Copy)]
pub struct MsegEditorStyle {
    pub bg: Color,
    pub grid: Color,
    pub line_color: Color,
    pub line_width_px: f32,
    pub node_color: Color,
    pub node_hover_color: Color,
    pub node_drag_color: Color,
    pub node_radius_px: f32,
    pub bend_color: Color,
    pub cursor_color: Color,
}

impl MsegEditorStyle {
    /// パレット由来の既定スタイル。テーマ色を読む `Default` は**持たない** —
    /// `Default::default()` はパレットを知らない隠れたグローバル依存になり、
    /// ライトテーマに追従できないため (r.md #48)。
    #[must_use]
    pub fn from_palette(p: &Palette) -> Self {
        Self {
            bg: p.inset_bg,
            grid: p.grid_line,
            line_color: p.curve,
            line_width_px: 2.0,
            // ノードはつまむ物なので、ノブの指針と同じハンドル色 (窪み `bg` の上で必ず立つ)。
            node_color: p.handle_active,
            node_hover_color: p.selection_warm,
            // drag 中の赤は極性固定インク (明背景では沈むので暗い赤へ)。基準面は
            // このエディタ自身の背景 `bg` = `inset_bg`。
            node_drag_color: p.waveform_for(p.inset_bg, WaveformInk::Peak),
            node_radius_px: 5.0,
            bend_color: p.selection_warm.with_alpha(0.7),
            cursor_color: p.selection_warm.with_alpha(0.85),
        }
    }
}

/// `mseg_editor` で掴めるもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MsegHit {
    /// 区間 `segment` を曲げる手がかり。
    Bend(usize),
    /// ノード `index`。
    Node(usize),
}

impl MsegHit {
    /// この物があるために要るノードの、いちばん後ろの番号。
    fn last_node(self) -> usize {
        match self {
            Self::Node(i) => i,
            Self::Bend(seg) => seg + 1,
        }
    }
}

/// 押してからこれだけ動くまでは、クリックの手ぶれとして何も動かさない (px)。
const DRAG_SLOP_PX: f32 = 3.0;

/// 掴んで動かしている途中。
#[derive(Debug, Clone, Copy)]
struct MsegDrag {
    what: MsegHit,
    grab: PointGrab,
    pressed: (f32, f32),
    moved: bool,
}

#[derive(Debug, Default)]
pub(crate) struct MsegEditorState {
    drag: Option<MsegDrag>,
}

/// 時間 / 値の 0..=1 を写す範囲。`rect` の四辺を点の半径 + 1px だけ空け、端 (0 / 1) の線と点が枠で欠けたり
/// 枠からはみ出したりしないようにする。
fn plot_rect(rect: Rect, style: &MsegEditorStyle) -> Rect {
    let pad = style.node_radius_px.max(2.0) + 1.0;
    let (px, py) = (pad.min(rect.w * 0.25), pad.min(rect.h * 0.25));
    Rect { x: rect.x + px, y: rect.y + py, w: rect.w - px * 2.0, h: rect.h - py * 2.0 }
}

/// 時間 / 値 (0..=1) → `plot` の中の px。
fn to_px(plot: Rect, t: f32, v: f32) -> (f32, f32) {
    (plot.x + t * plot.w, plot.y + (1.0 - v) * plot.h)
}

/// [`to_px`] の逆。`plot` の外 (余白) は端の値になる。
fn from_px(plot: Rect, x: f32, y: f32) -> (f32, f32) {
    (((x - plot.x) / plot.w.max(1.0)).clamp(0.0, 1.0), (1.0 - (y - plot.y) / plot.h.max(1.0)).clamp(0.0, 1.0))
}

impl<'a, M: ?Sized + 'static> Ui<'a, M> {
    /// MSEG カーブエディタ。詳細は module doc。`value_at` は時間 (0..=1) での線の高さ。`on_action` はこのフレームに
    /// 1 度だけ検出した操作に対し呼ばれ、戻り `Edit` が push される。戻り値はドラッグ中か (undo を束ねる)。
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn mseg_editor<F>(
        &mut self,
        id: impl Hash,
        rect: Rect,
        nodes: &[MsegNode],
        value_at: impl Fn(f32) -> f32,
        phases: &[f32],
        style: MsegEditorStyle,
        on_action: F,
    ) -> bool
    where
        F: FnOnce(MsegAction) -> Edit<M>,
    {
        let wid = WidgetId::ROOT.child((b"mseg_editor", &id));
        let plot = plot_rect(rect, &style);
        let pointer = self.pointer;
        let n = nodes.len();

        // 曲げの手がかり (区間番号と、線の上の真ん中の px)。幅や高さの無い区間は曲げようがないので持たない。
        let bends: Vec<(usize, (f32, f32))> = nodes
            .windows(2)
            .enumerate()
            .filter(|(_, w)| w[1].time - w[0].time >= 1e-3 && (w[1].value - w[0].value).abs() * plot.h >= 1.0)
            .map(|(seg, w)| {
                let mid = f32::midpoint(w[0].time, w[1].time);
                (seg, to_px(plot, mid, value_at(mid)))
            })
            .collect();

        // --- hit-test: 曲げの手がかり (radius*2.2) とノード (radius*2) ---
        // 当たり円は甘めに取るので、短い区間ではノードと手がかり / 隣のノードどうしが重なる。当たったもののうち
        // **近い 1 つ** を選ぶ ([`crate::click`]、描画順 = 手がかりの上にノードなので、同じ距離ならノード)。
        let hit: Option<(MsegHit, f32)> = pointer.pos.and_then(|(px, py)| {
            let handles = bends.iter().map(|&(seg, at)| (MsegHit::Bend(seg), at, style.node_radius_px * 2.2));
            let node_hits = nodes
                .iter()
                .enumerate()
                .map(|(i, nd)| (MsegHit::Node(i), to_px(plot, nd.time, nd.value), style.node_radius_px * 2.0));
            handles
                .chain(node_hits)
                .map(|(h, (hx, hy), r)| (h, (px - hx).hypot(py - hy), r))
                .filter(|&(_, d, r)| d <= r)
                .map(|(h, d, _)| (h, d))
                .collect::<NearestHit<_>>()
                .best()
        });
        // hover (強調 / 右クリック・Delete の削除先 / ダブルクリックの先) は、当たり判定の重なる別の widget とも
        // 近さで取り合う。
        let hovered = hit.filter(|&(_, d)| self.nearest_under_pointer(wid, d)).map(|(h, _)| h);
        // press も近さを添えて名乗り (r.md #122 / [`crate::click`])、より近い widget に奪われたら session を捨てる。
        let pressed = pointer.primary_just_pressed && hit.is_some_and(|(_, d)| self.claim_press_at(wid, d));
        let taken = !pressed && self.press_taken_from(wid);

        // --- drag state 更新 + action 抽出 ---
        let mut action: Option<MsegAction> = None;
        let inner = |index: usize| index > 0 && index + 1 < n;
        // 掴んだ物を `at` (px) へ動かす操作。
        let put = |what: MsegHit, at: (f32, f32)| {
            let (time, value) = from_px(plot, at.0, at.1);
            match what {
                MsegHit::Node(index) => MsegAction::Move { index, time, value },
                MsegHit::Bend(segment) => {
                    let mid = f32::midpoint(nodes[segment].time, nodes[segment + 1].time);
                    MsegAction::Bend { segment, through: Some((mid, value)) }
                }
            }
        };
        let (idle, cancel) = (self.primary_idle(), self.drag_cancel_requested());
        let st: &mut MsegEditorState = self.widget_state(wid);
        // 奪われた / 知らない間に離された / 掴んだ物が無くなった (caller が点を削除した)。
        if taken || idle || st.drag.is_some_and(|d| d.what.last_node() >= n) {
            st.drag = None;
        }
        // press: Alt+ノード = 削除、それ以外は掴む。
        if let (true, Some((what, _)), Some(finger)) = (pressed, hit, pointer.pos) {
            let at = match what {
                MsegHit::Node(i) => to_px(plot, nodes[i].time, nodes[i].value),
                MsegHit::Bend(seg) => bends.iter().find(|b| b.0 == seg).map_or(finger, |b| b.1),
            };
            match what {
                MsegHit::Node(index) if pointer.modifiers.alt && inner(index) => {
                    action = Some(MsegAction::Delete { index });
                }
                _ => {
                    let grab = PointGrab::new(at, finger, pointer.modifiers.ctrl);
                    st.drag = Some(MsegDrag { what, grab, pressed: finger, moved: false });
                }
            }
        }
        if cancel && let Some(d) = st.drag.take().filter(|d| d.moved) {
            action = Some(put(d.what, d.grab.start));
        }
        if let (Some(d), Some(finger)) = (st.drag.as_mut(), pointer.pos) {
            d.moved |= (finger.0 - d.pressed.0).hypot(finger.1 - d.pressed.1) > DRAG_SLOP_PX;
            if d.moved {
                let from = d.grab.at;
                let inside = |v: f32, lo: f32, len: f32| v.clamp(lo, lo + len.max(0.0));
                d.grab.drag_to(finger, pointer.modifiers.ctrl, |to| {
                    (inside(to.0, plot.x, plot.w), inside(to.1, plot.y, plot.h))
                });
                if XyAxes::moved(from, d.grab.at) != XyAxes::default() {
                    action = Some(put(d.what, d.grab.at));
                }
            }
        }
        // 押すと離すが 1 フレームに載る短いクリックもあるので、離した片付けは最後。
        if pointer.primary_just_released {
            st.drag = None;
        }
        let dragged = st.drag.map(|d| d.what);

        // --- ダブルクリック: 曲げの手がかりなら直線へ、空白なら点を足す ---
        if action.is_none()
            && !matches!(hovered, Some(MsegHit::Node(_)))
            && let Some((px, py)) = self.take_double_click_in_rect(rect)
        {
            let (time, value) = from_px(plot, px, py);
            action = Some(match hovered {
                Some(MsegHit::Bend(segment)) => MsegAction::Bend { segment, through: None },
                _ => MsegAction::Add { time, value },
            });
        }
        // --- 右クリック or Delete キーで hover 中の内側ノード削除 ---
        // (両端は不可。context_menu は `FnOnce` on_action を再利用できないため、削除は
        //  Alt+クリック / 右クリック / Delete をすべて単一の `on_action` 経路に集約する。)
        if action.is_none()
            && let Some(MsegHit::Node(index)) = hovered
            && inner(index)
            && (self.take_secondary_press_in_rect(rect).is_some() || self.take_shortcut("delete"))
        {
            action = Some(MsegAction::Delete { index });
        }

        if let Some(act) = action {
            let edit = on_action(act);
            self.push_edit(edit);
        }

        // --- 描画 (cached widget node) ---
        let mut line: Vec<(f32, f32)> = nodes.first().map(|nd| to_px(plot, nd.time, nd.value)).into_iter().collect();
        for w in nodes.windows(2) {
            let (a, b) = (to_px(plot, w[0].time, w[0].value), to_px(plot, w[1].time, w[1].value));
            #[allow(clippy::cast_possible_truncation)]
            let y_at = |u: f64| to_px(plot, 0.0, value_at(w[0].time + (w[1].time - w[0].time) * u as f32)).1;
            polyline::flatten(y_at, a, b, &mut line);
        }
        let bits = |points: &[(f32, f32)]| -> Vec<u32> { points.iter().flat_map(|p| [p.0.to_bits(), p.1.to_bits()]).collect() };
        let tag = |hit: Option<MsegHit>| match hit {
            Some(MsegHit::Node(i)) => (1_u8, i),
            Some(MsegHit::Bend(seg)) => (2, seg),
            None => (0, 0),
        };
        let input_hash = hash_inputs((
            b"mseg_editor",
            (rect.x.to_bits(), rect.y.to_bits(), rect.w.to_bits(), rect.h.to_bits()),
            bits(&line),
            nodes.iter().map(|nd| nd.time.to_bits()).collect::<Vec<u32>>(),
            (tag(dragged), tag(hovered)),
            phases.iter().map(|p| p.to_bits()).collect::<Vec<u32>>(),
        ));

        self.with_widget_node(wid, input_hash, |ui| {
            // 背景 + grid (0/.25/.5/.75/1 横線)。
            ui.push_rect(RectCommand {
                rect,
                fill: style.bg,
                border: Color::TRANSPARENT,
                border_width: 0.0,
                radius: [3.0; 4],
                clip_rect: None,
            });
            let mut grid: Vec<LineSegment> = Vec::new();
            for k in 0..=4 {
                let gy = plot.y + (k as f32 / 4.0) * plot.h;
                grid.push(LineSegment { a: [rect.x, gy], b: [rect.x + rect.w, gy], color: style.grid });
            }
            ui.push_lines(LineBatch { segments: grid.into(), line_width_px: 1.0, clip_rect: Some(rect) });

            if line.len() >= 2 {
                ui.push_lines(LineBatch {
                    segments: polyline::segments(&line, style.line_color).collect(),
                    line_width_px: style.line_width_px.max(1.0),
                    clip_rect: Some(rect),
                });
            }

            let ink = |what: MsegHit, idle: Color| {
                if Some(what) == dragged {
                    style.node_drag_color
                } else if Some(what) == hovered {
                    style.node_hover_color
                } else {
                    idle
                }
            };
            for &(seg, at) in &bends {
                ui.push_rect(dot(at, style.node_radius_px * 0.6, ink(MsegHit::Bend(seg), style.bend_color), Some(rect)));
            }
            for (i, nd) in nodes.iter().enumerate() {
                let at = to_px(plot, nd.time, nd.value);
                ui.push_rect(dot(at, style.node_radius_px, ink(MsegHit::Node(i), style.node_color), None));
            }

            // ライブ位相カーソル (縦線。鳴っているノートごとに 1 本)。
            draw_cursor_lines(ui, rect, plot, phases.iter().copied(), &style);
        });

        dragged.is_some()
    }

    /// ステップシーケンサのバーグリッド。ドラッグでなぞった段の高さを描く (Bitwig 流 click-drag draw)。`current` は
    /// 走査中のステップ (ライブ playhead。鳴っているノートごとに 1 つ)。`on_set` はこのフレームに通った段と高さを受け取る。
    /// 戻り値はドラッグ中か (undo を束ねる)。
    #[allow(clippy::too_many_arguments)]
    pub fn step_grid<F>(
        &mut self,
        id: impl Hash,
        rect: Rect,
        values: &[f32],
        current: &[usize],
        style: MsegEditorStyle,
        on_set: F,
    ) -> bool
    where
        F: FnOnce(Vec<(usize, f32)>) -> Edit<M>,
    {
        let wid = WidgetId::ROOT.child((b"step_grid", &id));
        let pointer = self.pointer;
        let n = values.len();
        if n == 0 {
            return false;
        }
        let cell = rect.w / n as f32;

        let mut set: Vec<(usize, f32)> = Vec::new();
        let pressed_inside = pointer.primary_just_pressed
            && pointer.pos.is_some_and(|(px, py)| rect.contains(px, py));
        // 塗り始めた press の所有者を名乗る (r.md #122 / [`crate::click`])。
        if pressed_inside {
            self.claim_press(wid);
        }
        let (idle, cancel) = (self.primary_idle(), self.drag_cancel_requested());
        let st: &mut StepGridState = self.widget_state(wid);
        if idle {
            st.painting = None;
        }
        if pressed_inside && let Some(at) = pointer.pos {
            st.painting = Some((at, values.to_vec()));
        }
        if cancel && let Some((_, before)) = st.painting.take() {
            set = before.into_iter().enumerate().collect();
        }
        if let (Some((from, _)), Some(to)) = (st.painting.as_mut(), pointer.pos) {
            set = steps_between(rect, n, *from, to);
            *from = to;
        }
        // 押すと離すが 1 フレームに載る短いクリックもあるので、離した片付けは最後。
        if pointer.primary_just_released {
            st.painting = None;
        }
        let painting = st.painting.is_some();
        if !set.is_empty() {
            let edit = on_set(set);
            self.push_edit(edit);
        }

        let value_bits: Vec<u32> = values.iter().map(|v| v.to_bits()).collect();
        let input_hash = hash_inputs((
            b"step_grid",
            (rect.x.to_bits(), rect.y.to_bits(), rect.w.to_bits(), rect.h.to_bits()),
            value_bits,
            current,
        ));
        self.with_widget_node(wid, input_hash, |ui| {
            let p = ui.palette();
            ui.push_rect(RectCommand {
                rect,
                fill: style.bg,
                border: Color::TRANSPARENT,
                border_width: 0.0,
                radius: [3.0; 4],
                clip_rect: None,
            });
            for (i, &v) in values.iter().enumerate() {
                let x = rect.x + i as f32 * cell;
                let bar_h = v.clamp(0.0, 1.0) * rect.h;
                // 走査中ステップは背景を明るく。
                if current.contains(&i) {
                    ui.push_rect(RectCommand {
                        rect: Rect { x, y: rect.y, w: cell, h: rect.h },
                        fill: p.selection_warm.with_alpha(0.16),
                        border: Color::TRANSPARENT,
                        border_width: 0.0,
                        radius: [0.0; 4],
                        clip_rect: Some(rect),
                    });
                }
                ui.push_rect(RectCommand {
                    rect: Rect { x: x + 1.0, y: rect.y + rect.h - bar_h, w: (cell - 2.0).max(1.0), h: bar_h },
                    fill: if current.contains(&i) { style.node_hover_color } else { style.line_color },
                    border: Color::TRANSPARENT,
                    border_width: 0.0,
                    radius: [1.0; 4],
                    clip_rect: Some(rect),
                });
            }
        });
        painting
    }

    /// 読み取り専用の波形プレビュー (LFO / Random)。`samples` をポリラインで描き、
    /// `cursors` (`(x, y)` とも 0..=1、 複数可 = ノートごとの現在値など) を **縦線 + 値の点**
    /// で重ねる。 点が値そのもの (包絡で縮んでいれば前景の線より内側に来る)。
    ///
    /// `references` は `samples` の **背後に薄く重ねる比較用の系列** (空なら描かない)。
    /// 「いま出ている形」 と「基準の形」 を同じ面で見比べさせるためのもので、 前景と
    /// 同じ `line_color` の低アルファ版を使う (別の色を足すと、 どちらが基準か色の
    /// 語彙を新しく覚えることになる)。 前景と同じ x 領域 `0..=1` で渡すこと。
    pub fn signal_preview(
        &mut self,
        id: impl Hash,
        rect: Rect,
        samples: &[(f32, f32)],
        references: &[&[(f32, f32)]],
        cursors: &[(f32, f32)],
        style: MsegEditorStyle,
    ) {
        let wid = WidgetId::ROOT.child((b"signal_preview", &id));
        let plot = plot_rect(rect, &style);
        let sample_bits: Vec<u32> = samples
            .iter()
            .chain(references.iter().flat_map(|r| r.iter()))
            .chain(cursors.iter())
            .flat_map(|&(x, y)| [x.to_bits(), y.to_bits()])
            .collect();
        let input_hash = hash_inputs((
            b"signal_preview",
            (rect.x.to_bits(), rect.y.to_bits(), rect.w.to_bits(), rect.h.to_bits()),
            sample_bits,
            // 系列の境目を fold する (前景と背景の点数が入れ替わっただけの差を拾う)。
            samples.len(),
            references.len(),
            cursors.len(),
        ));
        self.with_widget_node(wid, input_hash, |ui| {
            ui.push_rect(RectCommand {
                rect,
                fill: style.bg,
                border: Color::TRANSPARENT,
                border_width: 0.0,
                radius: [3.0; 4],
                clip_rect: None,
            });
            // 中央線。
            let midy = rect.y + rect.h * 0.5;
            ui.push_lines(LineBatch {
                segments: vec![LineSegment { a: [rect.x, midy], b: [rect.x + rect.w, midy], color: style.grid }]
                    .into(),
                line_width_px: 1.0,
                clip_rect: Some(rect),
            });
            // 比較用の系列は前景の **下** に、 同じインクの薄い版で先に描く。
            let faint = Color { a: style.line_color.a * 0.3, ..style.line_color };
            let series = references.iter().map(|r| (*r, faint)).chain([(samples, style.line_color)]);
            for (samples, color) in series.filter(|(samples, _)| samples.len() >= 2) {
                let line: Vec<(f32, f32)> = samples.iter().map(|&(t, v)| to_px(plot, t, v)).collect();
                ui.push_lines(LineBatch {
                    segments: polyline::segments(&line, color).collect(),
                    line_width_px: style.line_width_px.max(1.0),
                    clip_rect: Some(rect),
                });
            }
            // カーソルは複数 (ノートごとの現在値など)。 縦線 + 値の点を 1 つずつ描く。
            draw_cursor_lines(ui, rect, plot, cursors.iter().map(|c| c.0), &style);
            for &(x, y) in cursors {
                let at = to_px(plot, x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
                ui.push_rect(dot(at, style.node_radius_px.max(2.0), style.cursor_color, Some(rect)));
            }
        });
    }
}

/// 位相 (0..=1) ごとの縦線。
fn draw_cursor_lines<M: ?Sized + 'static>(
    ui: &mut Ui<'_, M>,
    rect: Rect,
    plot: Rect,
    phases: impl Iterator<Item = f32>,
    style: &MsegEditorStyle,
) {
    let line = |phase: f32| {
        let x = plot.x + phase.clamp(0.0, 1.0) * plot.w;
        LineSegment { a: [x, rect.y], b: [x, rect.y + rect.h], color: style.cursor_color }
    };
    let segments: std::sync::Arc<[LineSegment]> = phases.map(line).collect();
    if !segments.is_empty() {
        ui.push_lines(LineBatch { segments, line_width_px: 1.5, clip_rect: Some(rect) });
    }
}

fn dot((x, y): (f32, f32), r: f32, fill: Color, clip_rect: Option<Rect>) -> RectCommand {
    RectCommand {
        rect: Rect { x: x - r, y: y - r, w: r * 2.0, h: r * 2.0 },
        fill,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [r; 4],
        clip_rect,
    }
}

#[derive(Debug, Default)]
pub(crate) struct StepGridState {
    /// なぞっている間の、前のフレームのポインタと、押す前の高さ (Esc で戻す)。
    painting: Option<((f32, f32), Vec<f32>)>,
}

/// `from` から `to` へなぞった線が通る段と、そこでの高さ (0..=1)。1 フレームに何段またいでも抜けない。`from` の段は
/// 前のフレームで描いてあるので、`to` が別の段なら含めない。
fn steps_between(rect: Rect, n: usize, from: (f32, f32), to: (f32, f32)) -> Vec<(usize, f32)> {
    let cell = rect.w / n as f32;
    let step = |x: f32| (((x - rect.x) / cell.max(1.0)) as usize).min(n - 1);
    let height = |y: f32| (1.0 - (y - rect.y) / rect.h.max(1.0)).clamp(0.0, 1.0);
    let (first, last) = (step(from.0), step(to.0));
    let crossed = |i: usize| {
        let x = rect.x + (i as f32 + 0.5) * cell;
        let t = ((x - from.0) / (to.0 - from.0)).clamp(0.0, 1.0);
        (i, height(from.1 + (to.1 - from.1) * t))
    };
    let between = first.min(last) + 1..first.max(last);
    between.map(crossed).chain([(last, height(to.1))]).collect()
}
