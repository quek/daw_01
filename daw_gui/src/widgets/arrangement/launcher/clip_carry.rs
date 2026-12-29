//! アレンジのクリップを、ランチャーのセルへ運ぶ。帯と Mixer の格子が、着地 (ゴーストと確定) を同じ 1 本 ([`ClipCarry::plan`])
//! で解く。

use super::carry::{Landing, carried_to};
use super::*;
use crate::handler::launcher_carry::CarryInto;

/// 運んでいるクリップ 1 つ。
#[derive(Clone, Copy, Debug)]
struct Source {
    row: ArrangementRowKey,
    start_beat: f64,
    from: ArrangementClipRef,
}

/// アレンジの (MIDI / オーディオ / オートメーションの) クリップの Move ドラッグ。
#[derive(Clone, Debug)]
pub(crate) struct ClipCarry {
    /// 先頭が掴んだクリップ。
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
        if let Some(d) = clips.filter(|d| is_move(d.kind)) {
            let source = |a: &ClipDragAnchor| Source {
                row: ArrangementRowKey::Track(a.key.track_id),
                start_beat: a.start_beat,
                from: ArrangementClipRef::Track(a.key),
            };
            let mode = ClipCopyMode::from_modifiers(d.last_ctrl, d.last_shift);
            return Some(Self { sources: d.anchors.iter().map(source).collect(), at: d.last_mouse, mode });
        }
        let d = lanes.filter(|d| is_move(d.kind))?;
        let source = |a: &AutomationClipDragAnchor| Source {
            row: ArrangementRowKey::Lane(a.key.lane_key()),
            start_beat: a.start_beat,
            from: ArrangementClipRef::Lane(a.key),
        };
        let mode = ClipCopyMode::from_modifiers(d.last_ctrl, d.last_shift);
        Some(Self { sources: d.anchors().map(source).collect(), at: d.last_mouse, mode })
    }

    /// セル `target` の上で離したときの着地先。面は `rows` = 自分の行の並びだけを渡す。
    ///
    /// 行は「掴んだ行 → 指した行」のずれぶん全体を平行移動し、置けない行に当たる分は運ばない。同じ行のクリップは、開始拍の
    /// 順に次のシーンへ並べる (ランチャーに時間軸は無いので、同じシーンへ落とすとどれかが上書きになる)。
    #[must_use]
    pub(crate) fn plan(&self, app: &AppData, rows: &[ArrangementRowKey], target: (ArrangementRowKey, u32)) -> Landing<ClipToCellDrop> {
        let mut out = Landing::default();
        let index_of = |row: ArrangementRowKey| rows.iter().position(|r| *r == row);
        let Some(grabbed) = self.sources.first().map(|s| s.row) else {
            return out;
        };
        let mut sources = self.sources.clone();
        sources.sort_by(|a, b| index_of(a.row).cmp(&index_of(b.row)).then(a.start_beat.total_cmp(&b.start_beat)));
        for s in sources {
            let to = carried_to(rows, grabbed, s.row, target.0);
            let Some(to_row) = to.filter(|to| out.accepts(app, s.row, *to, CarryInto::Cells)) else {
                continue;
            };
            let before = out.items.iter().filter(|d| d.to_row == to_row).count();
            #[allow(clippy::cast_possible_truncation)]
            let to_scene_index = target.1.saturating_add(before as u32);
            out.items.push(ClipToCellDrop { from: s.from, to_row, to_scene_index });
        }
        out
    }
}
