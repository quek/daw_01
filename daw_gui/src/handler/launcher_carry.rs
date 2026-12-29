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

/// まとめて運ぶもの 1 つの行を、掴んだものの行から見た位置。持ち主のトラックとレーンの順番を別々に数える — 並んだ行の差で
/// 数えると、レーンを開いているかどうかで隣のものが別のトラックに当たる。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CarriedRow {
    owner: OwnerStep,
    /// レーンの行のものなら、持ち主のレーンの中での順番。
    lane: Option<LaneStep>,
}

/// 運ぶものの持ち主。マスターはほかのトラックと並ばない (並ぶ場所が面で違い、レーンだけが出ることもある) ので、トラックの差に
/// 数えない。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OwnerStep {
    /// 掴んだものと同じ → 指した行の持ち主。
    Same,
    /// 掴んだもののトラックとの差 → 指した行のトラックとの差。
    By(i64),
    /// 掴んだのがマスターのレーンのときの、上から何本目かのトラック → マスターのレーンを指したときだけ、その場所。
    Nth(i64),
    /// マスターを、ほかのトラックのものを掴んで運ぶ → トラックを指したときだけ、マスターのまま。
    Master,
}

/// 運ぶレーンの順番。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LaneStep {
    /// 上から何本目か。
    Nth(i64),
    /// 掴んだレーンの順番との差 (指した行もレーンのときだけ行き先が決まる)。
    By(i64),
}

/// 掴んだもの。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Grabbed {
    /// この曲の、その行のもの。
    Row(LauncherRow),
    /// 別のタブから運んだ写し (`lane` = レーンのもの)。
    Copy { lane: bool },
}

/// `rows` に並ぶトラックの中での `track` の位置。
fn owner_at(rows: &[LauncherRow], track: u32) -> Option<i64> {
    owners(rows).iter().position(|id| *id == track).map(|i| i as i64)
}

/// `rows` に並ぶトラック (マスターは数えない)。
fn owners(rows: &[LauncherRow]) -> Vec<u32> {
    let mut owners: Vec<u32> = rows.iter().map(|r| r.track_id()).filter(|id| *id != MASTER_TRACK_ID).collect();
    owners.dedup();
    owners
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
        let (from, own) = (grabbed.track_id(), row.track_id());
        let owner = if own == from {
            OwnerStep::Same
        } else if own == MASTER_TRACK_ID {
            OwnerStep::Master
        } else if from == MASTER_TRACK_ID {
            OwnerStep::Nth(owner_at(rows, own)?)
        } else {
            OwnerStep::By(owner_at(rows, own)? - owner_at(rows, from)?)
        };
        let lane = match (row.lane_key(), grabbed.lane_key()) {
            (None, _) => None,
            (Some(_), Some(_)) if owner != OwnerStep::Master => Some(LaneStep::By(lane_index(rows, row)? - lane_index(rows, grabbed)?)),
            (Some(_), _) => Some(LaneStep::Nth(lane_index(rows, row)?)),
        };
        Some(Self { owner, lane })
    }

    /// トラックのものを掴んだときの、`by` 本下のトラックのもの。
    #[must_use]
    pub(crate) fn track(by: i64) -> Self {
        Self { owner: if by == 0 { OwnerStep::Same } else { OwnerStep::By(by) }, lane: None }
    }

    #[must_use]
    pub(crate) fn is_lane(self) -> bool {
        self.lane.is_some()
    }
}

/// 掴んだものが指した行へ行くときの、一緒に運ぶものの行き先を解くもの。**指した行に掴んだものを置けなければ作れない**
/// ([`AppData::aim_carry`]) — 残りだけを置くと、指した所と違うトラックに入って上書きする。
#[derive(Clone, Debug)]
pub(crate) struct CarryAim {
    /// 落とす面の行の並び。
    rows: Vec<LauncherRow>,
    target: LauncherRow,
}

impl CarryAim {
    /// 同じ並びの中を、`grabbed` を掴んで運ぶときの `row` の行き先。
    #[must_use]
    pub(crate) fn land_row(&self, grabbed: LauncherRow, row: LauncherRow) -> Option<LauncherRow> {
        self.land(CarriedRow::of(&self.rows, grabbed, row)?)
    }

