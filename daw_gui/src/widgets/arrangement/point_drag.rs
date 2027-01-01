//! オートメーションの点を掴む・動かす・選ぶ (レーンと Automation Editor で共通)。

use common::model::{AutomationClipKey, AutomationPoint, AutomationPointKey, ParamRange, sort_automation_points};
use common::snap::{CLICK_SLOP_PX, SnapConfig};
use daw_ui_core::{Edit, NearestHit, Ui};
use daw_ui_platform::Modifiers;

use super::ArrangementStyle;
use super::curve::LinePlot;
use crate::widgets::release_rewind::{RewindAxes, accept_release_pos};
use crate::app::{AppData, AppEvent, MoveAutomationPointEntry};
use crate::widgets::select_modifier::{SelectModifier, range_ordered};

/// `pos` の点。当たりは丸の半径の 2 倍まで。隣の点と重なるので、いちばん近い 1 点を返す ([`NearestHit`])。同じ距離なら
/// 上に描いた点: 選択中の点 (`selected`) は、選んでいない点の上に描く。`shown` は見えている点と、その画面の位置。
pub(crate) fn point_at(
    pos: (f32, f32),
    shown: impl Iterator<Item = (AutomationPointKey, (f32, f32))>,
    selected: &[AutomationPointKey],
    style: &ArrangementStyle,
) -> Option<AutomationPointKey> {
    let reach = style.automation_point_radius_px.max(2.0) * 2.0;
    let near = shown.map(|(key, (x, y))| (key, (pos.0 - x).hypot(pos.1 - y)));
    let mut near: Vec<_> = near.filter(|(_, distance)| *distance <= reach).collect();
    near.sort_by_key(|(key, _)| selected.contains(key));
    near.into_iter().collect::<NearestHit<_>>().best().map(|(key, _)| key)
}

/// 一緒に動く点 1 つ。
#[derive(Clone, Copy, Debug)]
pub(crate) struct DraggedPoint {
    pub key: AutomationPointKey,
    /// クリップの左端からの拍。
    pub beat: f64,
    /// クリップの左端の曲の拍と、クリップの長さ。
    pub clip_start: f64,
    pub clip_len: f64,
    pub value: f64,
    /// 値の目盛。
    pub range: ParamRange,
}

/// 点を掴んでいる間の session。確定は離したときに 1 回 ([`Self::commit`])。それまでの見た目は、毎フレーム
/// [`Self::moves`] を解き直して [`apply`] で重ねる。
#[derive(Clone, Copy, Debug)]
pub(crate) struct PointDrag {
    /// 掴んだ点。選択に入っていれば、選択中の点が一緒に動く。
    pub point: AutomationPointKey,
    pub anchor_mouse: (f32, f32),
    pub last_mouse: (f32, f32),
    last_alt: bool,
    /// 押したときの修飾キー。短いクリックで終わったときの選び方 (足す / 範囲) に使う。
    start_modifiers: Modifiers,
}

impl PointDrag {
    pub(crate) fn grab(point: AutomationPointKey, pos: (f32, f32), modifiers: Modifiers) -> Self {
        Self { point, anchor_mouse: pos, last_mouse: pos, last_alt: modifiers.alt, start_modifiers: modifiers }
    }

    /// 指が `pos` に来た。離したフレームは修飾キーが先に変わり、位置が押した所へ巻き戻ることがある。
    pub(crate) fn follow(&mut self, pos: (f32, f32), alt: bool, is_release: bool) {
        if accept_release_pos(is_release, RewindAxes::BothExact { cur: pos, anchor: self.anchor_mouse }) {
            self.last_mouse = pos;
        }
        if !is_release {
            self.last_alt = alt;
        }
    }

    fn moved_px(&self) -> (f32, f32) {
        (self.last_mouse.0 - self.anchor_mouse.0, self.last_mouse.1 - self.anchor_mouse.1)
    }

    /// まだクリックのうちか (手ぶれ)。
    pub(crate) fn is_click(&self) -> bool {
        let (dx, dy) = self.moved_px();
        dx.abs() + dy.abs() < CLICK_SLOP_PX
    }

