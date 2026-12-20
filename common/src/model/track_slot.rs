//! 新しいトラックを差し込む位置 ([`TrackSlot`]) と、そこへ差す口 ([`Song::insert_track`])。

use super::{Song, Track};

/// 新しいトラックを差し込む位置。**安定 id で持つ** (アーキ不変条件 1 — 位置を決めてから
/// 差すまでにトラックが増減しても、狙った行の隣に入る)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackSlot {
    /// 一番下、いちばん上の階層 (グループの外)。
    Bottom,
    /// このトラックの直上、このトラックと同じ階層。
    Before(u32),
    /// このトラック (と子孫) の直下、このトラックと同じ階層。
    After(u32),
}

impl Song {
    /// `track` を `slot` に差して、差した index を返す。親グループは `slot` が決める
    /// (`track.parent_group_id` は上書き)。`slot` のトラックが居なければ一番下。
    pub fn insert_track(&mut self, slot: TrackSlot, mut track: Track) -> usize {
        let parent_of = |song: &Song, i: usize| song.tracks[i].parent_group_id;
        let (at, parent) = match slot {
            TrackSlot::Bottom => None,
            TrackSlot::Before(id) => self.track_index_by_id(id).map(|i| (i, parent_of(self, i))),
            // グループの直下は子孫の後ろ (間に差すとグループの子の並びが割れる)。
            TrackSlot::After(id) => self
                .track_index_by_id(id)
                .zip(self.subtree_end(id))
                .map(|(i, end)| (end + 1, parent_of(self, i))),
        }
        .unwrap_or((self.tracks.len(), None));
        track.parent_group_id = parent;
        self.tracks.insert(at, track);
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 (グループ) > 2 (子) / 3 (最上位)。
    fn song() -> Song {
        Song {
            tracks: vec![
                Track { id: 1, ..Track::default() },
                Track { id: 2, parent_group_id: Some(1), ..Track::default() },
                Track { id: 3, ..Track::default() },
            ],
            ..Song::default()
        }
    }

    fn insert(song: &mut Song, slot: TrackSlot) -> (usize, Option<u32>) {
        let at = song.insert_track(slot, Track { id: 9, ..Track::default() });
        (at, song.tracks[at].parent_group_id)
    }

    #[test]
    fn 差す位置と階層は隣のトラックで決まる() {
        // グループと最初の子の間 = 子の直上 → グループの中。
        assert_eq!(insert(&mut song(), TrackSlot::Before(2)), (1, Some(1)));
        // 最後の子と最上位の間 = 最上位の直上 → グループの外。
        assert_eq!(insert(&mut song(), TrackSlot::Before(3)), (2, None));
        // グループの直下は子孫の後ろ、グループと同じ階層。
        assert_eq!(insert(&mut song(), TrackSlot::After(1)), (2, None));
        // 子の直下はグループの中。
        assert_eq!(insert(&mut song(), TrackSlot::After(2)), (2, Some(1)));
        assert_eq!(insert(&mut song(), TrackSlot::Bottom), (3, None));
        // 消えたトラックを指していたら一番下。
        assert_eq!(insert(&mut song(), TrackSlot::Before(42)), (3, None));
    }
}
