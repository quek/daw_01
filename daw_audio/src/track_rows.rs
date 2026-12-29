//! 曲を差し替えたとき、トラックごとの走行状態 ([`TrackScratch`]) を、トラックの id で引き継ぐ。
//!
//! 行は曲の中の位置で引くので、上へ足す・消す・並べ替えるだけで位置がずれる。そのままだと、鳴っているノートの台帳も伸縮の
//! 途中の状態も隣のトラックのものになり、伸びている音が頭から鳴り直す。
//!
//! RT 規約 (差し替えは audio thread): 行の並べ替え (確保なし) と、容量内の push / clear だけ。

use common::model::Song;
use common::song_index::SongIndex;

use crate::audio_clip_renderer::TapeCursor;
use crate::mixer::TrackScratch;
use crate::sequencer::PerTrackState;
use crate::stretch_engine::StretchEngine;

/// 並べ替えの間だけ使う、行ごとの印。
#[derive(Debug, Clone, Copy, Default)]
pub struct RowMove {
    /// 新しい位置。
    to: u32,
    /// 新しい位置に居るべき stretch engine の数。
    engines: u32,
}

const NOWHERE: u32 = u32::MAX;

/// 行 `rows` を、`old` の曲の並びから `song` (索引 `new`) の並びへ移す。居なくなったトラックの行は空にして、空いた位置へ回す。
///
/// stretch engine の数だけは、行ではなく位置に付ける: off-thread は位置ごとに足りない分を配る
/// (`ProjectShared::delivered_engines_per_track`)。トラックの id に付けると、曲より先に届いた分の行き先が決まらない。
pub fn follow_tracks(rows: &mut [TrackScratch], old: &SongIndex, song: &Song, new: &SongIndex) {
    // 前半は、ほとんどの便 (つまみのドラッグ) が通る速い道。後ろへ足しただけのときも、行は動かない。
    if old.track_rows().eq(new.track_rows()) || old.track_rows().all(|(id, at)| new.track_pos(id) == Some(at)) {
        return;
    }
    rows.iter_mut().for_each(|r| r.moving.to = NOWHERE);
    for (id, at) in old.track_rows() {
        let Some(row) = rows.get_mut(at) else { continue };
        match new.track_pos(id).and_then(|to| u32::try_from(to).ok()) {
            Some(to) => row.moving.to = to,
            None => forget(row),
        }
    }
    // 引き継ぐ相手の居ない位置へ、余った行を順に回す。
    let kept = |at: usize| song.tracks.get(at).is_some_and(|t| old.track_pos(t.id).is_some());
    let mut free = (0..rows.len()).filter(|&at| !kept(at));
    for (i, row) in rows.iter_mut().enumerate().filter(|(_, r)| r.moving.to == NOWHERE) {
        row.moving.to = free.next().unwrap_or(i) as u32;
    }
    for i in 0..rows.len() {
        let to = rows[i].moving.to as usize;
        rows[i].moving.engines = rows.get(to).map_or(0, |r| r.stretch_engines.len()) as u32;
    }
    rows.sort_unstable_by_key(|r| r.moving.to);
    level_engines(rows);
}

/// 行と一緒に動いた stretch engine の過不足をならす (使っていないものから渡す)。
fn level_engines(rows: &mut [TrackScratch]) {
    let mut from = 0;
    for i in 0..rows.len() {
        while rows[i].stretch_engines.len() < rows[i].moving.engines as usize {
            while rows.get(from).is_some_and(|r| r.stretch_engines.len() <= r.moving.engines as usize) {
                from += 1;
            }
            let Some(engine) = rows.get_mut(from).and_then(take_engine) else { return };
            rows[i].stretch_engines.push(engine);
        }
    }
}

/// 鳴っていない stretch engine を 1 基 (全部鳴っていれば、そのうちの 1 基)。
fn take_engine(row: &mut TrackScratch) -> Option<StretchEngine> {
    let seq = row.clip_render_seq;
    let busy = |e: &StretchEngine| (e.is_claimed(seq), e.stream_key().is_some());
    let at = (0..row.stretch_engines.len()).min_by_key(|&i| busy(&row.stretch_engines[i]))?;
    let mut engine = row.stretch_engines.swap_remove(at);
    engine.forget_stream();
    engine.claim(u64::MAX);
    Some(engine)
}

