//! オートメーションレーンの配置: どのレーンが画面のどこにあり、その中のクリップ・点・線がどこにあるか。
//!
//! 描画と当たり判定とドラッグが、同じ矩形と同じ写像 ([`LinePlot`]) を使うための 1 か所。

use super::curve::LinePlot;
use super::*;

/// 1 フレームぶんのレーンの配置。
#[derive(Clone, Copy)]
pub(super) struct LaneLayout<'a> {
    pub tracks: &'a [ArrangementTrack],
    /// `tracks` の行の上端。
    pub tops: &'a [f32],
    pub view: ArrangementView,
    pub header_pane: Rect,
    pub lanes: Rect,
    pub style: &'a ArrangementStyle,
}

/// 画面に開いているレーン 1 本。
#[derive(Clone, Copy)]
pub(super) struct LaneBody<'a> {
    pub track: u32,
    pub lane: &'a ArrangementAutomationLane,
    /// 左の見出し。
    pub header: Rect,
    /// クリップが並ぶ側。
    pub rect: Rect,
    pub view: ArrangementView,
    pub style: &'a ArrangementStyle,
}

impl<'a> LaneLayout<'a> {
    pub(super) fn of(f: &'a ArrangementFrame<'_>) -> Self {
        Self {
            tracks: &f.visible_tracks,
            tops: &f.tops,
            view: f.view,
            header_pane: f.header_pane,
            lanes: f.lanes,
            style: f.style,
        }
    }

    /// 開いているレーンを上から順に (画面の外のものも)。
    pub(super) fn bodies(self) -> impl Iterator<Item = LaneBody<'a>> {
        self.tracks.iter().zip(self.tops).flat_map(move |(t, top)| {
            let indent = f32::from(t.depth) * self.style.indent_px;
            let header = Rect {
                x: self.header_pane.x + indent,
                y: top + effective_track_row_h(t, self.view.track_row_h),
                w: (self.header_pane.w - indent).max(2.0),
                h: 0.0,
            };
            let mut bottom = header.y;
            visible_automation_lanes(t).map(move |(_, lane)| {
                let (y, h) = (bottom, f32::from(lane.height_px));
                bottom += h;
                LaneBody {
                    track: t.id,
                    lane,
                    header: Rect { y, h, ..header },
                    rect: Rect { x: self.lanes.x, y, w: self.lanes.w, h },
                    view: self.view,
                    style: self.style,
                }
            })
        })
    }

    /// [`Self::bodies`] のうち、縦に見えているもの。
    pub(super) fn on_screen(self) -> impl Iterator<Item = LaneBody<'a>> {
        let (top, bottom) = (self.lanes.y, self.lanes.y + self.lanes.h);
        self.bodies().filter(move |b| b.rect.y + b.rect.h >= top && b.rect.y <= bottom)
    }

    /// 縦の位置 `y` にあるレーン (見出しの上でも本体の上でも)。
    pub(super) fn at_y(self, y: f32) -> Option<LaneBody<'a>> {
        self.bodies().find(|b| (b.rect.y..b.rect.y + b.rect.h).contains(&y))
    }

    pub(super) fn lane(self, key: AutomationLaneKey) -> Option<LaneBody<'a>> {
        self.bodies().find(|b| b.key() == key)
    }

    /// クリップと、それが乗っているレーン。
    pub(super) fn clip(self, key: AutomationClipKey) -> Option<(LaneBody<'a>, &'a ArrangementAutomationClip)> {
        let body = self.lane(key.lane_key())?;
        Some((body, body.lane.clips.iter().find(|c| c.id == key.clip)?))
    }

    /// `pos` の点 ([`point_drag::point_at`])。隣のクリップの端の点とも重なるので、レーンの全部のクリップから選ぶ。
    pub(super) fn point_at(self, pos: (f32, f32), selected: &[AutomationPointKey]) -> Option<AutomationPointKey> {
        if !self.lanes.contains(pos.0, pos.1) {
            return None;
        }
        let body = self.at_y(pos.1)?;
        let shown = body.lane.clips.iter().flat_map(|clip| {
            let (key, plot) = (body.clip_key(clip), body.plot(clip));
            clip.shown_points().map(move |p| (AutomationPointKey { clip: key, point: p.id }, plot.at(p)))
        });
        point_drag::point_at(pos, shown, selected, self.style)
    }

    /// `pos` の線を掴む ([`LinePlot::segment_at`])。線はクリップの端で切れているので、`pos` のクリップの線だけを見る。
    pub(super) fn segment_at(self, pos: (f32, f32)) -> Option<SegmentBend> {
        if !self.lanes.contains(pos.0, pos.1) {
            return None;
        }
        let body = self.at_y(pos.1)?;
        let clip = body.clip_at(pos.0)?;
        body.plot(clip).segment_at(body.clip_key(clip), &clip.points, (0.0, clip.len_beats), pos, self.style)
    }

    /// `pos` のクリップと、そこを掴んだときの操作。
    ///
    /// 左右の端は、内外 `edge` px がリサイズ。短いクリップ (幅が `edge` の 2 倍以下) は内側が全部移動で、リサイズは外側だけ。
    /// 隣のクリップの外側と重なる所では、内側に居るクリップが勝つ (同じ側どうしなら近い端、同じ近さなら後ろに描いた方)。
    pub(super) fn clip_zone_at(
        self,
        pos: (f32, f32),
        edge: f32,
    ) -> Option<(LaneBody<'a>, &'a ArrangementAutomationClip, ClipDragKind)> {
        if !self.lanes.contains(pos.0, pos.1) {
            return None;
        }
        let body = self.at_y(pos.1)?;
        // (内側か, 端までの距離, クリップ, 操作)
        let mut best: Option<(bool, f32, &ArrangementAutomationClip, ClipDragKind)> = None;
        for clip in &body.lane.clips {
            let r = body.clip_rect(clip);
            let (from_left, from_right) = (pos.0 - r.x, r.x + r.w - pos.0);
            if !(r.y..r.y + r.h).contains(&pos.1) || from_left < -edge || from_right <= -edge {
                continue;
            }
            let inside = from_left >= 0.0 && from_right > 0.0;
            let long = r.w > edge * 2.0;
            let (kind, distance) = if from_left < 0.0 || (inside && long && from_left < edge) {
                (ClipDragKind::ResizeLeft, from_left.abs())
            } else if !inside || (long && from_right <= edge) {
                (ClipDragKind::ResizeRight, from_right.abs())
            } else {
                (ClipDragKind::Move, 0.0)
            };
            let wins = best.is_none_or(|(i, d, ..)| if i == inside { distance <= d } else { inside });
            if wins {
                best = Some((inside, distance, clip, kind));
            }
        }
        best.map(|(_, _, clip, kind)| (body, clip, kind))
    }

    /// `pos` が、レーンの下端の高さを変える帯の上なら、そのレーン。
    pub(super) fn splitter_at(self, pos: (f32, f32)) -> Option<LaneBody<'a>> {
        let handle = self.style.automation_lane_resize_handle_px;
        let across = (self.lanes.x..self.lanes.x + self.lanes.w).contains(&pos.0);
        let body = self.at_y(pos.1).filter(|_| across && handle > 0.0)?;
        (pos.1 >= body.rect.y + body.rect.h - handle).then_some(body)
    }
}

