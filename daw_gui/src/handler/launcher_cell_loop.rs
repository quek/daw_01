//! handler::launcher_cell_loop — ランチャーのセル (トラック行) の**ループ範囲**。
//!
//! セルのループ = クリップの窓 `[content_offset_beats, +length_beats)`。書き換える口は 2 つ:
//! ピアノロールのルーラーの帯 ([`AppData::set_cell_loop`]) と、ノートを外に置いたときの自動の
//! 伸長 ([`AppData::grow_cells`])。選択したセルの長さの一括変更は
//! `launcher_cells::set_cell_length`。
use std::collections::{HashMap, HashSet};

use common::model::{ClipKey, Note};

use crate::state::AppData;

/// 拍の比較の許容差 (浮動小数の誤差で 1 小節余分に伸ばさない)。
const EPS: f64 = 1e-6;

/// ノートの広がり `(始まり, 終わり)` (content-local 拍)。空なら `(+∞, -∞)`。
pub(crate) type Extent = (f64, f64);
const EMPTY: Extent = (f64::INFINITY, f64::NEG_INFINITY);

/// セルごとの、収めたいノートの広がり。
pub(crate) type CellGrowth = Vec<(ClipKey, Extent)>;

/// ノートの置き方。`Move` は元より外へ出た側だけ、`Copy` は置いた先の全体を収める。
#[derive(Clone, Copy)]
pub(crate) enum Landing {
    Move,
    Copy,
}

/// ループ `(start, end)` を、`[lo, hi)` が収まるまで **`bar` 拍単位で** 広げる。縮めない。
/// 頭は content の頭 (0) より前へは出さず、足りないぶんは終わりを伸ばして小節単位を保つ。
fn grown_loop((start, end): (f64, f64), (lo, hi): Extent, bar: f64) -> (f64, f64) {
    let bars = |beats: f64| ((beats - EPS) / bar).ceil() * bar;
    if lo < start - EPS {
        let start = (start - bars(start - lo)).max(0.0);
        return (start, start + bars(end.max(hi) - start));
    }
    (start, if hi > end + EPS { start + bars(hi - start) } else { end })
}

impl AppData {
    /// セルのループ範囲を content-local 拍で書く (`SetCellLoop`)。ノートは content の中で動かない。
    /// セル以外・短すぎる範囲・変わらない範囲は何もしない (undo step も積まない)。
    pub fn set_cell_loop(&mut self, key: ClipKey, start: f64, end: f64) {
        let len = end - start;
        if !start.is_finite() || !len.is_finite() || len < common::model::MIN_CLIP_LEN_BEATS {
            return;
        }
        self.edit_song_checked(|song| {
            if !song.is_session_clip(key) {
                return false;
            }
            let same = |(a, b): (f64, f64)| (a - start).abs() <= EPS && (b - end).abs() <= EPS;
            if song.clip_by_key(key).is_none_or(|c| same(c.content_window())) {
                return false;
            }
            song.trim_clip(key, |clip| (clip.content_offset_beats, clip.length_beats) = (start, len))
        });
    }

    /// 置いたばかりのノート (`placed` = id) が鳴るように、**セルなら** `key` のループを小節単位で
    /// 伸ばす (アレンジのクリップは何もしない)。縮めることはない。
    ///
    /// 見るのは**いま置いたノートだけ**。content 全体を見ると、ループを縮めて外に残したノートが、
    /// 無関係な 1 音を足しただけで復活する。
    pub(crate) fn grow_cell_to_placed(&mut self, key: ClipKey, placed: &[u32]) {
        let placed: HashSet<u32> = placed.iter().copied().collect();
        let extent = self.notes_of(key).iter().filter(|n| placed.contains(&n.id)).map(span).fold(EMPTY, union);
        self.grow_cells(vec![(key, extent)]);
    }

    /// [`Self::cell_growth`] で求めた分だけセルのループを伸ばす。
    pub(crate) fn grow_cells(&mut self, growth: CellGrowth) {
        for (key, extent) in growth {
            let song = self.cur.song_doc.song();
            let bar = common::model::beats_per_bar(song.time_sig);
            let Some(window) = song.clip_by_key(key).map(common::model::Clip::content_window) else {
                continue;
            };
            let (start, end) = grown_loop(window, extent, bar);
            self.set_cell_loop(key, start, end);
        }
    }

