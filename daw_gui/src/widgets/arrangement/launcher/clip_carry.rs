//! アレンジのクリップを、ランチャーのセルへ運ぶ。帯と Mixer の格子が、着地 (ゴーストと確定) を同じ 1 本 ([`ClipCarry::plan`])
//! で解く。

use super::carry::Landing;
use super::*;
use crate::handler::launcher_carry::CarryInto;
use common::model::spans_overlap;

/// 運んでいるクリップ 1 つ。
#[derive(Clone, Copy, Debug)]
struct Source {
    from: ArrangementClipRef,
    /// 運ぶ区間 (範囲で切った分だけ)。
    span: (f64, f64),
}

/// アレンジの (MIDI / オーディオ / オートメーションの) クリップの Move ドラッグ。
#[derive(Clone, Debug)]
pub(crate) struct ClipCarry {
    grabbed: ArrangementClipRef,
    /// グループの行の帯を掴んだなら、そのグループ。子はそれぞれの行のセルになる (指した所から使うのはシーンだけ)。
    group: Option<u32>,
    sources: Vec<Source>,
    /// ポインタの位置。
    pub at: (f32, f32),
    pub mode: ClipCopyMode,
}

impl ClipCarry {
    /// 端を掴んだ resize は運べないので `None`。
    #[must_use]
    pub(in crate::widgets::arrangement) fn of(clips: Option<&ClipDragSession>, lanes: Option<&AutomationClipDragSession>) -> Option<Self> {
        let is_move = |kind| matches!(kind, ClipDragKind::Move);
        let source = |from, start: f64, len: f64| Source { from, span: (start, start + len) };
        if let Some(d) = clips.filter(|d| is_move(d.kind)) {
            let tracks = d.carried().map(|a| source(ArrangementClipRef::Track(a.key), a.start_beat, a.len_beats));
            // トラックの行に付いて動く分は、置く側が運ぶ (`automation_follows_clips`)。
            let lanes = d.automation_anchors.iter().filter(|a| !a.follow);
            let lanes = lanes.map(|a| source(ArrangementClipRef::Lane(a.key), a.start_beat, a.len_beats));
            let mode = ClipCopyMode::from_modifiers(d.last_ctrl, d.last_shift);
            return Some(Self { grabbed: d.grabbed, group: d.group, sources: tracks.chain(lanes).collect(), at: d.last_mouse, mode });
        }
        let d = lanes.filter(|d| is_move(d.kind))?;
        let lane = |a: &AutomationClipDragAnchor| source(ArrangementClipRef::Lane(a.key), a.start_beat, a.len_beats);
        let mode = ClipCopyMode::from_modifiers(d.last_ctrl, d.last_shift);
        Some(Self { grabbed: ArrangementClipRef::Lane(d.grabbed.key), group: None, sources: d.anchors().map(lane).collect(), at: d.last_mouse, mode })
    }