impl<'a> LaneBody<'a> {
    pub(super) fn key(&self) -> AutomationLaneKey {
        AutomationLaneKey { track: self.track, lane: self.lane.id }
    }

    pub(super) fn clip_key(&self, clip: &ArrangementAutomationClip) -> AutomationClipKey {
        AutomationClipKey { track: self.track, lane: self.lane.id, clip: clip.id }
    }

    /// 拍 `start` から `len` 拍のクリップの矩形。
    pub(super) fn span_rect(&self, start: f64, len: f64) -> Rect {
        automation_clip_rect(self.rect, self.view, start, len, self.style)
    }

    pub(super) fn clip_rect(&self, clip: &ArrangementAutomationClip) -> Rect {
        self.span_rect(clip.start_beat, clip.len_beats)
    }

    /// 横に見えているクリップ。
    pub(super) fn clips(&self) -> impl Iterator<Item = &'a ArrangementAutomationClip> {
        let body = *self;
        self.lane.clips.iter().filter(move |c| {
            let (from, to) = body.window(c);
            from < to
        })
    }

    /// 横の位置 `x` にあるクリップ。
    pub(super) fn clip_at(&self, x: f32) -> Option<&'a ArrangementAutomationClip> {
        self.lane.clips.iter().find(|c| {
            let r = self.clip_rect(c);
            (r.x..r.x + r.w).contains(&x)
        })
    }

    pub(super) fn px_per_beat(&self) -> f64 {
        f64::from(self.rect.w) / self.view.len_beats.max(1e-6)
    }

    /// 曲の拍 `start` を拍 0 とする、線を描く面。
    pub(super) fn plot_from(&self, start: f64) -> LinePlot {
        let band = self.span_rect(start, 0.0);
        let px_per_beat = self.px_per_beat();
        // 上端 / 下端の値の点の丸が、レーンの端で欠けないように空ける。
        let radius = self.style.automation_point_radius_selected_px + 1.0;
        let inset = (radius - self.style.automation_clip_v_pad_px).clamp(0.0, band.h * 0.25);
        LinePlot {
            range: self.lane.range,
            x0: f64::from(self.rect.x) + (start - self.view.start_beat) * px_per_beat,
            px_per_beat,
            top: band.y + inset,
            h: band.h - inset * 2.0,
        }
    }

    /// クリップの線を描く面 (点と同じく、拍 0 = クリップの左端)。
    pub(super) fn plot(&self, clip: &ArrangementAutomationClip) -> LinePlot {
        self.plot_from(clip.start_beat)
    }

    /// クリップのうち見えている範囲 (クリップの左端からの拍)。見えていなければ空 (始め >= 終わり)。
    pub(super) fn window(&self, clip: &ArrangementAutomationClip) -> (f64, f64) {
        // 線の太さぶんだけ外まで。
        let margin = 4.0 / self.px_per_beat();
        let from = self.view.start_beat - clip.start_beat;
        ((from - margin).max(0.0), (from + self.view.len_beats + margin).min(clip.len_beats))
    }
}
