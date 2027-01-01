//! グループの行に重ねる、子のクリップの帯。セッションビューのまとめセルの縞と対になる。
//!
//! 帯は、アレンジにクリップを持つ子孫トラックごとに 1 段 (純粋なグループの行だけ。畳んでいても開いていても出す)。グループ自身の
//! クリップはその手前に描き、当たり判定も先に取る。
//!
//! 帯はどこを掴んでも移動 (名前を載せないので、低くて名前帯だけになったクリップと同じ)。運ぶのは [`Block`] = 掴んだ拍に重なる
//! クリップと、そこから重なりでつながるクリップ全部。動かせるのは範囲だけ (`docs/plan_range_selection.md` §6) なので、
//! 掴んだ拍に重なるものだけの範囲にすると、半端に重なる隣のクリップが途中で切れる。

use super::launcher::carry::ghost_style;
use super::span::beat_span_x;
use super::*;
use daw_ui_core::theme::contrast_ratio;
use common::model::{LaneRef, Song, TimeSelection, at_or_after};

/// 純粋なグループの id → 帯を出す子孫 (`ArrangementFrame::tracks` の index、曲の順)。
pub(super) type GroupMembers = HashMap<u32, Vec<usize>>;

pub(super) fn members(song: &Song, tracks: &[ArrangementTrack]) -> GroupMembers {
    let with_clips = |group: u32| -> Vec<usize> {
        let index = |id: u32| tracks.iter().position(|t| t.id == id && !t.clips.is_empty());
        song.group_cell_tracks(group).filter_map(|t| index(t.id)).collect()
    };
    let pure = tracks.iter().map(|t| t.id).filter(|id| song.track_is_pure_group(*id));
    pure.map(|id| (id, with_clips(id))).collect()
}

/// 重なりでつながるクリップの並び `(区間, [(段, クリップ)])`。
type Linked<'f> = ((f64, f64), Vec<(usize, ClipKey, &'f ClipView)>);

/// 見えているグループの行 1 つ。
struct BarRow<'f> {
    /// グループのトラック。
    track: &'f ArrangementTrack,
    top: f32,
    h: f32,
    members: Vec<&'f ArrangementTrack>,
}

impl<'f> BarRow<'f> {
    /// 上から `slot` 段目の帯の、`start` 拍から `len` 拍分。
    fn rect(&self, f: &ArrangementFrame<'_>, slot: usize, (start, len): (f64, f64)) -> Rect {
        let beat_to_px = f64::from(f.lanes.w) / f.view.len_beats.max(1e-6);
        let (x, w) = beat_span_x(f.lanes.x, start - f.view.start_beat, len, beat_to_px, f.lanes);
        let inner = (self.h - CLIP_V_PAD_PX * 2.0).max(2.0);
        #[allow(clippy::cast_precision_loss)]
        let edge = |i: usize| (self.top + CLIP_V_PAD_PX + inner * i as f32 / self.members.len() as f32).round();
        // 隣り合うクリップの切れ目が見えるように、右を 1px 空ける。
        Rect { x, y: edge(slot), w: (w - 1.0).max(1.0), h: (edge(slot + 1) - edge(slot)).max(1.0) }
    }

    /// `(段, クリップ)` を上の段から。
    fn clips(&self) -> impl Iterator<Item = (usize, ClipKey, &'f ClipView)> + '_ {
        self.members.iter().copied().enumerate().flat_map(|(slot, t): (usize, &'f ArrangementTrack)| {
            t.clips.iter().map(move |c| (slot, ClipKey { track_id: t.id, clip_id: c.id }, c))
        })
    }
}

fn rows<'f>(f: &'f ArrangementFrame<'_>) -> impl Iterator<Item = BarRow<'f>> {
    f.visible_tracks.iter().zip(&f.tops).filter_map(|(t, &top)| {
        let members: Vec<_> = f.group_members.get(&t.id)?.iter().filter_map(|&i| f.tracks.get(i)).collect();
        let h = effective_track_row_h(t, f.view.track_row_h);
        let on_screen = top + h >= f.lanes.y && top <= f.lanes.y + f.lanes.h;
        (on_screen && !members.is_empty()).then_some(BarRow { track: t, top, h, members })
    })
}

fn span(c: &ClipView) -> (f64, f64) {
    (c.start_beat, c.start_beat + c.len_beats)
}

/// 帯を掴むと一緒に動く、子のクリップの塊。
pub(super) struct Block {
    pub group: u32,
    pub span: (f64, f64),
    /// トラックの並び順。
    pub clips: Vec<ClipKey>,
    /// ポインタにいちばん近い帯のクリップ。
    pub under: ClipKey,
}

impl Block {
    pub(super) fn tracks(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.clips.iter().map(|k| k.track_id).collect();
        ids.dedup();
        ids
    }