    /// セル `target` の上で離したときの着地先。面は `rows` = 自分の行の並びだけを渡す。
    ///
    /// 掴んだクリップの行が指した行へ行き、残りは相対の位置を保つ (掴んだクリップを置けないなら空。置けない行に当たる分は
    /// 運ばない)。同じ行のクリップは、開始拍の順に次のシーンへ並べる (ランチャーに時間軸は無いので、同じシーンへ落とすとどれかが
    /// 上書きになる)。
    ///
    /// オートメーションは、一緒に運ぶ持ち主のクリップと重なる分を、そのクリップのシーンへ入れる (クリップの頭とセルの頭を
    /// 揃える)。どのクリップとも重ならないものは、持ち主のクリップの後のシーンへ並べる。クリップと一緒に運ぶとき、掴んだのがそれなら、指した所はそれ
    /// (と、同じ時間に重なるほかの行の物) に譲り、残りは全部の行で 1 つずつ後へ回る。
    #[must_use]
    pub(crate) fn plan(&self, app: &AppData, rows: &[ArrangementRowKey], target: (ArrangementRowKey, u32)) -> Landing<ClipToCellDrop> {
        let mut out = Landing::default();
        let own_rows = self.own_rows();
        let (rows, aim) = if self.group.is_some() {
            (&own_rows[..], None)
        } else if let Some(aim) = out.aim(app, rows, (self.grabbed.row(), target.0), CarryInto::Cells) {
            (rows, Some(aim))
        } else {
            return out;
        };
        let mut sources: Vec<(Source, ArrangementRowKey)> = Vec::new();
        for row in rows {
            let mut on_row: Vec<Source> = self.sources.iter().filter(|s| s.from.row() == *row).copied().collect();
            let to = match &aim {
                Some(aim) => out.row(app, aim, *row),
                None => out.own_row(app, *row, CarryInto::Cells),
            };
            if let Some(to) = to.filter(|_| !on_row.is_empty()) {
                on_row.sort_by(|a, b| a.span.0.total_cmp(&b.span.0));
                sources.extend(on_row.into_iter().map(|s| (s, to)));
            }
        }
        let clips_of = |track: u32| sources.iter().map(|(s, _)| s).filter(move |s| s.from.row() == ArrangementRowKey::Track(track));
        let overlapped = |s: &Source| clips_of(track_of(s.from.row())).any(|c| spans_overlap(c.span, s.span));
        let is_lane = |s: &Source| matches!(s.from, ArrangementClipRef::Lane(_));
        // 掴んだのが、クリップと一緒に運ぶ、持ち主のどのクリップとも重ならないオートメーションなら、それ。
        let with_clips = sources.iter().any(|(s, _)| !is_lane(s));
        let alone = |s: &&Source| with_clips && s.from == self.grabbed && is_lane(s) && !overlapped(s);
        let lead = sources.iter().map(|(s, _)| s).find(alone).map(|s| s.span);
        // 行 1 本の並び: 掴んだ物と重なる最初の 1 つは指したシーン、ほかは `base` から順に。
        let number = |on_row: Vec<Source>, mut lead: Option<(f64, f64)>, base: usize| -> Vec<(Source, usize)> {
            let mut next = base;
            let place = |s: Source| {
                if lead.take_if(|lead| spans_overlap(*lead, s.span)).is_some() {
                    return (s, 0);
                }
                next += 1;
                (s, next - 1)
            };
            on_row.into_iter().map(place).collect()
        };
        let first = usize::from(lead.is_some());
        let mut push = |from, span, to_row, after: usize| {
            #[allow(clippy::cast_possible_truncation)]
            let to_scene_index = target.1.saturating_add(after as u32);
            if !app.cell_is_recording(crate::view::launcher_bridge::row_of(to_row), to_scene_index as usize) {
                out.items.push(ClipToCellDrop { from, span, to_row, to_scene_index });
            }
        };
        for row in rows {
            let Some(&(_, to)) = sources.iter().find(|(s, _)| s.from.row() == *row) else { continue };
            let clips = number(clips_of(track_of(*row)).copied().collect(), lead, first);
            let ArrangementRowKey::Lane(_) = row else {
                clips.iter().for_each(|(s, n)| push(s.from, s.span, to, *n));
                continue;
            };
            let on_row = || sources.iter().map(|(s, _)| s).filter(|s| s.from.row() == *row);
            for (clip, n) in &clips {
                if let Some(s) = on_row().find(|s| spans_overlap(clip.span, s.span)) {
                    push(s.from, clip.span, to, *n);
                }
            }
            let after = clips.iter().map(|(_, n)| n + 1).max().unwrap_or(0).max(first);
            // 指したシーンを持ち主のクリップが取っていれば、重ならない分は後へ並べる (同じセルに 2 つ入れない)。
            let lead = lead.filter(|_| clips.iter().all(|(_, n)| *n > 0));
            for (s, n) in number(on_row().filter(|s| !overlapped(s)).copied().collect(), lead, after) {
                push(s.from, s.span, to, n);
            }
        }
        out
    }

    /// グループの行の帯を運んでいるなら、そのグループ。
    #[must_use]
    pub(crate) fn grabbed_group(&self) -> Option<u32> {
        self.group
    }

    /// 運んでいるものの行 (重複なし)。
    fn own_rows(&self) -> Vec<ArrangementRowKey> {
        let mut rows = Vec::new();
        for s in &self.sources {
            if !rows.contains(&s.from.row()) {
                rows.push(s.from.row());
            }
        }
        rows
    }

    /// 帯を運んだ先のまとめセル `(行, シーンの位置)`。離した後はここを選ぶ (畳んだグループの子を選ぶと、見えない行に焦点が移る)。
    #[must_use]
    pub(crate) fn group_lands_at(&self, drops: &[ClipToCellDrop]) -> Option<(ArrangementRowKey, u32)> {
        let first = drops.iter().map(|d| d.to_scene_index).min()?;
        Some((ArrangementRowKey::Track(self.group?), first))
    }

    /// ゴーストの位置。帯なら、グループの行にも出す。
    #[must_use]
    pub(crate) fn ghost_slots(&self, drops: &[ClipToCellDrop]) -> Vec<(ArrangementRowKey, u32)> {
        drops.iter().map(|d| (d.to_row, d.to_scene_index)).chain(self.group_lands_at(drops)).collect()
    }
}

const fn track_of(row: ArrangementRowKey) -> u32 {
    match row {
        ArrangementRowKey::Track(id) => id,
        ArrangementRowKey::Lane(k) => k.track,
    }
}
