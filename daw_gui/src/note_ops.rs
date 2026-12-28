//! note_ops — ピアノロールのノートを引く口と、ノートを置く操作 ([`NotePlacement`])・結合。置く計算そのもの (書き換え / 追加 /
//! 重なり解決 / 窓の伸び) は [`common::model::Song::plan_note_landing`]。
//!
//! `app_types.rs` から切り出し (不変条件 9 のサイズ budget)。`AppData` に依存せず `MidiContent` / `Note` だけを
//! 触る。ノートは **安定 id (`Note::id`)** で受け渡す — 添字は編集のたびにずれるので、引数にも戻り値にも使わない。
use std::collections::{HashMap, HashSet};

use common::model::{Clip, ClipKey, DEFAULT_NOTE_VELOCITY, MIN_NOTE_LEN_BEATS, Note, NoteSource, NoteWant, Song};
pub use common::model::NoteKey;
pub(crate) use common::model::{edit_notes, place_notes, resolve_note_overlaps};

/// ノートを置く操作の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceKind {
    /// 移動 / 高さの変更。
    Move,
    /// 写しを置く (Ctrl+ドラッグ)。
    Copy,
    /// 端を引いて長さを変える。
    Resize,
    /// 選択全体の伸縮 (Shift + 端)。
    Stretch,
    /// 新しいノートを描く。
    Draw,
}

/// ピアノロールでノートを置く操作 1 回。掴んでいる間の試し鳴らしと確定が同じ値を使う。
#[derive(Debug, Clone, PartialEq)]
pub struct NotePlacement {
    pub kind: PlaceKind,
    /// 先頭が主役 (掴んだノート)。リンクした写しで同じノートを一緒に動かすときは、先に来た側の行き先になる。
    pub wants: Vec<NoteWant>,
    /// Alt (スナップを一時的に外す)。Snap on Draw も掛けない。
    pub alt: bool,
}

impl NotePlacement {
    /// `(ノート, 始まり (軸の拍), 高さ)` へ動かす。
    #[must_use]
    pub fn moving(entries: impl IntoIterator<Item = (NoteKey, f64, u8)>) -> Self {
        let want = |(key, start, pitch)| NoteWant { source: NoteSource::Move(key), start, len: None, pitch };
        Self { kind: PlaceKind::Move, wants: entries.into_iter().map(want).collect(), alt: false }
    }

    /// クリップ `key` の拍 `at` (軸の拍) に、ノートを 1 つ描く。
    #[must_use]
    pub fn drawing(key: ClipKey, at: f64, len: f64, pitch: u8, alt: bool) -> Self {
        let (duration_beats, velocity) = (len.max(MIN_NOTE_LEN_BEATS), DEFAULT_NOTE_VELOCITY);
        let note = Box::new(Note { duration_beats, velocity, ..Note::default() });
        let want = NoteWant { source: NoteSource::New { from: key, note }, start: at, len: None, pitch };
        Self { kind: PlaceKind::Draw, wants: vec![want], alt }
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
    /// 見せているクリップの窓の外で始まる = 鳴らないノートか (頭が隠れて尻だけ窓に掛かるものも)。
    pub(crate) fn is_hidden(&self) -> bool {
        !self.clip.window_has_onset(self.note.start_beat)
    }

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
