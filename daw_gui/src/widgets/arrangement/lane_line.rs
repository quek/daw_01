//! automation レーンの線と点を描く: 普段の層、選択中の点、ドラッグの途中経過。
//!
//! ドラッグ中のクリップは、途中経過を重ねた [`EditedClip`] を cached の外で描く。cached の側はそのクリップの線と点を
//! 描かない (両方描くと、離すまで元の形との 2 重線になる)。

use super::point_drag::DraggedPoint;
use super::*;
use common::model::AutomationPoint;

impl LaneBody<'_> {
    /// クリップの塗りをレーンの面に重ねた、実際に見えている色。無効なレーンは塗りごと沈む。
    fn clip_bg(&self, clip: &ArrangementAutomationClip) -> Color {
        let (fill, _) = automation_clip_colors(self.lane, clip.color, self.style);
        automation_clip_eff_bg(fill, self.style)
    }

    /// 折れ線を、クリップの中だけに描く。
    fn stroke<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        clip: &ArrangementAutomationClip,
        line: &[(f32, f32)],
        color: Color,
        width: f32,
    ) {
        if line.len() >= 2 {
            let inside = self.clip_rect(clip).intersect(self.rect);
            hctx.push_lines(curve::line_batch(line, color, width, inside));
        }
    }

    pub(super) fn draw_line<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        clip: &ArrangementAutomationClip,
    ) {
        let line = self.plot(clip).line(&clip.points, self.window(clip));
        let ink = hctx.palette().ink_for(self.clip_bg(clip));
        self.stroke(hctx, clip, &line, ink, self.style.automation_curve_line_width_px);
    }

    /// `end` で終わる区間を、`accent` 寄りの読める色で太くなぞる。
    fn draw_accent<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        clip: &ArrangementAutomationClip,
        end: u32,
        accent: Color,
    ) {
        let line = self.plot(clip).line_to(&clip.points, end, self.window(clip));
        let color = automation_accent_on(hctx.palette(), self.clip_bg(clip), accent);
        self.stroke(hctx, clip, &line, color, self.style.automation_curve_line_width_px * 1.5);
    }

    pub(super) fn draw_points<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        clip: &ArrangementAutomationClip,
    ) {
        let ink = hctx.palette().ink_for(self.clip_bg(clip));
        // 縁は逆の極性にして、線から浮いた点に見せる。
        let look = (self.style.automation_point_radius_px, ink, hctx.palette().ink_for(ink));
        self.draw_dots(hctx, clip, look, 1.0, |_| true);
    }

    fn draw_selected_points<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        clip: &ArrangementAutomationClip,
        selected: &HashSet<AutomationPointKey>,
    ) {
        let key = self.clip_key(clip);
        let (fill, border) = automation_point_selected_colors(hctx.palette(), self.style);
        let look = (self.style.automation_point_radius_selected_px, fill, border);
        self.draw_dots(hctx, clip, look, 1.5, |p| selected.contains(&AutomationPointKey { clip: key, point: p.id }));
    }

    /// 窓の中の点のうち `include` が選ぶものを、丸で描く。クリップの端の点も欠けないように、切るのはレーンの端だけ。
    fn draw_dots<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        clip: &ArrangementAutomationClip,
        (r, fill, border): (f32, Color, Color),
        border_width: f32,
        include: impl Fn(&AutomationPoint) -> bool,
    ) {
        let plot = self.plot(clip);
        for p in clip.shown_points().filter(|p| include(p)) {
            let (x, y) = plot.at(p);
            if x + r < self.rect.x || x - r > self.rect.x + self.rect.w {
                continue;
            }
            hctx.push_rect(RectCommand {
                rect: Rect { x: x - r, y: y - r, w: r * 2.0, h: r * 2.0 },
                fill,
                border,
                border_width,
                radius: [r; 4],
                clip_rect: Some(self.rect),
            });
        }
    }
}

/// 点のドラッグで動く点の行き先。離す前の見た目と確定が同じものを使う。まだクリックのうちなら空。
pub(super) fn point_moves(f: &ArrangementFrame<'_>, pd: &PointDrag) -> Vec<MoveAutomationPointEntry> {
    let layout = LaneLayout::of(f);
    let find = |key: &AutomationPointKey| {
        let (body, clip) = layout.clip(key.clip)?;
        let p = clip.shown_points().find(|p| p.id == key.point)?;
        let (clip_start, clip_len, range) = (clip.start_beat, clip.len_beats, body.lane.range);
        Some(DraggedPoint { key: *key, beat: p.time_beat, clip_start, clip_len, value: p.value, range })
    };
    let Some((body, clip)) = layout.clip(pd.point.clip) else { return Vec::new() };
    let together: Vec<DraggedPoint> = pd.together(f.selected_automation_points).iter().filter_map(find).collect();
    pd.moves(&body.plot(clip), f.view.snap, &together)
}

/// ドラッグの途中経過を重ねたクリップ。
pub(super) struct EditedClip {
    pub key: AutomationClipKey,
    clip: ArrangementAutomationClip,
    /// 曲げている区間の、終わりの点。
    bent: Option<u32>,
}

/// いま線を曲げている / 点を動かしているクリップ。
pub(super) fn edited_clips(f: &ArrangementFrame<'_>, live: &LiveSessions) -> Vec<EditedClip> {
    let layout = LaneLayout::of(f);
    let mut edited: Vec<EditedClip> = Vec::new();
    if let Some(SegmentBend { point, bend }) = live.automation_segment_bend
        && let Some((_, clip)) = layout.clip(point.clip)
    {
        let mut clip = clip.clone();
        for p in clip.points.iter_mut().filter(|p| p.id == point.point) {
            p.curve = bend.curve;
        }
        edited.push(EditedClip { key: point.clip, clip, bent: Some(point.point) });
    }
    let moves = live.point_drag.map(|pd| point_moves(f, &pd)).unwrap_or_default();
    for key in moves.iter().map(|m| m.key.clip) {
        if edited.iter().any(|e| e.key == key) {
            continue;
        }
        let Some((_, clip)) = layout.clip(key) else { continue };
        let mut clip = clip.clone();
        point_drag::apply(&mut clip.points, key, &moves);
        edited.push(EditedClip { key, clip, bent: None });
    }
    edited
}

/// cached の外に描くもの: ドラッグ中のクリップ、Alt で曲げられる区間 (`bendable` で終わる) の強調、選択中の点。
pub(super) fn draw_overlays(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    edited: &[EditedClip],
    bendable: Option<AutomationPointKey>,
    selected: &HashSet<AutomationPointKey>,
) {
    if edited.is_empty() && bendable.is_none() && selected.is_empty() {
        return;
    }
    for body in LaneLayout::of(f).on_screen() {
        for clip in body.clips() {
            let key = body.clip_key(clip);
            let edit = edited.iter().find(|e| e.key == key);
            let clip = edit.map_or(clip, |e| &e.clip);
            let accent = match edit {
                Some(e) => e.bent.map(|end| (end, f.style.automation_curve_bend_preview_color)),
                None => {
                    let hovered = bendable.filter(|p| p.clip == key);
                    hovered.map(|p| (p.point, f.style.automation_curve_bend_hover_color))
                }
            };
            if edit.is_some() {
                body.draw_line(hctx, clip);
            }
            if let Some((end, color)) = accent {
                body.draw_accent(hctx, clip, end, color);
            }
            // 線を描き直した上に、点を戻す。
            if edit.is_some() || accent.is_some() {
                body.draw_points(hctx, clip);
            }
            body.draw_selected_points(hctx, clip, selected);
        }
    }
}