    /// `beat` 拍を掴んだとき、動かすのはいまの範囲か: 塊のトラックが全部範囲に入っていて、塊の全部に掛かっているか、範囲の中を
    /// 掴んだ。塊の一部だけに掛かる範囲も、その中を掴めば、範囲で切った中身が動く (クリップの見出しと同じ)。
    pub(super) fn is_carried_by(&self, sel: &TimeSelection, beat: f64) -> bool {
        let covers = at_or_after(self.span.0, sel.start_beat) && at_or_after(sel.end_beat, self.span.1);
        (covers || (sel.start_beat..sel.end_beat).contains(&beat))
            && self.tracks().iter().all(|id| sel.has_lane(LaneRef::Track(*id)))
    }
}

/// `(x, y)` の帯の塊。グループの行でないか、その拍に子のクリップが無ければ `None`。グループ自身のクリップ (`clip_hit`) は
/// 呼ぶ側が先に見る。
pub(super) fn block_at(f: &ArrangementFrame<'_>, (x, y): (f32, f32)) -> Option<Block> {
    if !f.lanes.contains(x, y) {
        return None;
    }
    let row = rows(f).find(|r| y >= r.top && y < r.top + r.h)?;
    let beat = px_to_beat(x, f.lanes.x, f.lanes.w, f.view);
    let mut by_start: Vec<_> = row.clips().collect();
    by_start.sort_by(|a, b| a.2.start_beat.total_cmp(&b.2.start_beat));
    let mut blocks: Vec<Linked<'_>> = Vec::new();
    for item in by_start {
        let (start, end) = span(item.2);
        match blocks.last_mut().filter(|(reach, _)| !at_or_after(start, reach.1)) {
            Some((reach, block)) => {
                reach.1 = reach.1.max(end);
                block.push(item);
            }
            None => blocks.push(((start, end), vec![item])),
        }
    }
    // 1px に満たないクリップも帯は 1px で描くので、描いた幅で当てる (拍で当たる塊があれば、そちらが先)。
    let px = f.beat_per_px;
    let hits = |(start, end): (f64, f64), min_len: f64| beat >= start && beat < end.max(start + min_len);
    let at = blocks.iter().position(|(reach, _)| hits(*reach, 0.0)).or_else(|| blocks.iter().rposition(|(reach, _)| hits(*reach, px)))?;
    let (reach, mut block) = blocks.swap_remove(at);
    let distance = |slot: usize, c: &ClipView| {
        let r = row.rect(f, slot, (c.start_beat, c.len_beats));
        (r.y + r.h * 0.5 - y).abs()
    };
    let here = block.iter().filter(|(_, _, c)| hits(span(c), px));
    let under = here.min_by(|a, b| distance(a.0, a.2).total_cmp(&distance(b.0, b.2)))?.1;
    block.sort_by_key(|(slot, ..)| *slot);
    Some(Block { group: row.track.id, span: reach, clips: block.iter().map(|(_, key, _)| *key).collect(), under })
}

/// 帯の (動かさない) クリック: 塊のクリップを全部選ぶ ([`AppData::select_clip_block`])。帯に当たらなければ `false`。
pub(super) fn click(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, pos: (f32, f32), (ctrl, shift): (bool, bool)) -> bool {
    let Some(block) = block_at(f, pos) else { return false };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.select_clip_block(block.clips, (ctrl, shift));
        app.follow_clicked_clip(crate::event_launcher::LauncherCellKey::Track(block.under));
    }));
    true
}

/// 帯のダブルクリック: 指した帯のクリップを開く。帯に当たらなければ `false`。
pub(super) fn double_click(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, pos: (f32, f32)) -> bool {
    let Some(block) = block_at(f, pos) else { return false };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        if let Some(target) = live_clip_key(app, block.under) {
            app.open_arranged_clip(target);
        }
    }));
    true
}

/// トラック `id` の行 (見えている行の index)。畳まれて見えなければ、見えているいちばん近い親グループの行。
pub(super) fn shown_row(f: &ArrangementFrame<'_>, id: u32) -> Option<usize> {
    let parent = |id: &u32| f.tracks.iter().find(|t| t.id == *id).and_then(|t| t.parent_id);
    std::iter::successors(Some(id), parent)
        .take(64)
        .find_map(|id| f.visible_tracks.iter().position(|t| t.id == id))
}

/// 帯の絵を決めるもの全部 (`viewport_key` の材料)。畳んだ子は `visible_tracks` に居ないので、行の側の鍵には入らない。
pub(super) fn cache_key(f: &ArrangementFrame<'_>) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let selected: HashSet<ClipKey> = f.selected_clips.iter().copied().collect();
    for row in rows(f) {
        (row.track.id, row.members.len()).hash(&mut h);
        for (slot, key, c) in row.clips() {
            let color = c.color.map(|c| [c.r, c.g, c.b, c.a].map(f32::to_bits));
            (slot, c.start_beat.to_bits(), c.len_beats.to_bits(), color, c.muted, selected.contains(&key)).hash(&mut h);
        }
    }
    h.finish()
}

