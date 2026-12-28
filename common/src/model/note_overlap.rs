//! 同じ高さのノートが時間で重ならないようにする規則と、中身のノートを書き換える口。

use std::collections::{HashMap, HashSet};

use super::note_room::{EVERYWHERE, Span};
use super::{BEAT_EPS, MidiContent, Note, at_or_after, beat_in_span};

pub(super) fn end_of(n: &Note) -> f64 {
    n.start_beat + n.duration_beats
}

/// `edits` = `(ノートの id, 値)` のノートを `f` で書き換える。戻り値は書いたノートの id
/// ([`resolve_note_overlaps`] の勝者)。
pub fn edit_notes<T>(
    notes: &mut [Note],
    edits: impl IntoIterator<Item = (u32, T)>,
    mut f: impl FnMut(&mut Note, T),
) -> Vec<u32> {
    let mut edits: HashMap<u32, T> = edits.into_iter().collect();
    let mut written = Vec::with_capacity(edits.len());
    for note in notes {
        if let Some(value) = edits.remove(&note.id) {
            f(note, value);
            written.push(note.id);
        }
    }
    written
}

/// `src` に新しい id を振って `content` の末尾へ置き、置いたノートを勝者として重なりを解消する。戻り値は新しい id。
pub fn place_notes(content: &mut MidiContent, src: impl IntoIterator<Item = Note>) -> Vec<u32> {
    let placed: Vec<u32> = src
        .into_iter()
        .map(|n| {
            // 元の id (別の content や複製元のもの) は使わない — id は content の中で一意。
            let id = content.alloc_note_id();
            content.notes.push(Note { id, ..n });
            id
        })
        .collect();
    resolve_note_overlaps(&mut content.notes, &placed);
    placed
}

/// 同一ピッチの MIDI ノートが時間的に重ならない不変条件を強制する
/// (Bitwig / Ableton 流、`docs/plan_fixme_83_note_overlap.md`)。曲に置く前のノートの並び (結合・MIDI の取り込み) 用で、
/// 曲の中身には、見えている所だけを比べる [`resolve_visible_overlaps`] を使う。
///
/// `winners` = 直前に追加 / 移動 / サイズ変更 / コピーされたノートの id (= 衝突時に
/// 勝つ側)。同一ピッチで winner と重なる loser を **last-note-wins** で解消する:
/// - 完全被覆 → loser 削除
/// - loser が winner より前に始まる → loser 末尾を winner 開始でトリム
///   (末尾重なり + 中央挿入 = truncate-not-split、自動分割しない)
/// - loser 先頭が winner に覆われ後半が残る → loser 開始を winner 終端へ前送りし後半を残す
///   (REAPER 流の非破壊的挙動、user 採用)
///
/// winner 同士の重なり (時間 / ピッチ量子化・glue で発生し得る) は pitch ごとに start 昇順で
/// 「後から始まる方が勝ち、前のノート末尾をトリム」で解消する (move / copy 等の並進操作では
/// winner 群は重ならないので no-op)。**異なるピッチは一切触らない** (= 和音は自由)。
///
/// loser には winner を開始の早い順に当てる (結果が content の並び順に依らない)。
pub fn resolve_note_overlaps(notes: &mut Vec<Note>, winners: &[u32]) {
    resolve_visible_overlaps(notes, winners, &[EVERYWHERE]);
}

