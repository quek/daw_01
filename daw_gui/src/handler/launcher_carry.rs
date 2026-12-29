//! handler::launcher_carry — 運ぶセルとクリップを**置けるか**の判断。運んでいる間のゴーストと、離したときの編集が
//! 同じここを通る (別々に持つと、見えた通りに落ちず、残したはずのものが上書きされて消える)。

use common::model::{MASTER_TRACK_ID, Song};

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
    /// 掴んだレーンと同じ持ち主: 指したレーンの持ち主の中で、順番の差。
    Beside(i64),
    /// マスターのレーンを、ほかのトラックのものを掴んで運ぶ: 上から何本目か (持ち主は動かない)。
    Master(i64),
}

/// `rows` に並ぶ持ち主のトラックと、その中での `track` の位置。マスターは数えない (最初のトラックと同じ位置) — 並ぶ場所が
/// 面で違い、レーンだけが出ることもある。
fn owner_at(rows: &[LauncherRow], track: u32) -> Option<(Vec<u32>, i64)> {
    let mut owners: Vec<u32> = rows.iter().map(|r| r.track_id()).filter(|id| *id != MASTER_TRACK_ID).collect();
    owners.dedup();
    let at = if track == MASTER_TRACK_ID { 0 } else { owners.iter().position(|id| *id == track)? };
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
        let same_owner = row.track_id() == grabbed.track_id();
        let master = row.track_id() == MASTER_TRACK_ID;
        let track = match owners.iter().position(|id| *id == row.track_id()) {
            Some(at) => at as i64 - from,
            None if master => 0,
            None => return None,
        };
        let lane = match (row.lane_key(), grabbed.lane_key()) {
            (None, _) => None,
            (Some(_), Some(_)) if same_owner => Some(LaneStep::Beside(lane_index(rows, row)? - lane_index(rows, grabbed)?)),
            (Some(_), _) if master && !same_owner => Some(LaneStep::Master(lane_index(rows, row)?)),
            (Some(_), None) => Some(LaneStep::Nth(lane_index(rows, row)?)),
            (Some(_), Some(_)) => Some(LaneStep::By(lane_index(rows, row)? - lane_index(rows, grabbed)?)),
        };
        Some(Self { track, lane })
    }

    /// 掴んだものが `target` の行へ行くときの、これの行き先 (`rows` = 落とす面の行の並び)。
    #[must_use]
    pub(crate) fn land(self, rows: &[LauncherRow], target: LauncherRow) -> Option<LauncherRow> {
        let (owners, at) = owner_at(rows, target.track_id())?;
        let owner = usize::try_from(at + self.track).ok().and_then(|i| owners.get(i)).copied();
        // レーンを掴んだものは、レーンの上でだけ行き先が決まる。
        let pointed = || target.lane_key().and_then(|_| lane_index(rows, target));
        let (owner, nth) = match self.lane {
            None => return owner.map(LauncherRow::Track),
            Some(LaneStep::Nth(n)) => (owner?, n),
            Some(LaneStep::By(by)) => (owner?, pointed()? + by),
            Some(LaneStep::Beside(by)) => (target.track_id(), pointed()? + by),
            Some(LaneStep::Master(n)) => (MASTER_TRACK_ID, n),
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

#[cfg(test)]
mod tests {
    use common::model::AutomationLaneKey;

    use super::*;

    const fn track(id: u32) -> LauncherRow {
        LauncherRow::Track(id)
    }

    const fn lane(track: u32, lane: u32) -> LauncherRow {
        LauncherRow::Lane(AutomationLaneKey { track, lane })
    }

    /// 隣のトラックのものは隣へ、レーンのものは対応するトラックの同じ順番のレーンへ行く。相手に無いレーンの分は、別の
    /// トラックやマスターのレーンに入らない。マスターのレーンは面で並ぶ場所が違っても、トラックの差に数えない。
    #[test]
    fn carried_rows_follow_their_owners() {
        const M: u32 = MASTER_TRACK_ID;
        let band = [track(M), lane(M, 1), track(1), lane(1, 1), lane(1, 2), track(2), lane(2, 1), track(3)];
        let mixer = [track(1), lane(1, 1), lane(1, 2), track(2), lane(2, 1), track(3), lane(M, 1)];
        for (grabbed, row, target, want) in [
            (track(1), track(2), track(2), Some(track(3))),
            (track(1), track(2), track(3), None),
            (track(1), lane(1, 1), track(2), Some(lane(2, 1))),
            (track(1), lane(1, 2), track(2), None),
            (track(1), lane(1, 1), track(3), None),
            (lane(1, 1), lane(1, 2), lane(2, 1), None),
            (lane(2, 1), lane(1, 1), lane(2, 1), Some(lane(1, 1))),
            (lane(1, 2), track(2), lane(2, 1), Some(track(3))),
            (lane(M, 1), track(1), lane(M, 1), Some(track(1))),
            (lane(M, 1), track(1), lane(1, 1), Some(track(1))),
            (lane(M, 1), track(2), lane(1, 1), Some(track(2))),
            (lane(M, 1), lane(M, 1), lane(1, 2), Some(lane(1, 2))),
            (track(2), lane(M, 1), track(1), Some(lane(M, 1))),
        ] {
            for from in [&band[..], &mixer] {
                for to in [&band[..], &mixer] {
                    let carried = CarriedRow::of(from, grabbed, row).expect("運ぶ面にある行");
                    assert_eq!(carried.land(to, target), want, "{grabbed:?} {row:?} → {target:?}");
                }
            }
        }
    }
}
