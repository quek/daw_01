//! handler::launcher_carry — 運ぶセルとクリップを**置けるか**の判断。運んでいる間のゴーストと、離したときの編集が
//! 同じここを通る (別々に持つと、見えた通りに落ちず、残したはずのものが上書きされて消える)。

use common::model::Song;

use super::launcher_cells::{row_accepts, row_accepts_cells};
use crate::event_launcher::{LauncherCellMove, LauncherRow};
use crate::state::{AppData, LauncherFocus};

/// どこへ置くか。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CarryInto {
    Cells,
    Arranger,
}

/// まとめて運ぶもの 1 つの行を、掴んだものの行から見た位置。トラックの差とレーンの順番を別々に数える — 並んだ行の差で
/// 数えると、レーンを開いているかどうかで隣のものが別のトラックに当たる。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct CarriedRow {
    /// 持ち主のトラックの差。
    pub track: i64,
    /// レーンの行のものなら、持ち主のレーンの中での順番。
    pub lane: Option<LaneStep>,
}

/// 運ぶレーンの順番。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LaneStep {
    /// 掴んだのがトラックの行: 上から何本目か。
    Nth(i64),
    /// 掴んだのがレーンの行: そのレーンの順番との差。
    By(i64),
}

/// `rows` に並ぶ持ち主のトラックと、その中での `track` の位置。
fn owner_at(rows: &[LauncherRow], track: u32) -> Option<(Vec<u32>, i64)> {
    let mut owners: Vec<u32> = rows.iter().map(|r| r.track_id()).collect();
    owners.dedup();
    let at = owners.iter().position(|id| *id == track)?;
    Some((owners, at as i64))
}

/// `track` のレーンの行と、その中での `lane` の位置。
fn lane_index(rows: &[LauncherRow], lane: LauncherRow) -> Option<i64> {
    let mut lanes = rows.iter().filter(|r| r.lane_key().is_some() && r.track_id() == lane.track_id());
    lanes.position(|r| *r == lane).map(|i| i as i64)
}

impl CarriedRow {
    /// 面の行の並び `rows` で、`grabbed` を掴んだときの `row`。
    #[must_use]
    pub(crate) fn of(rows: &[LauncherRow], grabbed: LauncherRow, row: LauncherRow) -> Option<Self> {
        let (owners, from) = owner_at(rows, grabbed.track_id())?;
        let track = owners.iter().position(|id| *id == row.track_id())? as i64 - from;
        let lane = match (row.lane_key(), grabbed.lane_key()) {
            (None, _) => None,
            (Some(_), None) => Some(LaneStep::Nth(lane_index(rows, row)?)),
            (Some(_), Some(_)) => Some(LaneStep::By(lane_index(rows, row)? - lane_index(rows, grabbed)?)),
        };
        Some(Self { track, lane })
    }

    /// 掴んだものが `target` の行へ行くときの、これの行き先 (`rows` = 落とす面の行の並び)。
    #[must_use]
    pub(crate) fn land(self, rows: &[LauncherRow], target: LauncherRow) -> Option<LauncherRow> {
        let (owners, at) = owner_at(rows, target.track_id())?;
        let owner = *owners.get(usize::try_from(at + self.track).ok()?)?;
        let nth = match self.lane {
            None => return rows.iter().find(|r| **r == LauncherRow::Track(owner)).copied(),
            Some(LaneStep::Nth(n)) => n,
            Some(LaneStep::By(by)) => target.lane_key().and_then(|_| lane_index(rows, target))? + by,
        };
        let mut lanes = rows.iter().filter(|r| r.lane_key().is_some() && r.track_id() == owner);
        lanes.nth(usize::try_from(nth).ok()?).copied()
    }
}

/// 行 `row` のアレンジにクリップを置けるか。純粋なグループは自分のクリップを鳴らさず、マスターはクリップを持てない。
fn row_accepts_clips(song: &Song, row: LauncherRow) -> bool {
    match row {
        LauncherRow::Track(id) => song.track_by_id(id).is_some() && !song.track_is_pure_group(id),
        LauncherRow::Lane(k) => song.automation_lane_by_key(k.track, k.lane).is_some(),
    }
}