    /// `r` の content のノートを `(ノートの id, 新しい start, 新しい長さ (None = 据え置き))` へ動かす /
    /// 写すときに、**どのセルを**どこまで伸ばすか。編集の**前**に呼ぶ。
    ///
    /// `r` は同じ content を表示しているクリップの代表でしかない (`for_each_note_clip_group`) ので、伸ばすのは
    /// そのノートが元々鳴っていたセル (複数なら対象クリップ優先)。どこでも鳴っていなければ対象クリップ。
    pub(crate) fn cell_growth(
        &self,
        r: ClipKey,
        moves: impl Iterator<Item = (u32, f64, Option<f64>)>,
        landing: Landing,
    ) -> CellGrowth {
        let song = self.cur.song_doc.song();
        let content = song.clip_by_key(r).map(|c| c.content_id);
        let shown = self.shown_pianoroll_clips();
        let cells: Vec<(ClipKey, Extent)> = self
            .pianoroll_target_in(&shown)
            .into_iter()
            .chain([r])
            .chain(shown.iter().copied())
            .filter(|k| song.is_session_clip(*k))
            .filter_map(|k| Some((k, song.clip_by_key(k)?)))
            .filter(|(_, c)| Some(c.content_id) == content)
            .map(|(k, c)| (k, c.content_window()))
            .collect();
        let Some(&(fallback, _)) = cells.first() else {
            return Vec::new();
        };
        let notes: HashMap<u32, &Note> = self.notes_of(r).iter().map(|n| (n.id, n)).collect();
        let mut growth: CellGrowth = Vec::new();
        for (id, start, dur) in moves {
            let Some(n) = notes.get(&id) else { continue };
            let old = span(n);
            let start = start.max(0.0);
            let end = start + dur.map_or(n.duration_beats, |d| d.max(common::model::MIN_NOTE_LEN_BEATS));
            let extent = match landing {
                // 外に残したノートの音程だけ・内側への移動では伸ばさない。
                Landing::Move => (
                    if start < old.0 { start } else { EMPTY.0 },
                    if end > old.1 { end } else { EMPTY.1 },
                ),
                Landing::Copy => (start, end),
            };
            let owner = cells.iter().find(|(_, w)| old.0 < w.1 && old.1 > w.0).map_or(fallback, |c| c.0);
            match growth.iter_mut().find(|(k, _)| *k == owner) {
                Some((_, e)) => *e = union(*e, extent),
                None => growth.push((owner, extent)),
            }
        }
        growth
    }

    /// クリップ `key` が見せているノート (クリップが無ければ空)。
    pub(super) fn notes_of(&self, key: ClipKey) -> &[Note] {
        let song = self.cur.song_doc.song();
        song.clip_by_key(key).map_or(&[], |c| song.clip_notes(c))
    }
}

fn union(a: Extent, b: Extent) -> Extent {
    (a.0.min(b.0), a.1.max(b.1))
}

fn span(n: &Note) -> Extent {
    (n.start_beat, n.start_beat + n.duration_beats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ループは収まる小節まで伸び_縮まない() {
        assert_eq!(grown_loop((0.0, 4.0), EMPTY, 4.0), (0.0, 4.0));
        assert_eq!(grown_loop((0.0, 4.0), (3.0, 4.0), 4.0), (0.0, 4.0), "ちょうど収まる");
        assert_eq!(grown_loop((0.0, 4.0), (4.0, 4.25), 4.0), (0.0, 8.0));
        assert_eq!(grown_loop((0.0, 4.0), (0.0, 8.0 + 1e-9), 4.0), (0.0, 8.0), "誤差で 1 小節余らない");
        assert_eq!(grown_loop((4.0, 8.0), (3.5, 4.0), 4.0), (0.0, 8.0), "頭側");
        assert_eq!(grown_loop((1.0, 5.0), (0.5, 1.0), 4.0), (0.0, 8.0), "content の頭より前へ出ない");
        assert_eq!(grown_loop((0.0, 3.0), (3.0, 4.0), 3.0), (0.0, 6.0), "3/4");
    }
}