    #[must_use]
    pub(crate) fn land(&self, carried: CarriedRow) -> Option<LauncherRow> {
        let Self { rows, target } = self;
        let pointed = target.track_id();
        let nth_owner = |n: i64| owners(rows).get(usize::try_from(n).ok()?).copied();
        let owner = match carried.owner {
            OwnerStep::Same => pointed,
            OwnerStep::By(by) => nth_owner(owner_at(rows, pointed)? + by)?,
            OwnerStep::Nth(n) if pointed == MASTER_TRACK_ID => nth_owner(n)?,
            OwnerStep::Master if pointed != MASTER_TRACK_ID => MASTER_TRACK_ID,
            OwnerStep::Nth(_) | OwnerStep::Master => return None,
        };
        let nth = match carried.lane {
            None => return (owner != MASTER_TRACK_ID).then_some(LauncherRow::Track(owner)),
            Some(LaneStep::Nth(n)) => n,
            Some(LaneStep::By(by)) => lane_index(rows, *target)? + by,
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

fn row_takes(song: &Song, row: LauncherRow, into: CarryInto) -> bool {
    match into {
        CarryInto::Cells => row_accepts_cells(song, row),
        CarryInto::Arranger => row_accepts_clips(song, row),
    }
}

impl AppData {
    /// 行 `from` のセルかクリップを、行 `to` の `into` へ運べるか。
    pub(crate) fn can_carry(&self, from: LauncherRow, to: LauncherRow, into: CarryInto) -> bool {
        row_takes(self.cur.song_doc.song(), to, into)
            && row_accepts(matches!(from, LauncherRow::Track(_)), to)
            && !self.lacks_scale_between(from, to)
    }

    /// 写し (コピーしたもの、別のタブから運んだもの) を、行 `to` の `into` に置けるか。`lane` = レーンのもの。
    pub(crate) fn can_put_copy(&self, lane: bool, to: LauncherRow, into: CarryInto) -> bool {
        row_takes(self.cur.song_doc.song(), to, into)
            && row_accepts(!lane, to)
            && to.lane_key().is_none_or(|lane| self.lane_scale(lane).is_some())
    }

    /// 掴んだものを行 `target` へ運ぶ ([`CarryAim`])。`rows` = 落とす面の行の並び。
    pub(crate) fn aim_carry(&self, rows: Vec<LauncherRow>, grabbed: Grabbed, target: LauncherRow, into: CarryInto) -> Option<CarryAim> {
        let takes = match grabbed {
            Grabbed::Row(from) => self.can_carry(from, target, into),
            Grabbed::Copy { lane } => self.can_put_copy(lane, target, into),
        };
        takes.then_some(CarryAim { rows, target })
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
            let open = can.contains(m) && !self.cell_is_recording(m.to_row, m.to_scene_index);
            Some((*m, (self.launcher_slot_of(m.from)?, open.then_some(to))))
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
    /// トラックやマスターのレーンに入らない。マスターとほかのトラックの間を移るときは、掴んだものと同じ持ち主の分だけが動く
    /// (残りの行き先は決まらない)。マスターのレーンは面で並ぶ場所が違っても、トラックの差に数えない。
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
            (lane(M, 1), track(1), lane(1, 1), None),
            (lane(1, 1), track(1), lane(M, 1), None),
            (lane(1, 1), track(2), lane(M, 1), None),
            (lane(1, 1), lane(M, 1), lane(M, 1), None),
            (lane(M, 1), lane(M, 1), lane(1, 2), Some(lane(1, 2))),
            (track(2), lane(M, 1), track(1), Some(lane(M, 1))),
        ] {
            for from in [&band[..], &mixer] {
                for to in [&band[..], &mixer] {
                    let carried = CarriedRow::of(from, grabbed, row).expect("運ぶ面にある行");
                    let aim = CarryAim { rows: to.to_vec(), target };
                    assert_eq!(aim.land(carried), want, "{grabbed:?} {row:?} → {target:?}");
                }
            }
        }
    }
}