/// [`resolve_note_overlaps`] の、曲に置いてある中身のもの。`windows` = その中身を見せているクリップの窓 (中身の拍)。
///
/// 比べるのは、**どれかの窓で一緒に見えていて、見えている部分が重なる**ノートだけ。割った片の、見えない片のノートや、
/// 端の外に隠れたノートは切らない。ミュートは見ない (外したときに重なったまま残る)。
pub fn resolve_visible_overlaps(notes: &mut Vec<Note>, winners: &[u32], windows: &[Span]) {
    let windows = outer_windows(windows);
    // 始まりが両方とも入る窓。そこでは、尻は窓の同じ終わりで切れるので、全長が重なれば見えている部分も重なる。複数あれば
    // 終わりがいちばん後ろのもの。
    let together = |a: f64, b: f64| {
        let i = windows.partition_point(|w| at_or_after(a.min(b), w.0)).checked_sub(1)?;
        windows.get(i).filter(|w| beat_in_span(a.max(b), w.0, w.1))
    };
    let winners: HashSet<u32> = winners.iter().copied().collect();
    // 音程ごとの (winner, loser) の添字。
    let mut rows: HashMap<u8, (Vec<usize>, Vec<usize>)> = HashMap::new();
    for (i, n) in notes.iter().enumerate() {
        let (won, lost) = rows.entry(n.pitch).or_default();
        if winners.contains(&n.id) { won.push(i) } else { lost.push(i) }
    }
    let mut deleted = vec![false; notes.len()];
    for (mut won, lost) in rows.into_values().filter(|(won, _)| !won.is_empty()) {
        won.sort_by(|&a, &b| notes[a].start_beat.total_cmp(&notes[b].start_beat));
        // 窓は区間なので、間に居るノートを飛ばして一緒に見える組は無い。
        for pair in won.windows(2) {
            let next_start = notes[pair[1]].start_beat;
            if together(notes[pair[0]].start_beat, next_start).is_some() {
                deleted[pair[0]] = !trim_end(&mut notes[pair[0]], next_start);
            }
        }
        won.retain(|&w| !deleted[w]);
        let won: Vec<Span> = won.iter().map(|&w| span(&notes[w])).filter(|(start, end)| *end > start + BEAT_EPS).collect();
        for l in lost {
            let (start, end) = span(&notes[l]);
            // 一緒に見えうる winner は、`start` の見えているいちばん前の窓から後ろ。その窓の中の winner どうしは
            // 重ならないので、終わりも昇順。
            let Some(window) = windows.get(windows.partition_point(|w| at_or_after(start, w.1))) else { continue };
            let from = won.partition_point(|w| !at_or_after(w.0, window.0));
            let to = won.partition_point(|w| w.0 <= start).max(from);
            let first = from + won[from..to].partition_point(|w| w.1 <= start);
            for &winner in won[first..].iter().take_while(|w| w.0 < end) {
                let Some(shared) = together(winner.0, notes[l].start_beat) else { continue };
                // 前送りした後半が、一緒に見えていた窓のどれからも出るなら、見えていた分は全部覆われている。残すと、
                // 隣の片で新しく鳴り出す。
                if !yield_to(&mut notes[l], winner)
                    || !beat_in_span(notes[l].start_beat, shared.0, shared.1)
                {
                    deleted[l] = true;
                    break;
                }
            }
        }
    }
    let mut dead = deleted.into_iter();
    notes.retain(|_| !dead.next().unwrap_or(false));
}

/// ほかの窓に含まれる窓を除いて、昇順に並べる (頭も終わりも昇順になる)。
fn outer_windows(windows: &[Span]) -> Vec<Span> {
    let mut windows = windows.to_vec();
    windows.sort_by(|a, b| a.0.total_cmp(&b.0).then(b.1.total_cmp(&a.1)));
    let mut out: Vec<Span> = Vec::with_capacity(windows.len());
    for window in windows {
        if out.last().is_none_or(|last| window.1 > last.1) {
            out.push(window);
        }
    }
    out
}

fn span(n: &Note) -> Span {
    (n.start_beat, end_of(n))
}

/// `n` の末尾を `end` までに切る。何も残らなければ `false`。
fn trim_end(n: &mut Note, end: f64) -> bool {
    let (start, old_end) = span(n);
    if old_end <= end + BEAT_EPS {
        return true;
    }
    n.duration_beats = end - start;
    n.duration_beats > BEAT_EPS
}

/// `loser` を同じ音程の winner の区間から退かせる ([`resolve_note_overlaps`] の規則)。何も残らなければ `false`。
fn yield_to(loser: &mut Note, (start, end): (f64, f64)) -> bool {
    let (s, e) = span(loser);
    // 重なり無し (隣接は許容)。
    if e <= start + BEAT_EPS || s >= end - BEAT_EPS {
        return true;
    }
    if s < start - BEAT_EPS {
        return trim_end(loser, start);
    }
    // 頭が覆われている: 後半が残るなら winner の終わりから始める。
    (loser.start_beat, loser.duration_beats) = (end, e - end);
    loser.duration_beats > BEAT_EPS
}

#[cfg(test)]
mod tests {
    //! [`resolve_note_overlaps`] の規則 (`docs/plan_fixme_83_note_overlap.md`)。
    use super::*;

    /// id は [`content`] が振る。
    fn note(start_beat: f64, duration_beats: f64, pitch: u8) -> Note {
        Note { start_beat, duration_beats, pitch, velocity: 100, ..Note::default() }
    }

    /// `notes` に並び順で id 1, 2, … を振った content。
    fn content(mut notes: Vec<Note>) -> MidiContent {
        for (n, id) in notes.iter_mut().zip(1..) {
            n.id = id;
        }
        let next_note_id = notes.len() as u32 + 1;
        MidiContent { notes, next_note_id, ..Default::default() }
    }

    fn ids(notes: &[Note]) -> Vec<u32> {
        notes.iter().map(|n| n.id).collect()
    }

