//! オートメーションクリップのドラッグ (移動・複製・端のリサイズ)。
//!
//! 運んでいる間のゴーストと離したときの確定は、どちらも [`AutomationClipDragSession::targets`] から行き先を引く。

use super::curve::LinePlot;
use super::*;
use crate::event_range::RangeMoveMode;

/// ドラッグするクリップの、押したときの位置。
#[derive(Clone, Copy, Debug)]
pub(super) struct AutomationClipDragAnchor {
    pub key: AutomationClipKey,
    pub start_beat: f64,
    pub len_beats: f64,
}

/// ドラッグ 1 回ぶん。修飾キーは、押している間に見た最後の値を使う (離すフレームでは、キーを離した知らせが
/// マウスより先に届くことがある)。
#[derive(Clone, Debug)]
pub(super) struct AutomationClipDragSession {
    pub kind: ClipDragKind,
    /// 掴んだクリップ (スナップの基準)。
    pub grabbed: AutomationClipDragAnchor,
    /// 一緒に動く、選択中のほかのクリップ。
    pub others: Vec<AutomationClipDragAnchor>,
    pub anchor_mouse: (f32, f32),
    pub last_mouse: (f32, f32),
    pub last_alt: bool,
    pub last_ctrl: bool,
    pub last_shift: bool,
}

/// いま離したときの、クリップ 1 つの行き先。
pub(super) struct AutomationClipDragTarget<'a> {
    from: AutomationClipDragAnchor,
    body: LaneBody<'a>,
    start_beat: f64,
    len_beats: f64,
}

impl AutomationClipDragSession {
    pub(super) fn anchors(&self) -> impl Iterator<Item = &AutomationClipDragAnchor> {
        std::iter::once(&self.grabbed).chain(&self.others)
    }

    /// 1 つだけの移動は、指の下のレーンへ移せる。いくつかまとめてのときは、それぞれのレーンの中で横に動く
    /// (レーンは高さも中身も違うので、まとめての行き先は 1 つに決まらない)。
    pub(super) fn targets<'a>(&self, f: &'a ArrangementFrame<'_>) -> Vec<AutomationClipDragTarget<'a>> {
        let layout = LaneLayout::of(f);
        let moving = matches!(self.kind, ClipDragKind::Move);
        let edge = match self.kind {
            ClipDragKind::Move | ClipDragKind::ResizeLeft => self.grabbed.start_beat,
            ClipDragKind::ResizeRight => self.grabbed.start_beat + self.grabbed.len_beats,
        };
        let raw = f64::from(self.last_mouse.0 - self.anchor_mouse.0) * f.beat_per_px;
        let delta = f.view.snap.snap_delta_at_pivot(edge, raw, self.last_alt, f.zoom_x_px_per_beat);
        // 曲の頭で止まる (まとめて動かすとき、並びが崩れないように揃って)。
        let earliest = self.anchors().map(|a| a.start_beat).fold(f64::INFINITY, f64::min);
        let min_len = f.min_clip_len(self.last_alt);
        let under_pointer = (moving && self.others.is_empty()).then(|| layout.at_y(self.last_mouse.1)).flatten();
        self.anchors()
            .filter_map(|a| {
                let body = match under_pointer {
                    Some(body) => body,
                    None => layout.lane(a.key.lane_key())?,
                };
                let (start_beat, len_beats) = if moving {
                    (a.start_beat + delta.max(-earliest), a.len_beats)
                } else {
                    let (start, len) = resize_preview_start_len(a.start_beat, a.len_beats, self.kind, delta, min_len);
                    let (from, to) = self.room(a);
                    let (start, end) = (start.max(from), (start + len).min(to));
                    (start, end - start)
                };
                Some(AutomationClipDragTarget { from: *a, body, start_beat, len_beats })
            })
            .collect()
    }

