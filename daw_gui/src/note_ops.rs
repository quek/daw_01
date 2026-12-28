//! note_ops — ピアノロールのノートの住所 ([`NoteKey`]) と、MIDI ノート集合に対するピュアな編集ロジック (書き換え / 追加 /
//! 複製 / 結合 / 重なり解決)。
//!
//! `app_types.rs` から切り出し (不変条件 9 のサイズ budget)。`AppData` に依存せず `MidiContent` / `Note` だけを
//! 触る。ノートは **安定 id (`Note::id`)** で受け渡す — 添字は編集のたびにずれるので、引数にも戻り値にも使わない。
use std::collections::{HashMap, HashSet};

use common::model::{Clip, ClipKey, MidiContent, Note, Song};

/// ピアノロールに出ているノート 1 つの住所 = 見せているクリップと、その content の中の [`Note::id`]。
///
/// 同じ content のクリップ (linked clip) を並べて出すと、同じノートが `clip` だけ違う住所で 1 回ずつ出る。どちらも
/// 安定 id なので、並べ替え・追加・削除・表示の切り替えで別のノートを指すことはない (消えたノートは見つからないだけ)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NoteKey {
    pub clip: ClipKey,
    pub note: u32,
}

impl NoteKey {
    /// `clip` が見せている `notes` (id) の住所。
    pub fn in_clip(clip: ClipKey, notes: impl IntoIterator<Item = u32>) -> Vec<Self> {
        notes.into_iter().map(|note| Self { clip, note }).collect()
    }
}

/// ピアノロールに出ているノート 1 つ。
#[derive(Clone, Copy)]
pub(crate) struct NoteRef<'s> {
    pub key: NoteKey,
    /// 見せているクリップ。
    pub clip: &'s Clip,
    /// ピアノロールの軸での、`clip` の content の頭の拍 ([`Song::editor_origin_beat`])。`note` の拍はここから数える。
    pub origin: f64,
    pub note: &'s Note,
}

impl<'s> NoteRef<'s> {
    /// クリップ `key` が見せているノート (content の並び順)。クリップが無ければ空。
    pub(crate) fn in_clip(song: &'s Song, key: ClipKey) -> impl Iterator<Item = Self> {
        let origin = song.editor_origin_beat(key);
        song.clip_by_key(key).into_iter().flat_map(move |clip| {
            let at = move |note: &'s Note| Self { key: NoteKey { clip: key, note: note.id }, clip, origin, note };
            song.clip_notes(clip).iter().map(at)
        })
    }
}

/// [`NoteKey`] でノートを引く口。id の表をクリップごとに 1 回だけ作るので、たくさん引いても全走査を繰り返さない。
pub(crate) struct NoteLookup<'s> {
    song: &'s Song,
    clips: HashMap<ClipKey, HashMap<u32, NoteRef<'s>>>,
}

impl<'s> NoteLookup<'s> {
    pub(crate) fn new(song: &'s Song) -> Self {
        Self { song, clips: HashMap::new() }
    }

    /// `key` のノート。クリップかノートが消えていれば `None`。
    pub(crate) fn get(&mut self, key: NoteKey) -> Option<NoteRef<'s>> {
        let song = self.song;
        let index = || NoteRef::in_clip(song, key.clip).map(|n| (n.key.note, n)).collect();
        self.clips.entry(key.clip).or_insert_with(index).get(&key.note).copied()
    }
}

