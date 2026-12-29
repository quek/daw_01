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
            let tracks = d.anchors.iter().map(|a| source(ArrangementClipRef::Track(a.key), a.start_beat, a.len_beats));
            // トラックの行に付いて動く分は、置く側が運ぶ (`automation_follows_clips`)。
            let lanes = d.automation_anchors.iter().filter(|a| !a.follow);
            let lanes = lanes.map(|a| source(ArrangementClipRef::Lane(a.key), a.start_beat, a.len_beats));
            let mode = ClipCopyMode::from_modifiers(d.last_ctrl, d.last_shift);
            return Some(Self { grabbed: d.grabbed, sources: tracks.chain(lanes).collect(), at: d.last_mouse, mode });
        }
        let d = lanes.filter(|d| is_move(d.kind))?;
        let lane = |a: &AutomationClipDragAnchor| source(ArrangementClipRef::Lane(a.key), a.start_beat, a.len_beats);
        let mode = ClipCopyMode::from_modifiers(d.last_ctrl, d.last_shift);
        Some(Self { grabbed: ArrangementClipRef::Lane(d.grabbed.key), sources: d.anchors().map(lane).collect(), at: d.last_mouse, mode })
    }

    /// セル `target` の上で離したときの着地先。面は `rows` = 自分の行の並びだけを渡す。
    ///
    /// 掴んだクリップの行が指した行へ行き、残りは相対の位置を保つ (掴んだクリップを置けないなら空。置けない行に当たる分は
    /// 運ばない)。同じ行のクリップは、開始拍の順に次のシーンへ並べる (ランチャーに時間軸は無いので、同じシーンへ落とすとどれかが
    /// 上書きになる)。
    ///
    /// オートメーションは、一緒に運ぶ持ち主のクリップと重なる分を、そのクリップのシーンへ入れる (クリップの頭とセルの頭を
    /// 揃える)。どのクリップとも重ならないものは、持ち主のクリップの後のシーンへ並べる。掴んだのがそれなら、指した所はそれに譲り、
    /// 持ち主のクリップが後へ回る。
    #[must_use]
    pub(crate) fn plan(&self, app: &AppData, rows: &[ArrangementRowKey], target: (ArrangementRowKey, u32)) -> Landing<ClipToCellDrop> {
        let mut out = Landing::default();
        let Some(aim) = out.aim(app, rows, (self.grabbed.row(), target.0), CarryInto::Cells) else {
            return out;
        };
        let mut sources: Vec<(Source, ArrangementRowKey)> = Vec::new();
        for row in rows {
            let mut on_row: Vec<Source> = self.sources.iter().filter(|s| s.from.row() == *row).copied().collect();
            if let Some(to) = out.row(app, &aim, *row).filter(|_| !on_row.is_empty()) {
                on_row.sort_by(|a, b| a.span.0.total_cmp(&b.span.0));
                sources.extend(on_row.into_iter().map(|s| (s, to)));
            }
        }
        let clips_of = |track: u32| sources.iter().map(|(s, _)| s).filter(move |s| s.from.row() == ArrangementRowKey::Track(track));
        let overlapped = |s: &Source| clips_of(track_of(s.from.row())).any(|c| spans_overlap(c.span, s.span));
        let is_lane = |s: &Source| matches!(s.from, ArrangementClipRef::Lane(_));
        // 掴んだのが、持ち主のどのクリップとも重ならないオートメーションなら、その持ち主。
        let alone = |s: &&Source| s.from == self.grabbed && is_lane(s) && !overlapped(s) && clips_of(track_of(s.from.row())).count() > 0;
        let ahead = sources.iter().map(|(s, _)| s).find(alone).map(|s| track_of(s.from.row()));
        let mut push = |from, span, to_row, after: usize| {
            #[allow(clippy::cast_possible_truncation)]
            let to_scene_index = target.1.saturating_add(after as u32);
            out.items.push(ClipToCellDrop { from, span, to_row, to_scene_index });
        };
        for row in rows {
            let on_row: Vec<&(Source, ArrangementRowKey)> = sources.iter().filter(|(s, _)| s.from.row() == *row).collect();
            let owner = track_of(*row);
            let first = usize::from(ahead == Some(owner));
            let ArrangementRowKey::Lane(_) = row else {
                on_row.iter().enumerate().for_each(|(n, (s, to))| push(s.from, s.span, *to, first + n));
                continue;
            };
            for (n, clip) in clips_of(owner).enumerate() {
                if let Some((s, to)) = on_row.iter().find(|(s, _)| spans_overlap(clip.span, s.span)) {
                    push(s.from, clip.span, *to, first + n);
                }
            }
            let mut after = first + clips_of(owner).count();
            for (s, to) in on_row.iter().filter(|(s, _)| !overlapped(s)) {
                if ahead.is_some() && s.from == self.grabbed {
                    push(s.from, s.span, *to, 0);
                } else {
                    push(s.from, s.span, *to, after);
                    after += 1;
                }
            }
        }
        out
    }
}

const fn track_of(row: ArrangementRowKey) -> u32 {
    match row {
        ArrangementRowKey::Track(id) => id,
        ArrangementRowKey::Lane(k) => k.track,
    }
}