    #[test]
    fn full_cover_deletes_existing() {
        // 既存 [0,4) の上に同一ピッチ winner [0,4) → 既存削除、winner だけ残る。
        let mut notes = content(vec![note(0.0, 4.0, 60), note(0.0, 4.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[2]);
        assert_eq!(ids(&notes), vec![2]);
        assert_eq!(notes[0].start_beat, 0.0);
        assert_eq!(notes[0].duration_beats, 4.0);
    }

    #[test]
    fn tail_overlap_trims_existing_tail() {
        // 既存 [0,4)、winner [2,6) が既存の末尾に食い込む → 既存を [0,2) にトリム。
        let mut notes = content(vec![note(0.0, 4.0, 60), note(2.0, 4.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[2]);
        assert_eq!(ids(&notes), vec![1, 2]);
        assert_eq!(notes[0].start_beat, 0.0);
        assert_eq!(notes[0].duration_beats, 2.0); // 末尾を winner 開始でトリム
        assert_eq!(notes[1].start_beat, 2.0);
        assert_eq!(notes[1].duration_beats, 4.0); // winner は不変
    }

    #[test]
    fn head_overlap_keeps_remnant() {
        // winner [0,4) が既存 [2,12) の先頭を覆う。後半 [4,12) を残す (REAPER 流)。
        let mut notes = content(vec![note(0.0, 4.0, 60), note(2.0, 10.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[1]);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].start_beat, 0.0);
        assert_eq!(notes[0].duration_beats, 4.0); // winner 不変
        assert_eq!(notes[1].start_beat, 4.0); // 開始を winner 終端へ前送り
        assert_eq!(notes[1].duration_beats, 8.0); // 12 - 4 = 8
    }

    #[test]
    fn middle_insertion_truncates_not_split() {
        // 長い既存 [0,8) の中央に短い winner [3,5) → 既存を [0,3) に切り詰め。
        // 自動 split しない (= note 数は 2 のまま、後半 [5,8) は残さない)。
        let mut notes = content(vec![note(0.0, 8.0, 60), note(3.0, 2.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[2]);
        assert_eq!(notes.len(), 2); // split されない
        assert_eq!(notes[0].start_beat, 0.0);
        assert_eq!(notes[0].duration_beats, 3.0); // 切り詰め
        assert_eq!(notes[1].start_beat, 3.0); // winner 不変
        assert_eq!(notes[1].duration_beats, 2.0);
    }

    #[test]
    fn different_pitch_untouched() {
        // ピッチが違えば重なってよい (= 和音)。何も変わらない。
        let mut notes = content(vec![note(0.0, 4.0, 60), note(1.0, 2.0, 62)]).notes;
        resolve_note_overlaps(&mut notes, &[2]);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].duration_beats, 4.0);
        assert_eq!(notes[1].start_beat, 1.0);
        assert_eq!(notes[1].duration_beats, 2.0);
    }

    #[test]
    fn adjacent_notes_not_trimmed() {
        // 隣接 (既存 [0,2)、winner [2,2)+) は重なっていないので不干渉。
        let mut notes = content(vec![note(0.0, 2.0, 60), note(2.0, 2.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[2]);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].duration_beats, 2.0);
        assert_eq!(notes[1].start_beat, 2.0);
    }

    #[test]
    fn winner_trims_multiple_losers() {
        // winner [0.5,3.5) が前後 2 つの loser を同時に解消。
        // B1 [0,2) → 末尾トリム [0,0.5)、B2 [2,4) → 先頭前送り [3.5,4)。
        let mut notes = content(vec![note(0.0, 2.0, 60), note(2.0, 2.0, 60), note(0.5, 3.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[3]);
        assert_eq!(notes.len(), 3);
        assert_eq!(notes[0].start_beat, 0.0);
        assert_eq!(notes[0].duration_beats, 0.5);
        assert_eq!(notes[1].start_beat, 3.5);
        assert!((notes[1].duration_beats - 0.5).abs() < 1e-9);
        assert_eq!(notes[2].start_beat, 0.5); // winner 不変
        assert_eq!(notes[2].duration_beats, 3.0);
    }

    #[test]
    fn winner_winner_quantize_collision() {
        // 量子化で同一ピッチの 2 winner が重なる → 後勝ち、前の末尾をトリム。
        let mut notes = content(vec![note(0.0, 2.0, 60), note(1.0, 2.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[1, 2]);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].start_beat, 0.0);
        assert_eq!(notes[0].duration_beats, 1.0); // [0,2)→[0,1)
        assert_eq!(notes[1].start_beat, 1.0);
        assert_eq!(notes[1].duration_beats, 2.0); // 後発は不変
    }

    #[test]
    fn coincident_winners_dedup() {
        // 同位置・同ピッチの 2 winner → 前を削除 (長さ 0)、1 つに集約。
        let mut notes = content(vec![note(0.0, 2.0, 60), note(0.0, 2.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[1, 2]);
        assert_eq!(ids(&notes), vec![2]);
        assert_eq!(notes[0].start_beat, 0.0);
        assert_eq!(notes[0].duration_beats, 2.0);
    }

    #[test]
    fn group_translation_preserves_all() {
        // move/copy 相当: winner 2 つが並進 (互いに重ならない)、loser 無し → 無変化。
        let mut notes = content(vec![note(0.0, 1.0, 60), note(2.0, 1.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[1, 2]);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].duration_beats, 1.0);
        assert_eq!(notes[1].start_beat, 2.0);
    }

    #[test]
    fn empty_winners_is_noop() {
        let mut notes = content(vec![note(0.0, 4.0, 60), note(1.0, 4.0, 60)]).notes;
        resolve_note_overlaps(&mut notes, &[]);
        assert_eq!(notes.len(), 2); // 重なりがあっても winner 無しなら触らない
    }
}