    /// 端を伸ばせる範囲。一緒に端を動かすクリップどうしは、互いの手前で止まる (食い合わない)。
    fn room(&self, a: &AutomationClipDragAnchor) -> (f64, f64) {
        let (mut from, mut to) = (0.0_f64, f64::INFINITY);
        for other in self.anchors().filter(|o| o.key != a.key && o.key.lane_key() == a.key.lane_key()) {
            if other.start_beat > a.start_beat {
                to = to.min(other.start_beat.max(a.start_beat + a.len_beats));
            } else {
                from = from.max((other.start_beat + other.len_beats).min(a.start_beat));
            }
        }
        (from, to)
    }

    /// 離した: 動かしていなければ選択、動かしていれば行き先を確定する。
    pub(super) fn commit(&self, ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, response: &mut ArrangementResponse) {
        let moving = matches!(self.kind, ClipDragKind::Move);
        let (dx, dy) = (self.last_mouse.0 - self.anchor_mouse.0, self.last_mouse.1 - self.anchor_mouse.1);
        if moving && !self.last_alt && dx.abs() + dy.abs() < common::snap::CLICK_SLOP_PX {
            click(ui, f, response, self.grabbed.key, self.last_shift, self.last_ctrl);
            return;
        }
        let changed = self.targets(f).into_iter().filter(|t| {
            (t.start_beat - t.from.start_beat).abs() > 1e-6
                || (t.len_beats - t.from.len_beats).abs() > 1e-6
                || t.body.key() != t.from.key.lane_key()
        });
        let event = if moving {
            let drops: Vec<_> = changed
                .map(|t| AutomationClipDrop { from: t.from.key, to_lane: t.body.key(), start_beat: t.start_beat })
                .collect();
            let mode = RangeMoveMode::from_modifiers(self.last_ctrl, self.last_shift);
            (!drops.is_empty()).then_some(AppEvent::DropAutomationClips { drops, mode })
        } else {
            let deltas: Vec<_> = changed
                .map(|t| ResizeAutomationClipEntry { key: t.from.key, start_beat: t.start_beat, len_beats: t.len_beats })
                .collect();
            (!deltas.is_empty()).then_some(AppEvent::ResizeAutomationClips { deltas })
        };
        if let Some(event) = event {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
        }
    }

    pub(super) fn draw_ghosts(&self, hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>) {
        let mode = ClipCopyMode::from_modifiers(
            self.last_ctrl && matches!(self.kind, ClipDragKind::Move),
            self.last_shift,
        );
        for t in self.targets(f) {
            // 端のリサイズでは中身は動かない。
            let shift = if matches!(self.kind, ClipDragKind::Move) { t.start_beat - t.from.start_beat } else { 0.0 };
            draw_ghost(hctx, f, mode, t.from.key, t.body, (t.start_beat, t.len_beats), shift);
        }
    }
}

/// クリップを、離したら落ちる所に薄く描く。`shift` は中身が動く拍数。
///
/// 線は元のレーンの目盛の高さのまま (目盛の違うレーンへ落としても、線の形は変わらない)。
#[allow(clippy::too_many_arguments)]
fn draw_ghost(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    mode: ClipCopyMode,
    key: AutomationClipKey,
    body: LaneBody<'_>,
    (start, len): (f64, f64),
    shift: f64,
) {
    let (rect, style) = (body.span_rect(start, len), f.style);
    if rect.x + rect.w < f.lanes.x || rect.x > f.lanes.x + f.lanes.w {
        return;
    }
    let (fill, border) = launcher::carry::ghost_style(f.style, mode);
    hctx.push_rect(RectCommand {
        rect,
        fill,
        border,
        border_width: style.clip_selected_border_w,
        radius: [style.clip_radius; 4],
        clip_rect: Some(f.lanes),
    });
    // 下地 (クリップの色と塗り) が変わるので、線とバッジの色は重ねた後の色から決める。
    let ink = clip_ink_for(hctx.palette(), fill, style.automation_lane_bg);
    if let Some((from, clip)) = LaneLayout::of(f).clip(key) {
        let origin = clip.start_beat + shift;
        let plot = LinePlot { range: from.lane.range, ..body.plot_from(origin) };
        let line = plot.line(&clip.points, (start - origin, start - origin + len));
        let inside = rect.intersect(f.lanes);
        hctx.push_lines(curve::line_batch(&line, ink, style.automation_curve_line_width_px, inside));
    }
    let badge = match mode {
        ClipCopyMode::Move => return,
        ClipCopyMode::CloneLinked => "⇌",
        ClipCopyMode::CloneIndependent => "+",
    };
    let size = style.clip_clone_badge_size;
    if rect.w > size + 4.0 && rect.h > size + 2.0 {
        hctx.push_text(GlyphArea {
            text: Arc::from(badge),
            left: rect.x + 4.0,
            top: rect.y + 2.0,
            font_size: size,
            line_height: size * 1.2,
            color: ink,
            clip_rect: Some(rect.intersect(f.lanes)),
            ..GlyphArea::default()
        });
    }
}