/// 帯を描く (cached の中。グループ自身のクリップより先に呼ぶ)。選んでいるクリップには枠を付ける: 畳んでいると、選ばれた子を
/// 示せるのはここだけ。
pub(super) fn draw(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>) {
    let selected: HashSet<ClipKey> = f.selected_clips.iter().copied().collect();
    for row in rows(f) {
        let mut rings = Vec::new();
        for (slot, key, c) in row.clips() {
            let r = row.rect(f, slot, (c.start_beat, c.len_beats));
            if !in_lanes(f, r) {
                continue;
            }
            push_filled_rect(hctx, r, clip_effective_fill(c, TrackKind::Audio, f.style));
            if selected.contains(&key) {
                rings.push(r);
            }
        }
        // 段が 1px に潰れると隣の段と重なるので、枠は帯を全部描いてから。
        rings.into_iter().for_each(|r| push_ring(hctx, f, r));
        // グループ自身のクリップが半透明 (ミュート) でも、後ろの帯を透かさない。名前や波形の色は、レーンの地の上で読めるように選ばれる。
        for c in &row.track.clips {
            let r = clip_to_rect(row.top, row.h, c, f.view, f.lanes);
            if clip_effective_fill(c, row.track.kind, f.style).a < 1.0 && in_lanes(f, r) {
                let video = matches!(row.track.kind, TrackKind::Video);
                push_filled_rect(hctx, r, if video { f.style.track_background_video } else { f.style.bg });
            }
        }
    }
}

fn in_lanes(f: &ArrangementFrame<'_>, r: Rect) -> bool {
    r.x + r.w >= f.lanes.x && r.x <= f.lanes.x + f.lanes.w
}

/// 選んでいる帯の枠。明線と暗線の 2 本なのはクリップの枠と同じで、帯の色が残るように細さに合わせる。
fn push_ring(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>, r: Rect) {
    let style = f.style;
    let w = if r.h >= style.clip_selected_border_w * 8.0 { style.clip_selected_border_w } else { 1.0 };
    if r.h >= w * 6.0 {
        ring_rects(r, style, w, 0.0, Some(f.lanes)).for_each(|rect| hctx.push_rect(rect));
        return;
    }
    if r.h < 2.0 {
        // 線を引く余地も無い: 塗り替える。明線と暗線のうち、レーンの地に対して目立つ方。
        let against = |c: &Color| contrast_ratio(*c, style.bg);
        let inks = [style.clip_selected_border, style.clip_selected_border_inner];
        let ink = inks.into_iter().max_by(|a, b| against(a).total_cmp(&against(b)));
        push_filled_rect(hctx, r, ink.unwrap_or(style.clip_selected_border));
        return;
    }
    let line = (r.h / 4.0).min(1.0);
    push_filled_rect(hctx, Rect { h: line, ..r }, style.clip_selected_border);
    push_filled_rect(hctx, Rect { y: r.y + r.h - line, h: line, ..r }, style.clip_selected_border_inner);
}

/// 運んでいる間、グループの行に出すゴースト。帯を掴んだなら全部、ほかの行を掴んだなら、畳まれて行の無い子の分 (見えている行の
/// ゴーストは `draw_drag_preview`)。
pub(super) fn draw_ghosts(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    nd: &ClipDragSession,
    (beat_delta, track_delta): (f64, i32),
    min_len: f64,
) {
    if track_delta != 0 || (nd.group.is_none() && nd.hidden.is_empty()) {
        return;
    }
    let shown = nd.anchors.iter().filter(|_| nd.group.is_some());
    let carried: HashMap<ClipKey, &ClipDragAnchor> = shown.chain(&nd.hidden).map(|a| (a.key, a)).collect();
    let (_, border) = ghost_style(f.style, ClipCopyMode::from_modifiers(nd.last_ctrl && matches!(nd.kind, ClipDragKind::Move), nd.last_shift));
    for row in rows(f) {
        for (slot, key, c) in row.clips() {
            let Some(a) = carried.get(&key) else { continue };
            let (start, len, _) = draw::drag_preview_geometry(**a, nd.kind, beat_delta, 0, min_len);
            let rect = row.rect(f, slot, (start, len));
            if !in_lanes(f, rect) {
                continue;
            }
            let fill = clip_effective_fill(c, TrackKind::Audio, f.style);
            hctx.push_rect(RectCommand {
                rect,
                fill: fill.with_alpha(fill.a * DRAG_PREVIEW_FILL_ALPHA),
                border,
                border_width: 1.0,
                radius: [0.0; 4],
                clip_rect: Some(f.lanes),
            });
        }
    }
}
