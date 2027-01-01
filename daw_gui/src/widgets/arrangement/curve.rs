//! オートメーションの線と画面の間の変換。
//!
//! 点の間の値は、再生と同じ 2 つで決まる: 形 ([`AutomationCurve::shape`]) と、対象の目盛の上の補間
//! ([`ParamRange::travel`])。ここはそれを画面の座標へ写し、画面の上の操作 (線を掴む・曲げる) を逆に解く。
//! レーンと Automation Editor とランチャーのセルが、同じ [`LinePlot`] で描く。

use super::*;
use crate::widgets::release_rewind::{RewindAxes, accept_release_pos};
use common::curve::{MAX_BEND, arc_through};
use common::model::{AutomationCurve, AutomationPoint, ParamRange};
use daw_ui_core::polyline;

/// 線を描く面: 拍と x、値と y の対応。
#[derive(Clone, Copy, Debug)]
pub(crate) struct LinePlot {
    /// 縦の目盛。
    pub range: ParamRange,
    /// 拍 0 の x と、1 拍の幅。
    pub x0: f64,
    pub px_per_beat: f64,
    /// 目盛の上端の y と、下端までの高さ。
    pub top: f32,
    pub h: f32,
}

impl LinePlot {
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn x(&self, beat: f64) -> f32 {
        (self.x0 + beat * self.px_per_beat) as f32
    }

    #[must_use]
    pub(crate) fn beat(&self, x: f32) -> f64 {
        (f64::from(x) - self.x0) / self.px_per_beat
    }

    /// 高さ (0..=1、下端から) の y。
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn y_of_height(&self, height: f64) -> f32 {
        self.top + (1.0 - height.clamp(0.0, 1.0)) as f32 * self.h
    }