/// 範囲の移動で一緒に動くオートメーションクリップの断片のゴースト (`docs/plan_range_selection.md` §6)。
///
/// `draw_drag_preview` (トラック行のクリップ断片) と対。断片は押したときに確定した `automation_anchors` で、
/// 確定 (`move_time_range`) が動かすものと同じ:
/// - 明示 lane 行の断片は横だけ動く (縦の `track_delta` に関与しない)。
/// - 追従 (`follow`) の断片は**同じトラックへ置くときだけ**動くので、縦に動かしている間は描かない。
///
/// 閉じている lane の断片は描かれない (確定では動く。見えない行のものは見えないままでよい)。
pub(super) fn draw_range_ghosts(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    nd: &ClipDragSession,
    beat_delta: f64,
    track_delta: i32,
) {
    if !matches!(nd.kind, ClipDragKind::Move) {
        return;
    }
    let mode = ClipCopyMode::from_modifiers(nd.last_ctrl, nd.last_shift);
    for a in nd.automation_anchors.iter().filter(|a| !a.follow || track_delta == 0) {
        let Some(body) = LaneLayout::of(f).lane(a.key.lane_key()) else { continue };
        // 曲頭より前へは出ない (`drag_preview_geometry` の Move と同じ clamp)。
        let start = (a.start_beat + beat_delta).max(0.0);
        draw_ghost(hctx, f, mode, a.key, body, (start, a.len_beats), start - a.start_beat);
    }
}

/// クリップを (動かさずに) クリックした。単独のドラッグと、範囲の移動 (`ClipDragSession` を名前帯から始めたもの) の
/// どちらで掴んでも、ここで同じように選ぶ。
///
/// Ctrl = 足し引き / Shift = アンカーからの長方形 (可視 lane 行 × 時間) / 修飾なし = それだけ。点の選択は消さない
/// (選択は面を跨いで共存でき、Delete / Copy / Cut の宛先は `edit_surface` の last-wins が決める)。
pub(super) fn click(
    ui: &mut Ui<'_, AppData>,
    f: &ArrangementFrame<'_>,
    response: &mut ArrangementResponse,
    key: AutomationClipKey,
    shift: bool,
    ctrl: bool,
) {
    let prev = f.selected_automation_clips.to_vec();
    let modifier = SelectModifier::from_modifiers(shift, ctrl);
    // 範囲表は Shift のときだけ組む (clip click と同じ理由)。
    let items = if modifier == SelectModifier::RangeFromAnchor {
        automation_clip_range_items(&f.visible_tracks)
    } else {
        Vec::new()
    };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        let anchor = app.cur.selection.automation_clip_anchor;
        let next = modifier.resolve(&prev, key, || range_block(&items, anchor?, key));
        if next != prev {
            app.handle_event(AppEvent::SelectAutomationClips(next));
        }
        if modifier.updates_anchor() {
            app.cur.selection.automation_clip_anchor = Some(key);
        }
    }));
    response.selection_changed = true;
}