    /// 一緒に動く点。
    pub(crate) fn together<'a>(&'a self, selected: &'a [AutomationPointKey]) -> &'a [AutomationPointKey] {
        if selected.contains(&self.point) { selected } else { std::slice::from_ref(&self.point) }
    }

    /// `together` (掴んだ点を含む) の行き先。まだクリックのうちなら空。`plot` は掴んだ点のクリップの面。
    ///
    /// 掴んだ点を格子に合わせ、そのずれを全部の点に掛ける。どれか 1 つがクリップや値の端に着いたら全部がそこで
    /// 止まるので、点どうしの間隔と高さの差は変わらない。
    #[must_use]
    pub(crate) fn moves(
        &self,
        plot: &LinePlot,
        snap: SnapConfig,
        together: &[DraggedPoint],
    ) -> Vec<MoveAutomationPointEntry> {
        let Some(grabbed) = together.iter().find(|p| p.key == self.point).filter(|_| !self.is_click()) else {
            return Vec::new();
        };
        let (dx, dy) = self.moved_px();
        #[allow(clippy::cast_possible_truncation)]
        let zoom = plot.px_per_beat as f32;
        let (pivot, raw) = (grabbed.clip_start + grabbed.beat, f64::from(dx) / plot.px_per_beat);
        let mut beats = snap.snap_delta_at_pivot(pivot, raw, self.last_alt, zoom);
        let mut rise = -f64::from(dy) / f64::from(plot.h.max(1.0));
        let (mut left, mut right) = (f64::NEG_INFINITY, f64::INFINITY);
        let (mut down, mut up) = (f64::NEG_INFINITY, f64::INFINITY);
        for p in together {
            let height = p.range.height(p.value);
            (left, right) = (left.max(-p.beat), right.min(p.clip_len - p.beat));
            (down, up) = (down.max(-height), up.min(1.0 - height));
        }
        beats = beats.max(left).min(right);
        rise = rise.max(down).min(up);
        let moved = together.iter().map(|p| MoveAutomationPointEntry {
            key: p.key,
            time_beat: p.beat + beats,
            // 横に動かしただけなら、目盛との往復の丸めで値を変えない。
            value: if rise == 0.0 { p.value } else { p.range.value_at_height(p.range.height(p.value) + rise) },
        });
        moved.collect()
    }

    /// 離した。動かしていれば行き先 (`moves`) を書き込み、短いクリックなら選ぶ: Ctrl = 足し引き / Shift = アンカーから
    /// (同じクリップの中の、時間の順) / 修飾なし = それだけ (r.md #35)。`shown` は掴んだ点のクリップの、見えている点。
    ///
    /// クリップの選択は消さない (選択は面を跨いで共存でき、宛先は `edit_surface` の last-wins が決める)。
    pub(crate) fn commit<'a>(
        &self,
        ui: &mut Ui<'_, AppData>,
        moves: Vec<MoveAutomationPointEntry>,
        shown: impl Iterator<Item = &'a AutomationPoint>,
    ) {
        if !moves.is_empty() {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::MoveAutomationPoints(moves));
            }));
        }
        // Alt+クリックは押したときに点を消している。
        if !self.is_click() || self.last_alt {
            return;
        }
        let pressed = self.point;
        let modifier = SelectModifier::from_modifiers(self.start_modifiers.shift, self.start_modifiers.ctrl);
        let order: Vec<_> = shown.map(|p| AutomationPointKey { point: p.id, ..pressed }).collect();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            let selection = &mut app.cur.selection;
            // アンカーが別のクリップに居るときは、修飾なしと同じになる。
            let anchor = selection.automation_point_anchor.filter(|a| a.clip == pressed.clip);
            let next = modifier.resolve(&selection.selected_automation_points, pressed, || {
                range_ordered(&order, anchor?, pressed)
            });
            if modifier.updates_anchor() {
                selection.automation_point_anchor = Some(pressed);
            }
            app.handle_event(AppEvent::SelectAutomationPoints(next));
        }));
    }
}