    /// [`Self::y_of_height`] の逆。目盛の外は端に丸める。
    #[must_use]
    pub(crate) fn height_at(&self, y: f32) -> f64 {
        f64::from(1.0 - (y - self.top) / self.h.max(1.0)).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn y(&self, value: f64) -> f32 {
        self.y_of_height(self.range.height(value))
    }

    #[must_use]
    pub(crate) fn at(&self, p: &AutomationPoint) -> (f32, f32) {
        (self.x(p.time_beat), self.y(p.value))
    }

    /// `points` の線のうち拍 `from`..`to` の折れ線。再生と同じく、最初の点より手前と最後の点より後ろも、その点の値で続く。
    #[must_use]
    pub(crate) fn line(&self, points: &[AutomationPoint], (from, to): (f64, f64)) -> Vec<(f32, f32)> {
        let mut line = Vec::new();
        let (Some(first), Some(last)) = (points.first(), points.last()) else { return line };
        if to <= from {
            return line;
        }
        if first.time_beat > from {
            push(&mut line, (self.x(from), self.y(first.value)));
            push(&mut line, (self.x(first.time_beat.min(to)), self.y(first.value)));
        }
        for (a, b) in pairs(points) {
            self.segment(a, b, (from, to), &mut line);
        }
        if last.time_beat < to {
            push(&mut line, (self.x(last.time_beat.max(from)), self.y(last.value)));
            push(&mut line, (self.x(to), self.y(last.value)));
        }
        line
    }

    /// `end` で終わる区間だけの折れ線。
    #[must_use]
    pub(crate) fn line_to(&self, points: &[AutomationPoint], end: u32, window: (f64, f64)) -> Vec<(f32, f32)> {
        let mut line = Vec::new();
        if let Some((a, b)) = pairs(points).find(|(_, b)| b.id == end) {
            self.segment(a, b, window, &mut line);
        }
        line
    }

    /// 隣り合う 2 点の間のうち、拍 `from`..`to` の折れ線を足す。
    fn segment(&self, a: &AutomationPoint, b: &AutomationPoint, (from, to): (f64, f64), line: &mut Vec<(f32, f32)>) {
        if to <= from || b.time_beat <= from || a.time_beat >= to {
            return;
        }
        let len = b.time_beat - a.time_beat;
        if len <= 0.0 {
            push(line, self.at(a));
            push(line, self.at(b));
            return;
        }
        let progress = |beat: f64| ((beat - a.time_beat) / len).clamp(0.0, 1.0);
        let (u0, u1) = (progress(from), progress(to));
        let x = |u: f64| self.x(if u < 1.0 { a.time_beat + len * u } else { b.time_beat });
        match b.curve {
            // 前の値のまま進み、着いた所で縦に変わる。
            AutomationCurve::Hold => {
                push(line, (x(u0), self.y(a.value)));
                push(line, (x(u1), self.y(a.value)));
                if u1 >= 1.0 {
                    push(line, self.at(b));
                }
            }
            AutomationCurve::Linear if self.is_straight(a.value, b.value) => {
                let (low, high) = (self.range.height(a.value), self.range.height(b.value));
                for u in [u0, u1] {
                    push(line, (x(u), self.y_of_height(low + (high - low) * u)));
                }
            }
            curve => {
                let travel = self.range.travel(a.value, b.value);
                let y = |u: f64| self.y(travel.at(curve.shape(u)));
                let (start, end) = ((x(u0), y(u0)), (x(u1), y(u1)));
                push(line, start);
                polyline::flatten(|s| y(u0 + (u1 - u0) * s), start, end, line);
            }
        }
    }

    /// 2 点を直線で結んだ区間が、画面でも 1 本の直線か。目盛の外へ出る点 (端に張り付く) と、段に丸まる対象と、
    /// OFF から上がる区間 (目盛の下端の帯を跳び越す) だけが直線にならない。
    fn is_straight(&self, a: f64, b: f64) -> bool {
        let (lo, hi) = self.range.bounds();
        // 端ちょうどの値が、往復の丸めで外に見えないように。
        let slack = (hi - lo) * 1e-6;
        !self.range.has_steps() && [a, b].iter().all(|v| (lo - slack..=hi + slack).contains(v))
    }

    /// クリップ `clip` の線 (`points` の拍 `from`..`to`) のうち、`pos` にいちばん近い区間を掴む。線までの距離で測るので、
    /// 切り立った所でも掴める。点の当たりが先に効くので、[`point_drag::point_at`] が `None` のときだけ呼ぶこと。
    ///
    /// 曲げようがない区間は除く: オン / オフの対象、幅の無い区間、高さが 1px も変わらない区間。
    #[must_use]
    pub(crate) fn segment_at(
        &self,
        clip: AutomationClipKey,
        points: &[AutomationPoint],
        (from, to): (f64, f64),
        pos: (f32, f32),
        style: &ArrangementStyle,
    ) -> Option<SegmentBend> {
        if matches!(self.range, ParamRange::Toggle) {
            return None;
        }
        let reach = style.automation_curve_segment_hit_px.max(1.0);
        let near = (self.beat(pos.0 - reach).max(from), self.beat(pos.0 + reach).min(to));
        let mut best: Option<(f32, f32, (&AutomationPoint, &AutomationPoint))> = None;
        for (a, b) in pairs(points) {
            let bendable = (b.time_beat - a.time_beat) * self.px_per_beat > 1e-3
                && (self.y(b.value) - self.y(a.value)).abs() >= 1.0;
            let mut line = Vec::new();
            if bendable {
                self.segment(a, b, near, &mut line);
            }
            for (distance, x) in line.windows(2).map(|w| nearest_on(w[0], w[1], pos)) {
                if distance <= reach && best.is_none_or(|(d, ..)| distance < d) {
                    best = Some((distance, x, (a, b)));
                }
            }
        }
        let (_, x, (a, b)) = best?;
        let u = ((self.beat(x) - a.time_beat) / (b.time_beat - a.time_beat)).clamp(GRAB_EDGE, 1.0 - GRAB_EDGE);
        let bend = Bend::grab(*self, (a.value, b.value), b.curve, u, pos.1);
        Some(SegmentBend { point: AutomationPointKey { clip, point: b.id }, bend })
    }
}

/// 隣り合う 2 点 (区間の始まりと終わり)。
fn pairs(points: &[AutomationPoint]) -> impl Iterator<Item = (&AutomationPoint, &AutomationPoint)> {
    points.windows(2).map(|w| (&w[0], &w[1]))
}

/// 同じ所を続けて積まない (長さ 0 の線分を作らない)。
fn push(line: &mut Vec<(f32, f32)>, at: (f32, f32)) {
    if line.last() != Some(&at) {
        line.push(at);
    }
}

/// クリップの点。拍はクリップの左端から数える (窓の外の点も入る。線の形に効く)。
#[must_use]
pub(crate) fn clip_points(song: &common::model::Song, clip: &common::model::AutomationClip) -> Vec<AutomationPoint> {
    let points = song.clip_contents.get(&clip.content_id).and_then(|content| content.automation_points());
    let mut points = points.unwrap_or_default().to_vec();
    for p in &mut points {
        p.time_beat -= clip.content_offset_beats;
    }
    points
}

/// 折れ線を 1 色で押す形に。
#[must_use]
pub(crate) fn line_batch(
    line: &[(f32, f32)],
    color: Color,
    line_width_px: f32,
    clip_rect: Rect,
) -> daw_ui_renderer::LineBatch {
    let segments: Vec<_> = polyline::segments(line, color).collect();
    daw_ui_renderer::LineBatch { segments: segments.into(), line_width_px, clip_rect: Some(clip_rect) }
}

/// 端のすぐ近くを掴んでも、線が指に付いてくる範囲に留める余白 (区間の幅に対する割合)。
const GRAB_EDGE: f64 = 0.02;

/// 線分 `a`–`b` の上で `pos` にいちばん近い所までの距離と、その x。
fn nearest_on(a: (f32, f32), b: (f32, f32), pos: (f32, f32)) -> (f32, f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((pos.0 - a.0) * dx + (pos.1 - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    let (x, y) = (a.0 + dx * t, a.1 + dy * t);
    ((pos.0 - x).hypot(pos.1 - y), x)
}

/// 線を掴んで上下に曲げる操作 1 回ぶん (レーンと Automation Editor で共通)。
///
/// 掴んだ所の線が指と同じだけ上下するように、曲がりを逆に解く。掴んだ所の横の位置は動かない。
/// 数 px 動かすまでは曲げない (Alt+クリックやダブルクリックの手ぶれで形が変わらないように)。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bend {
    plot: LinePlot,
    /// 区間の両端の値。
    ends: (f64, f64),
    /// 押したときの形。
    from: AutomationCurve,
    /// 曲げ始めの形。直線と階段は弧に読み替える。
    start: AutomationCurve,
    /// 掴んだ所の、区間の中の進み。
    grab_u: f64,
    /// 押したときの指の y と、掴んだ所の線の y。
    press_y: f32,
    line_y: f32,
    dragging: bool,
    /// いまの形 (描くのも確定するのもこれ)。
    pub curve: AutomationCurve,
}

impl Bend {
    #[must_use]
    pub(crate) fn grab(plot: LinePlot, ends: (f64, f64), from: AutomationCurve, grab_u: f64, press_y: f32) -> Self {
        let start = match from {
            // 階段は「いちばん曲がった弧」と見分けが付かないので、そこから始めれば線が跳ばない。
            AutomationCurve::Hold => AutomationCurve::Arc { bend: MAX_BEND },
            AutomationCurve::Linear => AutomationCurve::Arc { bend: 0.0 },
            other => other,
        };
        // S 字は真ん中を必ず通るので、そこを掴んだら近い側の腹を動かす。
        let grab_u = match start {
            AutomationCurve::SCurve { .. } if grab_u < 0.5 => grab_u.min(0.4),
            AutomationCurve::SCurve { .. } => grab_u.max(0.6),
            _ => grab_u,
        };
        let line_y = plot.y(plot.range.between(ends.0, ends.1, start.shape(grab_u)));
        Self { plot, ends, from, start, grab_u, press_y, line_y, dragging: false, curve: from }
    }

    /// 指が `y` に来た。離したフレームは、位置が押した所へ巻き戻ることがある。
    pub(crate) fn follow(&mut self, y: f32, is_release: bool) {
        if accept_release_pos(is_release, RewindAxes::Y { cur: y, anchor: self.press_y }) {
            self.drag_to(y);
        }
    }

    fn drag_to(&mut self, y: f32) {
        self.dragging |= (y - self.press_y).abs() >= common::snap::CLICK_SLOP_PX;
        // 押した所へ戻したら元の形 (解き直すと丸めで値が変わる)。
        if !self.dragging || (y - self.press_y).abs() <= f32::EPSILON {
            self.curve = self.from;
            return;
        }
        let range = self.plot.range;
        let wanted = range.from_norm(self.plot.height_at(self.line_y + y - self.press_y));
        let Some(w) = range.progress(self.ends.0, self.ends.1, wanted) else { return };
        let u = self.grab_u;
        self.curve = match self.start {
            // S 字は弧 2 つ。掴んだ側の弧だけを見て解く。
            AutomationCurve::SCurve { .. } if u < 0.5 => AutomationCurve::SCurve { bend: arc_through(2.0 * u, 2.0 * w) },
            AutomationCurve::SCurve { .. } => {
                AutomationCurve::SCurve { bend: arc_through(2.0 * (1.0 - u), 2.0 * (1.0 - w)) }
            }
            _ => AutomationCurve::Arc { bend: arc_through(u, w) },
        };
    }

    /// 離したときに書き込む形。変わっていなければ `None`。
    #[must_use]
    pub(crate) fn changed(&self) -> Option<AutomationCurve> {
        (self.curve != self.from).then_some(self.curve)
    }

    /// ダブルクリックで直線に戻すときに書き込む形。もう直線なら `None`。
    #[must_use]
    pub(crate) fn straightened(&self) -> Option<AutomationCurve> {
        (self.from != AutomationCurve::Linear).then_some(AutomationCurve::Linear)
    }
}

/// 線を Alt+ドラッグで曲げている間の session ([`LinePlot::segment_at`] で始める)。確定は離したときに 1 回 (undo 1 段)。
#[derive(Clone, Copy, Debug)]
pub(crate) struct SegmentBend {
    /// 区間の終わりの点 (区間の形はこの点が持つ)。
    pub point: AutomationPointKey,
    pub bend: Bend,
}

/// 区間の形を書き込む (曲げるドラッグの確定と、Alt+ダブルクリックで直線へ戻す)。`next` が無ければ何もしない。
pub(crate) fn set_curve(ui: &mut Ui<'_, AppData>, point: AutomationPointKey, next: Option<AutomationCurve>) {
    if let Some(next) = next {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SetAutomationCurves(vec![AutomationCurveEdit { point, next }]));
        }));
    }
}