impl AppData {
    /// 行 `from` のセルかクリップを、行 `to` の `into` へ運べるか。
    pub(crate) fn can_carry(&self, from: LauncherRow, to: LauncherRow, into: CarryInto) -> bool {
        let song = self.cur.song_doc.song();
        let takes = match into {
            CarryInto::Cells => row_accepts_cells(song, to),
            CarryInto::Arranger => row_accepts_clips(song, to),
        };
        takes && row_accepts(matches!(from, LauncherRow::Track(_)), to) && !self.lacks_scale_between(from, to)
    }

    /// 写し (コピーしたもの、別のタブから運んだもの) のセルを、行 `to` に置けるか。`track_cell` = トラックの行のセル。
    pub(crate) fn can_put_cell(&self, track_cell: bool, to: LauncherRow) -> bool {
        row_accepts_cells(self.cur.song_doc.song(), to)
            && row_accepts(track_cell, to)
            && to.lane_key().is_none_or(|lane| self.lane_scale(lane).is_some())
    }

    /// 値の範囲の分からないレーン (読み込めていないプラグイン) との間なので運べないか。
    pub(crate) fn lacks_scale_between(&self, from: LauncherRow, to: LauncherRow) -> bool {
        match (from.lane_key(), to.lane_key()) {
            (Some(from), Some(to)) => from != to && (self.lane_scale(from).is_none() || self.lane_scale(to).is_none()),
            _ => false,
        }
    }

    /// セルの移動 / 複製のうち、当てるもの。置けない分と、残るセルの場所に着地する分は外す ([`settle`])。値の範囲が
    /// 分からず運べないものがあれば知らせる。
    pub(super) fn settled_moves(&mut self, moves: &[LauncherCellMove]) -> Vec<LauncherCellMove> {
        let ends = |m: &LauncherCellMove| (m.from.row(), m.to_row);
        let can = self.carriable(moves, CarryInto::Cells, ends);
        let slot = |m: &LauncherCellMove| {
            let to = LauncherFocus { row: m.to_row, scene_index: m.to_scene_index };
            // 元のセルが消えていれば外す。
            Some((*m, (self.launcher_slot_of(m.from)?, can.contains(m).then_some(to))))
        };
        let (moves, slots): (Vec<_>, Vec<_>) = moves.iter().filter_map(slot).unzip();
        moves.into_iter().zip(settle(&slots)).filter(|(_, lands)| *lands).map(|(m, _)| m).collect()
    }

    /// `items` のうち運べるもの (`ends` = その `(元の行, 行き先の行)`)。値の範囲が分からず運べないものがあれば知らせる。
    pub(super) fn carriable<T: Copy>(
        &mut self,
        items: &[T],
        into: CarryInto,
        ends: impl Fn(&T) -> (LauncherRow, LauncherRow),
    ) -> Vec<T> {
        if items.iter().map(&ends).any(|(from, to)| self.lacks_scale_between(from, to)) {
            self.say_unknown_scale();
        }
        let ok = |item: &&T| {
            let (from, to) = ends(item);
            self.can_carry(from, to, into)
        };
        items.iter().filter(ok).copied().collect()
    }
}

/// まとめて運ぶセル `(元の位置, 行き先)` のうち、動くものを選ぶ。行き先の無い (`None`) ものは元の所に残り、**残るセルの
/// 場所に着地するものも残す** (置くと、残ったセルを上書きして消す)。
#[must_use]
pub(crate) fn settle<S: PartialEq>(cells: &[(S, Option<S>)]) -> Vec<bool> {
    let mut moves: Vec<bool> = cells.iter().map(|(from, to)| to.as_ref().is_some_and(|to| to != from)).collect();
    loop {
        let blocked = |to: &S| cells.iter().zip(&moves).any(|((from, _), moves)| !moves && from == to);
        let next: Vec<bool> =
            cells.iter().zip(&moves).map(|((_, to), moves)| *moves && !to.as_ref().is_some_and(blocked)).collect();
        if next == moves {
            return moves;
        }
        moves = next;
    }
}