/// `edits` = `(ノートの id, 値)` のノートを `f` で書き換える。戻り値は書いたノートの id
/// ([`resolve_note_overlaps`] の勝者)。
pub(crate) fn edit_notes<T>(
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
pub(crate) fn place_notes(content: &mut MidiContent, src: impl IntoIterator<Item = Note>) -> Vec<u32> {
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

/// Ctrl+ドラッグのコピーの core。`copies` = `(元のノート, (置く拍, 置く pitch))` の写しを置く。元は不変。
/// 戻り値は複製の id。
pub(crate) fn copy_notes_into(
    content: &mut MidiContent,
    copies: impl IntoIterator<Item = (u32, (f64, u8))>,
) -> Vec<u32> {
    let by_id: HashMap<u32, &Note> = content.notes.iter().map(|n| (n.id, n)).collect();
    let copies: Vec<Note> = copies
        .into_iter()
        .filter_map(|(id, (beat, pitch))| Some(Note { start_beat: beat.max(0.0), pitch, ..(*by_id.get(&id)?).clone() }))
        .collect();
    place_notes(content, copies)
}

/// `D` の core。`sources` のノートを `offset` 拍後ろへ複製し、**行き先に上書き規則を当てる**。
///
/// `offset` は**選択範囲の長さ**を呼び出し側が渡す (`docs/plan_range_selection.md` §6)。ノートの外接 span から
/// 計算してはいけない — 裏拍のパターンは頭と尻に空白があり、外接 span で送ると 1 回ごとに詰まってグリッドから外れる。
///
/// `dest` は content-local な行き先区間、`pitches` は対象の鍵盤行。クリップと同じで、複製が乗る区間に元から居たノートは
/// (同じ鍵盤行なら) 消える。これが無いと、行き先に居たノートが次の `D` で一緒に複製されて雪だるまになる (実機で報告)。
/// 複製元は消さない (行き先まではみ出す長いノートは、重なり解消が複製の頭で切る)。
pub(crate) fn duplicate_notes_over(
    content: &mut MidiContent,
    sources: &HashSet<u32>,
    offset: f64,
    dest: (f64, f64),
    pitches: &[u8],
) {
    let shift = |n: &Note| Note { start_beat: n.start_beat + offset, ..n.clone() };
    let copies: Vec<Note> = content.notes.iter().filter(|n| sources.contains(&n.id)).map(shift).collect();
    if copies.is_empty() {
        return;
    }
    let in_dest = |n: &Note| {
        pitches.contains(&n.pitch) && n.start_beat < dest.1 && n.start_beat + n.duration_beats > dest.0
    };
    content.notes.retain(|n| sources.contains(&n.id) || !in_dest(n));
    place_notes(content, copies);
}

/// `ids` のノートのうち同じ音程のものを 1 本に繋げる = 最も早い開始 〜 最も遅い終了。ほかの値 (ベロシティ / 歌詞 /
/// mute …) は最も早いノートのもの。2 本以上ある音程が無ければ何もせず `false`。
pub(crate) fn join_notes(notes: &mut Vec<Note>, ids: &HashSet<u32>) -> bool {
    let mut rows: HashMap<u8, Vec<&Note>> = HashMap::new();
    for n in notes.iter().filter(|n| ids.contains(&n.id)) {
        rows.entry(n.pitch).or_default().push(n);
    }
    // 残すノートの新しい長さと、繋いで消えるノート。
    let mut lengths: Vec<(u32, f64)> = Vec::new();
    let mut gone: HashSet<u32> = HashSet::new();
    for row in rows.values().filter(|row| row.len() >= 2) {
        let Some(first) = row.iter().min_by(|a, b| a.start_beat.total_cmp(&b.start_beat)) else { continue };
        let end = row.iter().map(|n| n.start_beat + n.duration_beats).fold(f64::NEG_INFINITY, f64::max);
        lengths.push((first.id, (end - first.start_beat).max(0.0)));
        gone.extend(row.iter().map(|n| n.id).filter(|id| *id != first.id));
    }
    if gone.is_empty() {
        return false;
    }
    edit_notes(notes, lengths, |n, len| n.duration_beats = len);
    notes.retain(|n| !gone.contains(&n.id));
    notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    true
}

/// 同一ピッチの MIDI ノートが時間的に重ならない不変条件を強制する
/// (Bitwig / Ableton 流、`docs/plan_fixme_83_note_overlap.md`)。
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
pub(crate) fn resolve_note_overlaps(notes: &mut Vec<Note>, winners: &[u32]) {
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
        for pair in won.windows(2) {
            let next_start = notes[pair[1]].start_beat;
            deleted[pair[0]] = !trim_end(&mut notes[pair[0]], next_start);
        }
        won.retain(|&w| !deleted[w]);
        for w in won {
            let (start, end) = span(&notes[w]);
            if end <= start + EPS {
                continue;
            }
            for &l in &lost {
                deleted[l] = deleted[l] || !yield_to(&mut notes[l], (start, end));
            }
        }
    }
    let mut dead = deleted.into_iter();
    notes.retain(|_| !dead.next().unwrap_or(false));
}

/// 拍の比較の許容差 (隣り合うノートを重なりと見なさない)。
const EPS: f64 = 1e-9;

fn span(n: &Note) -> (f64, f64) {
    (n.start_beat, n.start_beat + n.duration_beats)
}

/// `n` の末尾を `end` までに切る。何も残らなければ `false`。
fn trim_end(n: &mut Note, end: f64) -> bool {
    let (start, old_end) = span(n);
    if old_end <= end + EPS {
        return true;
    }
    n.duration_beats = end - start;
    n.duration_beats > EPS
}

/// `loser` を同じ音程の winner の区間から退かせる ([`resolve_note_overlaps`] の規則)。何も残らなければ `false`。
fn yield_to(loser: &mut Note, (start, end): (f64, f64)) -> bool {
    let (s, e) = span(loser);
    // 重なり無し (隣接は許容)。
    if e <= start + EPS || s >= end - EPS {
        return true;
    }
    if s < start - EPS {
        return trim_end(loser, start);
    }
    // 頭が覆われている: 後半が残るなら winner の終わりから始める。
    (loser.start_beat, loser.duration_beats) = (end, e - end);
    loser.duration_beats > EPS
}