/// `moves` のうち `clip` の点のぶんを `points` に当て、時刻の昇順に並べ直す (離す前の見た目)。
pub(crate) fn apply(points: &mut [AutomationPoint], clip: AutomationClipKey, moves: &[MoveAutomationPointEntry]) {
    for p in points.iter_mut() {
        if let Some(m) = moves.iter().find(|m| m.key == AutomationPointKey { clip, point: p.id }) {
            (p.time_beat, p.value) = (m.time_beat, m.value);
        }
    }
    sort_automation_points(points);
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIP: AutomationClipKey = AutomationClipKey { track: 1, lane: 1, clip: 1 };
    const UNIT: ParamRange = ParamRange::Linear { lo: 0.0, hi: 1.0 };

    /// 曲の頭から 8 拍のクリップの、0..=1 の目盛の点 `(拍, 値)`。id は 1 から並びの順。
    fn points(at: &[(f64, f64)]) -> Vec<DraggedPoint> {
        let point = |(id, (beat, value)): (u32, &(f64, f64))| DraggedPoint {
            key: AutomationPointKey { clip: CLIP, point: id },
            beat: *beat,
            clip_start: 0.0,
            clip_len: 8.0,
            value: *value,
            range: UNIT,
        };
        (1..).zip(at).map(point).collect()
    }

    /// 1 拍 100px、高さ 100px、1/4 拍の格子で、id `grabbed` の点を `(dx, dy)` だけ動かしたときの、点ごとの (拍, 値)。
    fn drag(grabbed: u32, (dx, dy): (f32, f32), alt: bool, together: &[DraggedPoint]) -> Vec<(f64, f64)> {
        let mode = common::snap::SnapMode::Straight { div: 16 };
        let snap = SnapConfig { enabled: true, mode, ..SnapConfig::OFF };
        let plot = LinePlot { range: UNIT, x0: 0.0, px_per_beat: 100.0, top: 0.0, h: 100.0 };
        let modifiers = Modifiers { alt, ..Modifiers::empty() };
        let mut drag = PointDrag::grab(AutomationPointKey { clip: CLIP, point: grabbed }, (50.0, 50.0), modifiers);
        drag.follow((50.0 + dx, 50.0 + dy), alt, false);
        drag.moves(&plot, snap, together).iter().map(|m| (m.time_beat, m.value)).collect()
    }

    fn assert_near(got: &[(f64, f64)], want: &[(f64, f64)]) {
        let near = |a: &(f64, f64), b: &(f64, f64)| (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-6;
        assert!(got.len() == want.len() && got.iter().zip(want).all(|(a, b)| near(a, b)), "{got:?} ≠ {want:?}");
    }

    /// 1 点でも端に着いたら全部がそこで止まり、間隔も高さの差も変わらない。
    #[test]
    fn a_group_stops_together_at_the_edge() {
        let group = points(&[(1.0, 0.9), (2.0, 0.5), (7.0, 0.1)]);
        assert_near(&drag(2, (300.0, -50.0), false, &group), &[(2.0, 1.0), (3.0, 0.6), (8.0, 0.2)]);
        assert_near(&drag(2, (-300.0, 50.0), false, &group), &[(0.0, 0.8), (1.0, 0.4), (6.0, 0.0)]);
    }

    /// 縦に動かしただけでは、格子から外れた点の拍は変わらない。横に動かせば格子へ乗る。Alt では手ぶれも含めてそのまま。
    #[test]
    fn a_vertical_drag_keeps_the_beat() {
        let off_grid = points(&[(1.1, 0.5)]);
        assert_near(&drag(1, (3.0, -20.0), false, &off_grid), &[(1.1, 0.7)]);
        assert_near(&drag(1, (30.0, 0.0), false, &off_grid), &[(1.5, 0.5)]);
        assert_near(&drag(1, (3.0, -20.0), true, &off_grid), &[(1.13, 0.7)]);
        assert_near(&drag(1, (2.0, 1.0), true, &off_grid), &[]);
    }
}