/// トラックの状態を捨てる。鳴っているノートの note-off は送らない: プラグインはトラックと一緒に降りているか、別のトラックへ
/// 移っている (移った先が自分で止める。`Schedule::adopt_state_from`)。
pub fn forget(row: &mut TrackScratch) {
    // 足した状態を捨て忘れないよう、残らず分解する。
    let TrackScratch {
        state: PerTrackState { active_notes, pending_offs, latest },
        chord_audition,
        collected,
        repitch_accum,
        stretch_engines,
        // ブロックごとに書き直す器。
        midi_bus_a: _,
        midi_bus_b: _,
        stretch_out_l: _,
        stretch_out_r: _,
        clip_render_seq: _,
        volume_per_sample: _,
        pan_per_sample: _,
        moving: _,
    } = row;
    active_notes.clear();
    pending_offs.clear();
    *latest = Default::default();
    *chord_audition = Default::default();
    *collected = None;
    repitch_accum.fill(TapeCursor::IDLE);
    stretch_engines.iter_mut().for_each(StretchEngine::forget_stream);
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::Track;

    fn song(ids: &[u32]) -> (Song, SongIndex) {
        let song = Song { tracks: ids.iter().map(|&id| Track { id, ..Track::default() }).collect(), ..Song::default() };
        let index = SongIndex::build(&song);
        (song, index)
    }

    /// 位置に足りない engine は、使っていないものから渡す (鳴っているクリップを頭出しし直さない)。
    #[test]
    fn 渡すのは使っていない_engine_から() {
        let mut row = TrackScratch::new();
        row.clip_render_seq = 7;
        row.stretch_engines.extend((0..3).map(|_| StretchEngine::new(48_000).expect("engine")));
        for i in [0, 2] {
            row.stretch_engines[i].claim(7);
        }
        take_engine(&mut row).expect("engine");
        assert!(row.stretch_engines.len() == 2 && row.stretch_engines.iter().all(|e| e.is_claimed(7)));
    }

    /// 足す・消す・並べ替えるを続けて、行はトラックに付いて動き、stretch engine の数は位置に付いたまま、消えたトラックの
    /// ノートは残らない。
    #[test]
    fn 行はトラックに付いて動き_engine_の数は位置に残る() {
        const ENGINES: [usize; 5] = [2, 0, 1, 0, 3];
        let mut rows: Vec<TrackScratch> = (0..5).map(|_| TrackScratch::new()).collect();
        for (row, n) in rows.iter_mut().zip(ENGINES) {
            row.stretch_engines.extend((0..n).map(|_| StretchEngine::new(48_000).expect("engine")));
        }
        let (_, mut old) = song(&[1, 2, 3]);
        for id in 1..=3u8 {
            rows[usize::from(id) - 1].state.pending_offs.push((0, id));
        }
        let mut gone = Vec::new();
        for ids in [&[9, 1, 2, 3][..], &[3, 9, 1, 2], &[2, 3, 7, 8, 1], &[1, 2], &[5, 2, 3, 1], &[4]] {
            let (next, new) = song(ids);
            follow_tracks(&mut rows, &old, &next, &new);
            gone.extend((1..=3).filter(|id| !ids.contains(id)));
            for (at, row) in rows.iter().enumerate() {
                let owner = ids.get(at).copied().filter(|id| (1..=3).contains(id) && !gone.contains(id));
                let notes: Vec<u32> = row.state.pending_offs.iter().map(|&(_, key)| u32::from(key)).collect();
                assert_eq!(notes, Vec::from_iter(owner), "{ids:?} の {at} 行目");
                assert_eq!(row.stretch_engines.len(), ENGINES[at], "{ids:?} の {at} 行目");
            }
            old = new;
        }
    }
}
