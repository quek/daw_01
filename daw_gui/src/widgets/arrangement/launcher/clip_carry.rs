//! アレンジのクリップを、ランチャーのセルへ運ぶ。帯と Mixer の格子が、着地 (ゴーストと確定) を同じ 1 本 ([`ClipCarry::plan`])
//! で解く。

use super::carry::Landing;
use super::*;
use crate::handler::launcher_carry::CarryInto;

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
    /// 掴んだクリップの行。
    grabbed: ArrangementRowKey,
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
            return Some(Self { grabbed: d.grabbed.row(), sources: tracks.chain(lanes).collect(), at: d.last_mouse, mode });
        }
        let d = lanes.filter(|d| is_move(d.kind))?;
        let lane = |a: &AutomationClipDragAnchor| source(ArrangementClipRef::Lane(a.key), a.start_beat, a.len_beats);
        let mode = ClipCopyMode::from_modifiers(d.last_ctrl, d.last_shift);
        let grabbed = ArrangementRowKey::Lane(d.grabbed.key.lane_key());
        Some(Self { grabbed, sources: d.anchors().map(lane).collect(), at: d.last_mouse, mode })
    }

    /// セル `target` の上で離したときの着地先。面は `rows` = 自分の行の並びだけを渡す。
    ///
    /// 掴んだクリップの行が指した行へ行き、残りは相対の位置を保つ (掴んだクリップを置けないなら空。置けない行に当たる分は
    /// 運ばない)。同じ行のクリップは、開始拍の順に次のシーンへ並べる (ランチャーに時間軸は無いので、同じシーンへ落とすとどれかが
    /// 上書きになる)。
    #[must_use]
    pub(crate) fn plan(&self, app: &AppData, rows: &[ArrangementRowKey], target: (ArrangementRowKey, u32)) -> Landing<ClipToCellDrop> {
        let mut out = Landing::default();
        let Some(aim) = out.aim(app, rows, (self.grabbed, target.0), CarryInto::Cells) else {
            return out;
        };
        let index_of = |s: &Source| rows.iter().position(|r| *r == s.from.row());
        let mut sources = self.sources.clone();
        sources.sort_by(|a, b| index_of(a).cmp(&index_of(b)).then(a.span.0.total_cmp(&b.span.0)));
        for s in sources {
            let row = s.from.row();
            let Some(to_row) = out.row(app, &aim, row) else {
                continue;
            };
            // トラックのクリップに付いて同じトラックのセルになるレーンは、二重に運ばない。
            let follows = |d: &ClipToCellDrop| d.from.row() == d.to_row && matches!(d.to_row, ArrangementRowKey::Track(id) if id == track_of(row));
            if app.ui_prefs.automation_follows_clips && matches!(row, ArrangementRowKey::Lane(_)) && out.items.iter().any(follows) {
                continue;
            }
            let before = out.items.iter().filter(|d| d.to_row == to_row).count();
            #[allow(clippy::cast_possible_truncation)]
            let to_scene_index = target.1.saturating_add(before as u32);
            out.items.push(ClipToCellDrop { from: s.from, span: s.span, to_row, to_scene_index });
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
