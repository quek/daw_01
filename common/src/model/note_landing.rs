//! **ノートを置く**: 置いた所のクリップのものにし、クリップが無ければ窓を広げるまでを 1 つの計算にする
//! (`docs/plan_note_ownership.md`)。どのクリップのものになるかは `note_room.rs`、重なりは `note_overlap.rs`。
//!
//! ノートを動かす・描く・貼る・写す・伸縮する操作は、どれも行き先を [`NoteWant`] で言い、
//! [`Song::plan_note_landing`] が「置いた後の姿」([`NoteLanding`]) を返し、[`Song::land_notes`] がそれを書く。
//! 試し鳴らしと確定は同じ計画を見る。
//!
//! 拍は**ピアノロールの軸の拍** ([`Song::editor_origin_beat`]。アレンジは曲の拍、セルは中身の拍) で受け取り、中身の拍へ
//! 戻すのはここだけ。左端を外へ伸ばしたクリップでは、中身の拍は負になる。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::lyric_text::{SungText, recompose};

use super::note_overlap::end_of;
use super::note_room::{ClipRoom, Span};
use super::{
    BEAT_EPS, Clip, ClipChordBasis, ClipContent, ClipKey, ContentId, MIN_NOTE_LEN_BEATS, MidiContent, Note, NoteChordBasis, NoteRoom,
    Song, at_or_after, beat_in_span, edit_notes, resolve_visible_overlaps,
};

/// これより小さい差は「動いていない」。画面の px から戻した拍の誤差を吸収する。
const SAME_PLACE: f64 = 1e-6;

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

/// 置くノートの元。
#[derive(Debug, Clone, PartialEq)]
pub enum NoteSource {
    /// 今あるノートを動かす (高さだけを変えるときも)。
    Move(NoteKey),
    /// 今あるノートの端を引く。始まりが動いても、今のクリップのまま。
    Resize(NoteKey),
    /// 今あるノートの写しを置く (元は残る)。
    Copy(NoteKey),
    /// 新しいノートを、クリップ `from` に描く / 貼る。始まりと高さは [`NoteWant`] の値を使う。
    New { from: ClipKey, note: Box<Note> },
}

/// 「このノートをここへ」。
#[derive(Debug, Clone, PartialEq)]
pub struct NoteWant {
    pub source: NoteSource,
    /// 始まり (軸の拍)。
    pub start: f64,
    /// 長さ。`None` = 元のまま。
    pub len: Option<f64>,
    pub pitch: u8,
}

impl NoteWant {
    /// 元のノートが見えているクリップ (新しいノートなら、描く / 貼る相手)。
    #[must_use]
    pub fn from(&self) -> ClipKey {
        match &self.source {
            NoteSource::Move(key) | NoteSource::Resize(key) | NoteSource::Copy(key) => key.clip,
            NoteSource::New { from, .. } => *from,
        }
    }
}

/// 範囲ごとの写し (`D`)。行き先に居た同じ行のノートは写しで置き換わり、範囲の尻の空きまでが窓に入る。
#[derive(Debug, Clone, PartialEq)]
pub struct RangeCopy {
    /// 行き先の区間 (軸の拍)。
    pub dest: Span,
    /// 範囲が掛かっている鍵盤行。
    pub rows: Vec<(ClipKey, u8)>,
}

/// 置いた所が、ノートの入らないクリップの上か曲の頭より前で、置けない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteBlocked;

/// 置いたノート 1 つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedNote {
    /// 元のノート (描いた / 貼ったノートなら `None`)。
    pub from: Option<NoteKey>,
    /// 置いた後の住所。隣のクリップへ移ると、番号も変わる。
    pub to: NoteKey,
}

/// ノートを置いた後の姿 ([`Song::plan_note_landing`])。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NoteLanding {
    contents: Vec<(ContentId, MidiContent)>,
    /// 広げた窓 (軸の拍)。
    windows: Vec<(ClipKey, Span)>,
    /// 記録が増えるクリップの、増えた後の置いた時点のコードの記録。
    basis: Vec<(ClipKey, Vec<NoteChordBasis>)>,
    /// 置いたノート (渡した順。重なりで消えたものは入らない)。
    placed: Vec<PlacedNote>,
    appeared: Vec<NoteKey>,
    silenced: Vec<NoteKey>,
    /// 置いたノートに覆われて、切れる / 消えるノート。
    lost: Vec<(ContentId, u32)>,
}

impl NoteLanding {
    /// 曲が何も変わらないか。
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.contents.is_empty() && self.windows.is_empty()
    }

    #[must_use]
    pub fn placed(&self) -> &[PlacedNote] {
        &self.placed
    }

    /// 置いたノートのほかに、新しく鳴り出すノート: 広がった窓に入ってきたものと、同じ中身を見せるほかのクリップでも
    /// 鳴るようになったもの。
    #[must_use]
    pub fn appeared(&self) -> &[NoteKey] {
        &self.appeared
    }

    /// 動かしたノートが、同じ中身を見せるほかのクリップで鳴らなくなる所 (元の住所)。
    #[must_use]
    pub fn silenced(&self) -> &[NoteKey] {
        &self.silenced
    }

    /// 置いたノートに覆われて、切れる / 消えるノート。
    pub(super) fn lost(&self) -> &[(ContentId, u32)] {
        &self.lost
    }

    /// 広げた窓 (軸の拍)。
    pub(super) fn windows(&self) -> &[(ClipKey, Span)] {
        &self.windows
    }

    /// 書き換わる中身と、窓かコードの記録が書き換わるか、ノートが着いたクリップ。
    pub(super) fn touched(&self) -> (Vec<ContentId>, Vec<ClipKey>) {
        let clips = self.windows.iter().map(|(key, _)| *key).chain(self.basis.iter().map(|(key, _)| *key));
        let clips = clips.chain(self.placed.iter().map(|p| p.to.clip));
        (self.contents.iter().map(|(id, _)| *id).collect(), clips.collect())
    }

    /// 中身 `id` の、置いた後のノート。変わらない中身は `None`。
    pub(super) fn notes_after(&self, id: ContentId) -> Option<&[Note]> {
        self.contents.iter().find(|(c, _)| *c == id).map(|(_, c)| c.notes.as_slice())
    }
}

/// 1 つのクリップへ置く分。
struct Home {
    content_id: ContentId,
    /// 中身の 0 拍 (軸の拍)。
    origin: f64,
    at: ClipRoom,
    /// 窓に入れたい区間。
    need: Span,
    /// `need` に入れたノートの、いちばん後ろの始まり。
    last_start: f64,
}

/// 置き場所の一覧。クリップごとに 1 回だけ作る。
struct Homes<'s> {
    song: &'s Song,
    room: NoteRoom,
    homes: HashMap<ClipKey, Option<Home>>,
}

impl<'s> Homes<'s> {
    fn new(song: &'s Song) -> Self {
        Self { song, room: NoteRoom::default(), homes: HashMap::new() }
    }

    /// ノートの入るクリップ `key`。
    fn get(&mut self, key: ClipKey) -> Option<&mut Home> {
        let Self { song, room, homes } = self;
        let find = || {
            let content_id = song.clip_by_key(key)?.content_id;
            song.clip_contents.get(&content_id)?.notes()?;
            song.add_note_room(room, key);
            let origin = song.editor_origin_beat(key);
            Some(Home { content_id, origin, at: room.clip(key)?, need: NOTHING, last_start: f64::NEG_INFINITY })
        };
        homes.entry(key).or_insert_with(find).as_mut()
    }
}

/// 元のノートを引いた [`NoteWant`]。
struct Found<'a> {
    want: &'a NoteWant,
    old: &'a Note,
    /// 元のノート (新しいノートなら `None`)。
    source: Option<NoteKey>,
    /// 元のノートそのものを動かすか (そうでなければ新しい id で足す)。
    is_move: bool,
    /// 元のクリップの中身。
    content_id: ContentId,
    /// 元のクリップの中身の 0 拍 (軸の拍)。
    origin: f64,
    at: ClipRoom,
    /// 元のノートが、窓の外に隠れている。
    hidden: bool,
}

/// 落ち先まで決めたノート。
struct Put {
    clip: ClipKey,
    content_id: ContentId,
    source: Option<NoteKey>,
    /// 元のクリップの中身。
    from_content: ContentId,
    is_move: bool,
    /// 元のノートが、同じ id のままここにある (同じ中身の中で動く。写しなら、元のノートとぴったり同じ所に落ちた)。
    stays: bool,
    /// 先に来た写しと同じ所に落ちたので、足さずにそれを使う (`puts` の位置)。
    same_as: Option<usize>,
    /// 置いた後のノート (`content_id` の拍)。
    note: Note,
    changed: bool,
}

/// 動かしたノート (写しは入らない — 元が残り、記録も付かない新しい素材なので)。
struct Moved {
    /// 元の中身。
    content: ContentId,
    from: NoteKey,
    to: NoteKey,
}

const NOTHING: Span = (f64::INFINITY, f64::NEG_INFINITY);

/// 窓 `window` を、`need` が入るまで小節の線 (`phase` から `bar` 拍ごと) へ広げる。`room` の端で止め、縮めない。
fn grown(window: Span, need: Span, (phase, bar): (f64, f64), room: Span) -> Span {
    let start = if at_or_after(need.0, window.0) {
        window.0
    } else {
        (phase + ((need.0 - phase + BEAT_EPS) / bar).floor() * bar).max(room.0).min(window.0)
    };
    let end = if need.1 <= window.1 + SAME_PLACE {
        window.1
    } else {
        // 誤差で 1 小節余分に伸ばさない。
        (phase + ((need.1 - phase - SAME_PLACE) / bar).ceil() * bar).min(room.1).max(window.1)
    };
    (start, end)
}

impl Song {
    /// `wants` を置いた後の姿を求める (曲は変えない)。消えたノートと、ノートの入らないクリップの分は飛ばす。1 つでも
    /// 置けなければ全体を断る。
    ///
    /// - 始まりのある所のクリップのものになる。空きなら、そこに接するクリップの窓が広がる ([`super::note_room`])。
    /// - 同じ中身の同じノートを何度動かそうとしても、効くのは先に来た 1 つ。写しは、行き先まで同じものだけ 1 つになる。
    /// - 同じ高さで重なったら、いま置いた方が残る ([`resolve_visible_overlaps`])。
    /// - 窓が広がるのは、いま置いたノートのためだけ。高さだけ・短くするだけでは広がらない。
    /// - 隣のクリップへ移るノートは、歌詞の本文の字 ([`crate::lyric_text::recompose`]) と、置いた時点のコードの記録も
    ///   一緒に移る。
    pub fn plan_note_landing(&self, wants: &[NoteWant], range: Option<&RangeCopy>) -> Result<NoteLanding, NoteBlocked> {
        let mut homes = Homes::new(self);
        let found = self.find_sources(wants, &mut homes);
        let puts = self.resolve_puts(&found, &mut homes)?;
        let mut landing = NoteLanding { windows: self.grown_windows(&homes, range)?, ..NoteLanding::default() };
        self.place_puts(&puts, range, &mut homes, &mut landing);
        Ok(landing)
    }

    /// `wants` の元のノートを引く。
    fn find_sources<'a>(&'a self, wants: &'a [NoteWant], homes: &mut Homes<'a>) -> Vec<Found<'a>> {
        let mut notes: HashMap<ContentId, HashMap<u32, &'a Note>> = HashMap::new();
        let mut moved: HashSet<(ContentId, u32)> = HashSet::new();
        let mut out = Vec::with_capacity(wants.len());
        for want in wants {
            let clip = want.from();
            let Some(&mut Home { content_id, origin, at, .. }) = homes.get(clip) else { continue };
            let (old, source, is_move) = match &want.source {
                NoteSource::New { note, .. } => (&**note, None, false),
                NoteSource::Move(key) | NoteSource::Resize(key) | NoteSource::Copy(key) => {
                    let all = || self.clip_contents.get(&content_id).and_then(ClipContent::notes).unwrap_or_default();
                    let index = notes.entry(content_id).or_insert_with(|| all().iter().map(|n| (n.id, n)).collect());
                    let Some(&note) = index.get(&key.note) else { continue };
                    (note, Some(*key), !matches!(want.source, NoteSource::Copy(_)))
                }
            };
            if is_move && !moved.insert((content_id, old.id)) {
                continue;
            }
            let start = origin + old.start_beat;
            let hidden = source.is_some() && !beat_in_span(start, at.window.0, at.window.1);
            out.push(Found { want, old, source, is_move, content_id, origin, at, hidden });
        }
        out
    }

    /// 落ち先を決めて中身の拍に直し、クリップごとの置き場所 (`homes`) に、窓へ入れたい区間を集める。
    fn resolve_puts(&self, found: &[Found<'_>], homes: &mut Homes<'_>) -> Result<Vec<Put>, NoteBlocked> {
        // 鳴っているノートと一緒なら、隠れたノートは付いていくだけ ([`NoteRoom`])。
        let led = found.iter().any(|f| f.source.is_some() && !f.hidden);
        let mut copied: HashMap<(ContentId, u8, i64), usize> = HashMap::new();
        let mut puts: Vec<Put> = Vec::with_capacity(found.len());
        for f in found {
            let (from, was) = (f.want.from(), f.origin + f.old.start_beat);
            let start_moved = !f.is_move || (f.want.start - was).abs() > SAME_PLACE;
            let follows = led && f.hidden;
            let leaves = start_moved && !follows && !matches!(f.want.source, NoteSource::Resize(_));
            let clip = match homes.room.lane(from).filter(|_| leaves) {
                None => from,
                Some(lane) => match lane.owner((from, f.at.window.0), f.want.start) {
                    Some(clip) => clip,
                    // もともと置けない所に隠れているノートは、隠れたまま動かせる。
                    None if f.hidden && lane.blocked_at(was).is_some() => from,
                    None => return Err(NoteBlocked),
                },
            };
            let Some(home) = homes.get(clip) else { continue };
            let mut note = f.old.clone();
            note.pitch = f.want.pitch;
            let start = f.want.start - home.origin;
            // 動いていないノートの値を、換算の誤差で変えない。
            if home.content_id != f.content_id || !f.is_move || (start - f.old.start_beat).abs() > SAME_PLACE {
                note.start_beat = start;
            }
            if let Some(len) = f.want.len.filter(|len| (len - f.old.duration_beats).abs() > SAME_PLACE) {
                // もともと最短より短いノートは、その長さが下限 (端を引いた絵と同じ)。
                note.duration_beats = len.max(MIN_NOTE_LEN_BEATS.min(f.old.duration_beats));
            }
            let placed = (home.origin + note.start_beat, home.origin + end_of(&note));
            let (window, room) = (home.at.window, home.at.room);
            // 別のクリップへ移ったノートと新しいノートは、尻まで入るように広げる。
            let grows = clip != from || !f.is_move || placed.1 > f.origin + end_of(f.old) + SAME_PLACE || {
                // 隠れているノートを短くしただけなら広げない。
                let outside = !beat_in_span(placed.0, window.0, window.1);
                outside && (placed.0 < was - SAME_PLACE || (start_moved && !f.hidden))
            };
            if grows && !follows && beat_in_span(placed.0, room.0, room.1) {
                home.need = (home.need.0.min(placed.0), home.need.1.max(placed.1));
                home.last_start = home.last_start.max(placed.0);
            }
            let content_id = home.content_id;
            let (source, from_content, is_move) = (f.source, f.content_id, f.is_move);
            let is_copy = source.is_some() && !is_move;
            // リンクした写しの、元のノートと同じ所に落ちた写し。足すと、元のノートが覆われて消える。
            let on_itself = is_copy
                && content_id == from_content
                && note.pitch == f.old.pitch
                && (note.start_beat - f.old.start_beat).abs() <= SAME_PLACE;
            #[allow(clippy::cast_possible_truncation)]
            let spot = (content_id, note.pitch, (note.start_beat / SAME_PLACE).round() as i64);
            let same_as = if is_copy { copied.get(&spot).copied() } else { None };
            if is_copy && same_as.is_none() {
                copied.insert(spot, puts.len());
            }
            let stays = on_itself || (is_move && content_id == from_content);
            if on_itself {
                note.clone_from(f.old);
            }
            let changed = same_as.is_none() && !(stays && note == *f.old);
            puts.push(Put { clip, content_id, source, from_content, is_move, stays, same_as, note, changed });
        }
        Ok(puts)
    }

    /// 広げる窓。
    fn grown_windows(&self, homes: &Homes<'_>, range: Option<&RangeCopy>) -> Result<Vec<(ClipKey, Span)>, NoteBlocked> {
        let mut homes: Vec<(ClipKey, &Home)> =
            homes.homes.iter().filter_map(|(k, h)| Some((*k, h.as_ref().filter(|h| h.need != NOTHING)?))).collect();
        // セルは時間軸に居ないので、隣と空きを分け合わない。
        homes.sort_by(|(a, x), (b, y)| {
            let start = |h: &Home| h.at.window.0;
            (a.track_id, x.at.cell).cmp(&(b.track_id, y.at.cell)).then(start(x).total_cmp(&start(y))).then(a.clip_id.cmp(&b.clip_id))
        });
        let mut windows: Vec<(ClipKey, Span)> = Vec::new();
        let bar = crate::note_value::beats_per_bar(self.time_sig);
        for (i, &(key, home)) in homes.iter().enumerate() {
            let ClipRoom { window, mut room, cell } = home.at;
            let mut need = home.need;
            let mut later = homes[i + 1..].iter().take_while(|(k, h)| !cell && !h.at.cell && k.track_id == key.track_id).peekable();
            // 写した範囲の尻の空きは、いちばん後ろの落ち先に入れる。
            if let Some(range) = range.filter(|_| later.peek().is_none()) {
                need.1 = need.1.max(range.dest.1);
            }
            // 1 つの空きへ両側から伸びるとき: 後ろのクリップの必要分の手前までを前のクリップが取り (ノートの尻は切れる)、
            // 残りを後ろのクリップが取る。
            for (_, next) in later.filter(|(_, h)| at_or_after(h.at.window.0, window.1)) {
                let start = next.need.0.min(next.at.window.0);
                if at_or_after(home.last_start, start) {
                    return Err(NoteBlocked);
                }
                room.1 = room.1.min(start);
            }
            if !cell {
                for (_, taken) in windows.iter().filter(|(k, w)| k.track_id == key.track_id && at_or_after(window.0, w.1)) {
                    room.0 = room.0.max(taken.1);
                }
            }
            // 小節の線の原点は、アレンジは曲の頭、セルはループの頭。
            let next = grown(window, need, (if cell { window.0 } else { 0.0 }, bar), room);
            if next != window {
                windows.push((key, next));
            }
        }
        Ok(windows)
    }

    /// `puts` を中身へ置く。
    fn place_puts(&self, puts: &[Put], range: Option<&RangeCopy>, homes: &mut Homes<'_>, landing: &mut NoteLanding) {
        // 選んだノートを全部抜いてから、まとめて置く。
        let mut after: BTreeMap<ContentId, MidiContent> = BTreeMap::new();
        for put in puts.iter().filter(|p| p.changed) {
            for id in [Some(put.content_id), put.is_move.then_some(put.from_content)].into_iter().flatten() {
                if let Some(ClipContent::Midi(content)) = self.clip_contents.get(&id) {
                    after.entry(id).or_insert_with(|| content.clone());
                }
            }
        }
        if let Some(range) = range {
            self.clear_range(puts, range, homes, &landing.windows, &mut after);
        }
        let mut leaving: HashMap<ContentId, HashSet<u32>> = HashMap::new();
        let mut moves: HashMap<ContentId, Vec<(u32, &Note)>> = HashMap::new();
        for put in puts {
            if put.stays {
                moves.entry(put.content_id).or_default().push((put.note.id, &put.note));
            } else if put.is_move {
                leaving.entry(put.from_content).or_default().insert(put.note.id);
            }
        }
        let mut written: HashMap<ContentId, Vec<u32>> = HashMap::new();
        for (id, content) in &mut after {
            if let Some(gone) = leaving.get(id) {
                content.notes.retain(|n| !gone.contains(&n.id));
            }
            let moves = moves.remove(id).unwrap_or_default();
            written.insert(*id, edit_notes(&mut content.notes, moves, Note::clone_from));
        }
        let mut origins: HashMap<ContentId, HashMap<u32, (ContentId, u32)>> = HashMap::new();
        for put in puts {
            let mut note = put.same_as.map_or(put.note.id, |i| landing.placed[i].to.note);
            if let Some(content) = after.get_mut(&put.content_id)
                && !put.stays
                && put.same_as.is_none()
            {
                // 元の id (別の中身や写しの元のもの) は使わない — id は中身の中で一意。
                note = content.alloc_note_id();
                content.notes.push(Note { id: note, ..put.note.clone() });
                written.entry(put.content_id).or_default().push(note);
                if let Some(source) = put.source {
                    origins.entry(put.content_id).or_default().insert(note, (put.from_content, source.note));
                }
            }
            landing.placed.push(PlacedNote { from: put.source, to: NoteKey { clip: put.clip, note } });
        }
        for (id, content) in &mut after {
            resolve_visible_overlaps(&mut content.notes, &written[id], &self.content_windows(*id, &landing.windows));
        }
        self.carry_lyrics(&mut after, &origins);
        let alive: HashSet<(ContentId, u32)> =
            after.iter().flat_map(|(id, c)| c.notes.iter().map(move |n| (*id, n.id))).collect();
        let mut moved: Vec<Moved> = Vec::new();
        let mut at = puts.iter();
        landing.placed.retain(|&PlacedNote { from, to }| {
            let Some(put) = at.next() else { return false };
            let alive = !after.contains_key(&put.content_id) || alive.contains(&(put.content_id, to.note));
            if let Some(from) = from.filter(|_| alive && put.is_move) {
                moved.push(Moved { content: put.from_content, from, to });
            }
            alive
        });
        self.carry_basis(&moved, landing);
        landing.contents = after.into_iter().collect();
        self.compare_sounding(&moved, landing);
    }

    /// `D` の行き先に居る、同じ行のノートを除く (残すと、次の `D` で一緒に写されて増えていく)。写す元は残す。
    fn clear_range(
        &self,
        puts: &[Put],
        range: &RangeCopy,
        homes: &mut Homes<'_>,
        windows: &[(ClipKey, Span)],
        after: &mut BTreeMap<ContentId, MidiContent>,
    ) {
        let mut rows: HashMap<ContentId, HashSet<u8>> = HashMap::new();
        for &(clip, pitch) in &range.rows {
            if let Some(home) = homes.get(clip) {
                rows.entry(home.content_id).or_default().insert(pitch);
            }
        }
        let sources: HashSet<(ContentId, u32)> = puts.iter().filter_map(|p| Some((p.from_content, p.source?.note))).collect();
        // 行は中身で比べる (リンクした写しや割った片では、選んだ側と写した側の住所が違うことがある)。
        let into: HashSet<(ClipKey, ContentId)> = puts.iter().map(|p| (p.clip, p.from_content)).collect();
        for (clip, from_content) in into {
            let (Some(rows), Some(home)) = (rows.get(&from_content), homes.get(clip)) else { continue };
            let (id, origin) = (home.content_id, home.origin);
            let window = windows.iter().find(|(k, _)| *k == clip).map_or(home.at.window, |w| w.1);
            let Some(content) = after.get_mut(&id) else { continue };
            let replaced = |n: &Note| {
                let start = origin + n.start_beat;
                rows.contains(&n.pitch)
                    && beat_in_span(start, window.0, window.1)
                    && super::spans_overlap((start, start + n.duration_beats), range.dest)
            };
            content.notes.retain(|n| sources.contains(&(id, n.id)) || !replaced(n));
        }
    }

    /// 中身 `id` を見せているクリップと、その窓 (中身の拍。`grown` = 広げる窓)。
    pub(super) fn viewers<'a>(
        &'a self,
        id: ContentId,
        grown: &'a [(ClipKey, Span)],
    ) -> impl Iterator<Item = (ClipKey, &'a Clip, Span)> + 'a {
        let clips = self.tracks.iter().flat_map(|t| t.all_clips().map(move |c| (ClipKey { track_id: t.id, clip_id: c.id }, c)));
        clips.filter(move |(_, c)| c.content_id == id).map(move |(key, clip)| {
            let window = grown.iter().find(|(k, _)| *k == key).map(|(_, w)| {
                let origin = self.editor_origin_beat(key);
                (w.0 - origin, w.1 - origin)
            });
            (key, clip, window.unwrap_or_else(|| clip.content_window()))
        })
    }

    /// 中身 `id` を見せている窓 (中身の拍)。
    fn content_windows(&self, id: ContentId, grown: &[(ClipKey, Span)]) -> Vec<Span> {
        self.viewers(id, grown).map(|(.., window)| window).collect()
    }

    /// 歌詞の本文を、置いた後のノートの並びに合わせて組み直す。`origins` = 中身ごとの、足したノートの元。
    fn carry_lyrics(
        &self,
        after: &mut BTreeMap<ContentId, MidiContent>,
        origins: &HashMap<ContentId, HashMap<u32, (ContentId, u32)>>,
    ) {
        let from = origins.values().flat_map(|o| o.values().map(|(id, _)| *id));
        let ids: BTreeSet<ContentId> = after.keys().copied().chain(from).collect();
        let before: HashMap<ContentId, SungText<'_>> = ids
            .into_iter()
            .filter_map(|id| match self.clip_contents.get(&id) {
                Some(ClipContent::Midi(content)) if !content.lyric_text.is_empty() => Some((id, SungText::new(content))),
                _ => None,
            })
            .collect();
        if before.is_empty() {
            return;
        }
        let none = HashMap::new();
        for (id, content) in after {
            recompose(*id, content, &before, origins.get(id).unwrap_or(&none));
        }
    }

    /// 鳴るクリップが変わるノートの、置いた時点のコードの記録を、先のクリップへ写す。
    fn carry_basis(&self, moved: &[Moved], landing: &mut NoteLanding) {
        let mut records: HashMap<ClipKey, Option<&ClipChordBasis>> = HashMap::new();
        let mut copies: HashMap<ClipKey, Vec<NoteChordBasis>> = HashMap::new();
        for Moved { from, to, .. } in moved.iter().filter(|m| m.from.clip != m.to.clip) {
            let find = || self.clip_by_key(from.clip).map(|c| &c.chord_basis).filter(|b| !b.notes.is_empty());
            let Some(basis) = *records.entry(from.clip).or_insert_with(find) else { continue };
            let notes = basis.notes_of(from.note);
            if !notes.is_empty() {
                let copies = copies.entry(to.clip).or_default();
                copies.extend(notes.iter().map(|b| NoteChordBasis { note_id: to.note, ..*b }));
            }
        }
        for (key, copies) in copies {
            let mut basis = self.clip_by_key(key).map(|c| c.chord_basis.clone()).unwrap_or_default();
            basis.put_notes(copies);
            landing.basis.push((key, basis.notes));
        }
    }

    /// 置く前と後のノートを比べる ([`NoteLanding::appeared`] / [`NoteLanding::silenced`] / [`NoteLanding::lost`])。
    fn compare_sounding(&self, moved: &[Moved], landing: &mut NoteLanding) {
        let placed: HashSet<NoteKey> = landing.placed.iter().map(|p| p.to).collect();
        let grown = landing.windows.iter().filter_map(|(key, _)| Some(self.clip_by_key(*key)?.content_id));
        let ids: BTreeSet<ContentId> = landing.contents.iter().map(|(id, _)| *id).chain(grown).collect();
        let moved: HashMap<(ContentId, u32), &Moved> = moved.iter().map(|m| ((m.content, m.from.note), m)).collect();
        let written: HashSet<(ContentId, u32)> =
            landing.placed.iter().filter_map(|p| Some((self.clip_by_key(p.to.clip)?.content_id, p.to.note))).collect();
        let (mut appeared, mut silenced, mut lost) = (Vec::new(), Vec::new(), Vec::new());
        for id in ids {
            let old = self.clip_contents.get(&id).and_then(ClipContent::notes).unwrap_or_default();
            let new = landing.notes_after(id).unwrap_or(old);
            let spans: HashMap<u32, Span> = new.iter().map(|n| (n.id, (n.start_beat, n.duration_beats))).collect();
            let covered = old.iter().filter(|n| spans.get(&n.id) != Some(&(n.start_beat, n.duration_beats))).map(|n| (id, n.id));
            lost.extend(covered.filter(|note| !written.contains(note) && !moved.contains_key(note)));
            // `(ノートの id, 前の始まり, 後の始まり)`。同じ中身を見せるクリップは多いことがあるので、窓の変わらない
            // クリップでは、始まりの変わったノートだけを比べる。
            let was: HashMap<u32, f64> = old.iter().map(|n| (n.id, n.start_beat)).collect();
            let all: Vec<(u32, Option<f64>, f64)> = new.iter().map(|n| (n.id, was.get(&n.id).copied(), n.start_beat)).collect();
            let shifted: Vec<_> = all.iter().copied().filter(|(_, was, now)| *was != Some(*now)).collect();
            let now: HashMap<u32, f64> = new.iter().map(|n| (n.id, n.start_beat)).collect();
            let left = old.iter().filter_map(|n| Some((n, moved.get(&(id, n.id))?)));
            let left: Vec<_> = left.map(|(n, m)| (*m, n.start_beat, now.get(&n.id).copied())).collect();
            // ミュートしたノートとクリップは、もともと鳴らない。
            let muted: HashSet<u32> = old.iter().chain(new).filter(|n| n.muted).map(|n| n.id).collect();
            for (clip, view, window) in self.viewers(id, &landing.windows).filter(|(_, clip, _)| !clip.muted) {
                let sounds = |start: f64| beat_in_span(start, window.0, window.1);
                let notes = if window == view.content_window() { &shifted } else { &all };
                let came = notes.iter().filter(|(_, was, now)| sounds(*now) && !was.is_some_and(|was| view.window_has_onset(was)));
                let came = came.filter(|(note, ..)| !muted.contains(note));
                appeared.extend(came.map(|&(note, ..)| NoteKey { clip, note }).filter(|key| !placed.contains(key)));
                let gone = left.iter().filter(|(m, was, now)| {
                    !muted.contains(&m.from.note) && view.window_has_onset(*was) && !now.is_some_and(sounds)
                });
                silenced.extend(gone.map(|(m, ..)| (NoteKey { clip, note: m.from.note }, m)).filter_map(|(key, m)| {
                    (key != m.from && key != m.to).then_some(key)
                }));
            }
        }
        (landing.appeared, landing.silenced, landing.lost) = (appeared, silenced, lost);
    }

    /// クリップ `key` の中身のノートを、窓も持ち主も変えずに書き換える (クオンタイズ・消す・結合)。`f` は書いたノートの id を
    /// 返し (`None` = 何も変えない)、同じ高さで重なったらそちらが残る。歌詞の本文は、残ったノートの並びに合わせる。
    /// 書いたら `true`。
    pub fn rewrite_notes(&mut self, key: ClipKey, f: impl FnOnce(&mut Vec<Note>) -> Option<Vec<u32>>) -> bool {
        let Some(id) = self.clip_by_key(key).map(|c| c.content_id) else { return false };
        let Some(ClipContent::Midi(content)) = self.clip_contents.get(&id) else { return false };
        let mut content = content.clone();
        let Some(written) = f(&mut content.notes) else { return false };
        resolve_visible_overlaps(&mut content.notes, &written, &self.content_windows(id, &[]));
        let mut after = BTreeMap::from([(id, content)]);
        self.carry_lyrics(&mut after, &HashMap::new());
        self.clip_contents.extend(after.into_iter().map(|(id, content)| (id, ClipContent::Midi(content))));
        true
    }

    /// [`Self::plan_note_landing`] の結果を曲へ書く。返り値は置いたノート。
    pub fn land_notes(&mut self, landing: NoteLanding) -> Vec<PlacedNote> {
        for (id, content) in landing.contents {
            self.clip_contents.insert(id, ClipContent::Midi(content));
        }
        for (key, notes) in landing.basis {
            if let Some(clip) = self.clip_by_key_mut(key) {
                clip.chord_basis.notes = notes;
            }
        }
        for (key, (start, end)) in landing.windows {
            let is_cell = self.is_session_clip(key);
            let Some(clip) = self.clip_by_key_mut(key) else { continue };
            // 空きの中で伸ばすだけなので、窓の値だけを書く。[`Self::trim_clip`] は新しい窓の全体で隣を削るので、もともと
            // 重なっていたクリップ (前の版で保存した曲に残っているもの) まで切ってしまう。
            let head = super::moved_by(if is_cell { clip.content_offset_beats } else { clip.start_beat }, start);
            if head != 0.0 {
                clip.content_offset_beats += head;
                if !is_cell {
                    clip.start_beat = start;
                }
            }
            clip.length_beats = end - start;
        }
        landing.placed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Chord, NoteStop, Track};

    const T: u32 = 1;

    fn key(clip_id: u32) -> ClipKey {
        ClipKey { track_id: T, clip_id }
    }

    /// トラック 1 本に、`(id, 始まり, 長さ, 中身の拍で見た窓の頭)` のクリップを、それぞれ `notes` =
    /// `(中身の拍, 長さ, 高さ)` を持つ別の中身で置く (ノートの id は 1 から)。
    fn song(clips: &[(u32, f64, f64, f64)], notes: &[(f64, f64, u8)]) -> Song {
        let mut song = Song::default();
        song.tracks.clear();
        let mut track = Track { id: T, next_clip_id: 100, ..Track::default() };
        for &(id, start_beat, length_beats, content_offset_beats) in clips {
            let note = |(&(start_beat, duration_beats, pitch), id)| Note { id, start_beat, duration_beats, pitch, ..Note::default() };
            let notes: Vec<Note> = notes.iter().zip(1..).map(note).collect();
            let next_note_id = notes.len() as u32 + 1;
            let content_id =
                song.alloc_content(ClipContent::Midi(MidiContent { notes, next_note_id, ..MidiContent::default() }), String::new());
            track.clips.push(Clip { id, start_beat, length_beats, content_offset_beats, content_id, ..Clip::default() });
        }
        song.tracks.push(track);
        song
    }

    /// クリップ `clip` のノート `note` を、曲の拍 `start` から `len` 拍へ動かす。
    fn put(clip: u32, note: u32, start: f64, len: f64) -> NoteWant {
        NoteWant { source: NoteSource::Move(NoteKey { clip: key(clip), note }), start, len: Some(len), pitch: 60 }
    }

    fn window(song: &Song, clip: u32) -> (f64, f64) {
        song.clip_by_key(key(clip)).expect("clip").song_window()
    }

    /// 曲の拍での `(始まり, 長さ)`。
    fn spans(song: &Song, clip: u32) -> Vec<(f64, f64)> {
        let clip = song.clip_by_key(key(clip)).expect("clip");
        song.clip_notes(clip).iter().map(|n| (clip.content_to_song_beat(n.start_beat), n.duration_beats)).collect()
    }

    /// クリップ `clip` を、ノートの入らないクリップにする。
    fn make_audio(song: &mut Song, clip: u32) {
        let id = song.clip_by_key(key(clip)).expect("clip").content_id;
        song.clip_contents.insert(id, ClipContent::Audio(crate::model::AudioContent::default()));
    }

    /// クリップ `from` のノート 1 を曲の拍 `start` から `len` 拍へ動かして、`(落ち先, その窓)`。置けなければ `None`。
    /// ほかのクリップの窓が変わらず、ノートが置いた所にあることを確かめる。
    fn land_one(song: &Song, from: u32, start: f64, len: f64) -> Option<(u32, (f64, f64))> {
        let landing = song.plan_note_landing(&[put(from, 1, start, len)], None).ok()?;
        let mut after = song.clone();
        let [PlacedNote { from: Some(was), to }] = after.land_notes(landing)[..] else { panic!("1 つ置く") };
        assert_eq!(was, NoteKey { clip: key(from), note: 1 });
        let owner = to.clip.clip_id;
        for clip in &song.tracks[0].clips {
            assert!(clip.id == owner || window(&after, clip.id) == window(song, clip.id), "クリップ {} は変わらない", clip.id);
        }
        let clip = after.clip_by_key(to.clip).expect("clip");
        let note = after.clip_notes(clip).iter().find(|n| n.id == to.note).expect("置いたノート");
        assert_eq!((clip.content_to_song_beat(note.start_beat), note.duration_beats), (start, len));
        Some((owner, window(&after, owner)))
    }

    /// 頭が 8 拍・中身の頭を 1 拍詰めた 1 小節のクリップ (中身の 0 拍 = 曲の 7 拍) の、曲の 9 拍のノートを動かす。
    /// 前のクリップは 2 拍で終わり、次のクリップは 21 拍から。窓は小節線まで、隣があればその手前まで広がる。
    #[test]
    fn 隣の上なら隣のものになり空きなら小節の線まで窓が伸びる() {
        let song = song(&[(1, 8.0, 4.0, 1.0), (2, 0.0, 2.0, 0.0), (3, 21.0, 4.0, 0.0)], &[(2.0, 1.0, 60)]);
        let cases = [
            (10.0, 1.0, Some((1, (8.0, 12.0))), "窓の中"),
            (7.5, 1.0, Some((1, (4.0, 12.0))), "左の空き"),
            (3.0, 1.0, Some((1, (2.0, 12.0))), "左の隣の手前"),
            (1.0, 1.0, Some((2, (0.0, 2.0))), "左の隣の上"),
            (1.5, 1.0, Some((2, (0.0, 4.0))), "左の隣から尻だけはみ出す"),
            (-1.0, 1.0, None, "曲の頭より前"),
            (11.5, 1.0, Some((1, (8.0, 16.0))), "尻だけはみ出す"),
            (13.0, 1.0, Some((1, (8.0, 16.0))), "右の空き"),
            (12.0, 4.0, Some((1, (8.0, 16.0))), "小節の線ちょうどで終わる"),
            (20.0, 4.0, Some((1, (8.0, 21.0))), "尻が右の隣にかかる"),
            (21.0, 1.0, Some((3, (21.0, 25.0))), "右の隣の上"),
            (25.0, 1.0, Some((3, (21.0, 28.0))), "右の隣の向こうの空き"),
        ];
        for (start, len, want, what) in cases {
            assert_eq!(land_one(&song, 1, start, len), want, "{what}");
        }
    }

    /// ノートの入らないクリップの上には置けない。その向こうの空きでは、来た側のクリップが伸びるが、それがノートの入らない
    /// クリップなら反対側が伸びる。
    #[test]
    fn ノートの入らないクリップの向こうにも置ける() {
        let clips = [(1, 0.0, 4.0, 0.0), (2, 8.0, 4.0, 0.0), (3, 16.0, 4.0, 0.0), (4, 24.0, 4.0, 0.0)];
        let mut song = song(&clips, &[(1.0, 1.0, 60)]);
        assert_eq!(land_one(&song, 1, 13.0, 1.0), Some((2, (8.0, 16.0))), "左から来た");
        assert_eq!(land_one(&song, 3, 5.0, 1.0), Some((2, (4.0, 12.0))), "右から来た");
        make_audio(&mut song, 2);
        assert_eq!(land_one(&song, 1, 9.0, 1.0), None, "オーディオの上");
        assert_eq!(land_one(&song, 1, 13.0, 1.0), Some((3, (12.0, 20.0))), "オーディオの向こうの空き");
        assert_eq!(land_one(&song, 1, 17.0, 1.0), Some((3, (16.0, 20.0))), "オーディオの向こうのクリップ");
        assert_eq!(land_one(&song, 4, 5.0, 1.0), Some((1, (0.0, 8.0))), "右から来た");
        make_audio(&mut song, 3);
        assert_eq!(land_one(&song, 1, 13.0, 1.0), None, "両側ともオーディオの空き");
        // 引き戻しも同じ並びを見る。左は端ちょうど、右は手前の線。
        let settle = |clip, start, delta| {
            let limits = song.note_room([key(clip)]).limits([(key(clip), start)].into_iter());
            limits.settle(delta, NoteStop { phase: 0.0, unit: Some(0.75) })
        };
        assert_eq!((settle(1, 1.0, 12.0), settle(1, 1.0, 24.0)), (6.75, 24.0), "途中では手前で止まり、向こうまで行けば越える");
        assert_eq!((settle(4, 25.0, -12.0), settle(4, 25.0, -20.0)), (-5.0, -20.0));
    }

    /// 隣り合う 2 つのクリップにまたがって選んだノートは、並びを崩さず、選んだどうしで消し合わない。
    #[test]
    fn まとめて動かしたノートは消し合わない() {
        let mut song = song(&[(1, 0.0, 4.0, 0.0), (2, 4.0, 4.0, 0.0)], &[(0.0, 1.0, 60), (3.0, 1.0, 60)]);
        let wants = [put(1, 1, 4.0, 1.0), put(1, 2, 7.0, 1.0), put(2, 1, 8.0, 1.0), put(2, 2, 11.0, 1.0)];
        let landing = song.plan_note_landing(&wants, None).expect("置ける");
        let placed = song.land_notes(landing);
        assert_eq!(placed.iter().map(|p| p.to.clip.clip_id).collect::<Vec<_>>(), [2; 4]);
        let mut now = spans(&song, 2);
        now.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!((spans(&song, 1), now), (vec![], vec![(4.0, 1.0), (7.0, 1.0), (8.0, 1.0), (11.0, 1.0)]));
        assert_eq!((window(&song, 1), window(&song, 2)), ((0.0, 4.0), (4.0, 12.0)));
    }

    /// 割った片の片方で動かしたノートは、もう片方でだけ見えるノートを切らない。同じ片で見えていれば切る。
    #[test]
    fn 重なりは一緒に見えているノートだけを切る() {
        // 1 つの中身を 4 拍で割った 2 片。3 拍の長いノートは、2 つ目の片では見えない。
        let mut song = song(&[(1, 0.0, 4.0, 0.0), (2, 4.0, 4.0, 4.0)], &[(3.0, 3.0, 60), (5.0, 1.0, 60), (0.0, 1.0, 60)]);
        song.tracks[0].clips[1].content_id = song.tracks[0].clips[0].content_id;
        let move_to = |start| {
            let mut after = song.clone();
            after.land_notes(song.plan_note_landing(&[put(2, 2, start, 1.0)], None).expect("置ける"));
            spans(&after, 1)
        };
        assert_eq!(move_to(4.0), [(3.0, 3.0), (4.0, 1.0), (0.0, 1.0)]);
        assert_eq!(move_to(3.5), [(3.0, 0.5), (3.5, 1.0), (0.0, 1.0)], "隣の片へ移れば、そこで見えているノートと重なる");
        // 頭を覆われたノートの残りが、見えていた窓の外にしか残らないなら消す (隣の片で鳴り出さない)。
        let cover = NoteWant { source: NoteSource::Move(NoteKey { clip: key(1), note: 3 }), ..put(1, 3, 2.0, 3.0) };
        let mut after = song.clone();
        after.land_notes(song.plan_note_landing(&[cover], None).expect("置ける"));
        assert_eq!(spans(&after, 1), [(5.0, 1.0), (2.0, 3.0)]);
    }

    /// リンクした写し 4 つの 1 つ目で、頭のノートを左の空きへ出す: 4 つとも同じ中身のままで、残り 3 つでは鳴らなくなる。
    /// 逆に、写しの窓へ入ってくるノートは、写しの数だけ鳴り出す。
    #[test]
    fn ほかの写しで鳴らなくなるノートと鳴り出すノートを返す() {
        let mut song = song(&[(1, 8.0, 4.0, 0.0), (2, 12.0, 4.0, 0.0), (3, 16.0, 4.0, 0.0), (4, 20.0, 4.0, 0.0)], &[(0.0, 1.0, 60)]);
        let content = song.tracks[0].clips[0].content_id;
        song.tracks[0].clips.iter_mut().for_each(|c| c.content_id = content);
        let at = |clip, note| NoteKey { clip: key(clip), note };
        let landing = song.plan_note_landing(&[put(1, 1, 7.0, 1.0)], None).expect("置ける");
        assert_eq!((landing.silenced(), landing.appeared()), (&[at(2, 1), at(3, 1), at(4, 1)][..], &[][..]));
        song.land_notes(landing);
        assert!(song.tracks[0].clips.iter().all(|c| c.content_id == content));
        assert_eq!((window(&song, 1), window(&song, 2)), ((4.0, 12.0), (12.0, 16.0)));
        let landing = song.plan_note_landing(&[put(1, 1, 8.0, 1.0)], None).expect("置ける");
        assert_eq!((landing.silenced(), landing.appeared()), (&[][..], &[at(2, 1), at(3, 1), at(4, 1)][..]));
        // 写し 1 つ分だけ動かしても、曲は変わらない。
        song.land_notes(landing);
        let landing = song.plan_note_landing(&[put(1, 1, 16.0, 1.0)], None).expect("置ける");
        assert_eq!((landing.is_noop(), landing.placed()), (true, &[PlacedNote { from: Some(at(1, 1)), to: at(3, 1) }][..]));
    }

    /// 自動で伸びた所に隠れていたノートは、ミュートにならずに鳴り出し、そう返る。
    #[test]
    fn 伸びた所に隠れていたノートは鳴り出す() {
        let mut song = song(&[(1, 0.0, 4.0, 0.0)], &[(1.0, 1.0, 60), (6.0, 1.0, 62), (9.0, 1.0, 62)]);
        let landing = song.plan_note_landing(&[put(1, 1, 5.0, 1.0)], None).expect("置ける");
        assert_eq!(landing.appeared(), [NoteKey { clip: key(1), note: 2 }]);
        song.land_notes(landing);
        assert_eq!(window(&song, 1), (0.0, 8.0));
        assert!(song.clip_notes(&song.tracks[0].clips[0]).iter().all(|n| !n.muted));
    }

    /// 隣のクリップへ移ったノートと一緒に、歌詞の本文の字と、置いた時点のコードの記録も移る。
    #[test]
    fn 歌詞の字とコードの記録も隣へ移る() {
        let mut song = song(&[(1, 0.0, 4.0, 0.0), (2, 4.0, 4.0, 0.0)], &[(0.0, 1.0, 60), (1.0, 1.0, 60)]);
        for (clip, text) in [(0, "雪"), (1, "あい")] {
            let id = song.tracks[0].clips[clip].content_id;
            let Some(ClipContent::Midi(content)) = song.clip_contents.get_mut(&id) else { panic!("midi") };
            content.lyric_text = text.into();
            content.lyric_readings.insert("雪".into(), "ゆき".into());
            crate::lyric_text::apply(content);
        }
        let record = |note_id, lineage| NoteChordBasis { note_id, lineage, chord: Chord::default() };
        song.tracks[0].clips[0].chord_basis.notes = vec![record(1, 7), record(1, 9), record(2, 7)];
        song.tracks[0].clips[1].chord_basis.notes = vec![record(1, 7)];
        let landing = song.plan_note_landing(&[put(1, 2, 4.5, 0.5), put(1, 1, 6.0, 1.0)], None).expect("置ける");
        let placed = song.land_notes(landing);
        let text = |clip: usize| match &song.clip_contents[&song.tracks[0].clips[clip].content_id] {
            ClipContent::Midi(content) => content.lyric_text.as_str(),
            _ => "",
        };
        assert_eq!((text(0), text(1)), ("", "あきいゆ"));
        let [ki, yu] = placed[..] else { panic!("2 つ") };
        assert_eq!(
            song.tracks[0].clips[1].chord_basis.notes,
            [record(1, 7), record(ki.to.note, 7), record(yu.to.note, 7), record(yu.to.note, 9)]
        );
        // 写しは新しい素材なので、記録を付けない。
        let source = NoteSource::Copy(NoteKey { clip: key(2), note: 1 });
        let landing = song.plan_note_landing(&[NoteWant { source, ..put(2, 1, 0.5, 1.0) }], None).expect("置ける");
        assert!(landing.basis.is_empty());
    }

    /// 端の外に隠れたノートの高さだけ・長さを縮めるだけの変更では、窓は広がらない。何も変えなければ曲も変わらない。
    #[test]
    fn 高さや短くする変更では窓が伸びない() {
        let song = song(&[(1, 0.0, 4.0, 0.0)], &[(6.0, 2.0, 60)]);
        let raise = NoteWant { pitch: 61, ..put(1, 1, 6.0, 2.0) };
        let plan = |want| song.plan_note_landing(&[want], None).expect("置ける");
        assert!(plan(raise).windows.is_empty());
        assert!(plan(put(1, 1, 6.0, 1.0)).windows.is_empty());
        assert!(plan(put(1, 1, 6.0, 2.0)).is_noop());
    }

    /// リンクした 2 つを開いて同じノートを両方から動かしても、先に来た側の行き先へ 1 回だけ動く。写しは元を残して増え、
    /// 行き先が同じなら 1 つになる。
    #[test]
    fn リンクした写しのノートは_1_回だけ動く() {
        let linked = || {
            let mut song = song(&[(1, 0.0, 4.0, 0.0), (2, 8.0, 4.0, 0.0)], &[(1.0, 1.0, 60)]);
            song.tracks[0].clips[1].content_id = song.tracks[0].clips[0].content_id;
            song
        };
        let mut song = linked();
        let landing = song.plan_note_landing(&[put(2, 1, 10.0, 1.0), put(1, 1, 3.0, 1.0)], None).expect("置ける");
        song.land_notes(landing);
        assert_eq!(spans(&song, 2), [(10.0, 1.0)]);
        let mut song = linked();
        let copy = |clip, start| NoteWant { source: NoteSource::Copy(NoteKey { clip: key(clip), note: 1 }), start, len: None, pitch: 60 };
        let landing = song.plan_note_landing(&[copy(1, 2.0), copy(2, 10.0)], None).expect("置ける");
        let at = |clip, note| NoteKey { clip: key(clip), note };
        assert_eq!(song.land_notes(landing).iter().map(|p| p.to).collect::<Vec<_>>(), [at(1, 2), at(2, 2)], "置いたのは 1 つ");
        assert_eq!(spans(&song, 1), [(1.0, 1.0), (2.0, 1.0)]);
        // 写しが 1 つになっても、置いた所の窓は両方とも伸びる。
        let mut song = linked();
        let landing = song.plan_note_landing(&[copy(1, 5.0), copy(2, 13.0)], None).expect("置ける");
        song.land_notes(landing);
        assert_eq!((window(&song, 1), window(&song, 2), spans(&song, 1).len()), ((0.0, 8.0), (8.0, 16.0), 2));
    }

    /// リンクした写しの、元のノートと同じ所へ写しても、元のノートを消して入れ替えない (コードの記録が切れる)。
    #[test]
    fn 元のノートと同じ所への写しは何も変えない() {
        let mut song = song(&[(1, 0.0, 4.0, 0.0), (2, 4.0, 4.0, 0.0)], &[(1.0, 1.0, 60)]);
        song.tracks[0].clips[1].content_id = song.tracks[0].clips[0].content_id;
        let at = |clip| NoteKey { clip: key(clip), note: 1 };
        let copy = NoteWant { source: NoteSource::Copy(at(1)), start: 5.0, len: None, pitch: 60 };
        let range = RangeCopy { dest: (4.0, 8.0), rows: vec![(key(1), 60)] };
        let landing = song.plan_note_landing(&[copy], Some(&range)).expect("置ける");
        assert_eq!((landing.is_noop(), landing.placed()), (true, &[PlacedNote { from: Some(at(1)), to: at(2) }][..]));
        assert_eq!((landing.appeared(), landing.silenced()), (&[][..], &[][..]));
    }

    /// 別のクリップの上に隠れたノートでも、端を引くだけなら今のクリップのまま。
    #[test]
    fn 端を引いてもクリップは変わらない() {
        let song = song(&[(1, 0.0, 4.0, 0.0), (2, 4.0, 4.0, 0.0)], &[(5.0, 2.0, 60)]);
        let source = NoteSource::Resize(NoteKey { clip: key(1), note: 1 });
        let landing = song.plan_note_landing(&[NoteWant { source, ..put(1, 1, 4.5, 2.5) }], None).expect("置ける");
        let mut after = song.clone();
        after.land_notes(landing);
        assert_eq!((window(&after, 1), spans(&after, 1), spans(&after, 2).len()), ((0.0, 4.0), vec![(4.5, 2.5)], 1));
    }

    /// `D`: 行き先に居た同じ行のノートは写しで置き換わり、範囲の尻の空きまで窓に入る。写す元は消さない。
    #[test]
    fn 範囲の写しは行き先の同じ行を置き換える() {
        let mut song = song(&[(1, 0.0, 4.0, 0.0)], &[(0.0, 1.0, 60), (4.5, 1.0, 60), (4.5, 1.0, 62)]);
        let copy = NoteWant { source: NoteSource::Copy(NoteKey { clip: key(1), note: 1 }), ..put(1, 1, 4.0, 1.0) };
        let range = RangeCopy { dest: (4.0, 9.0), rows: vec![(key(1), 60)] };
        let landing = song.plan_note_landing(&[copy], Some(&range)).expect("置ける");
        song.land_notes(landing);
        assert_eq!(spans(&song, 1), [(0.0, 1.0), (4.5, 1.0), (4.0, 1.0)]);
        assert_eq!(song.clip_notes(&song.tracks[0].clips[0])[1].pitch, 62, "別の行は残る");
        assert_eq!(window(&song, 1), (0.0, 12.0));
    }

    /// 1 つの空き (曲の 8〜12 拍) へ、前のクリップの尻と後ろのクリップの頭が同時に伸びても、窓は重ならない。
    #[test]
    fn 両側から同じ空きへ伸びても重ならない() {
        for (tail, meet) in [(6.0, 11.0), (12.0, 11.0), (5.5, 11.0)] {
            let mut song = song(&[(1, 4.0, 4.0, 0.0), (2, 12.0, 4.0, 0.0)], &[(0.0, tail, 60)]);
            let landing = song.plan_note_landing(&[put(1, 1, 3.0, tail), put(2, 1, 11.0, tail)], None).expect("置ける");
            song.land_notes(landing);
            let (a, b) = (window(&song, 1), window(&song, 2));
            assert_eq!((a.0, a.1.max(meet), b.0), (0.0, meet, a.1.max(8.0)), "尻 {tail}");
        }
    }

    /// 並びを保ったまま、全部が置ける所まで引き戻す。左は端ちょうど、右は手前の線で止まる。
    #[test]
    fn 置けない所の手前まで引き戻す() {
        let mut song = song(&[(1, 8.0, 4.0, 0.0), (2, 0.0, 6.5, 0.0), (3, 14.5, 400.0, 0.0)], &[]);
        (2..=3).for_each(|clip| make_audio(&mut song, clip));
        let room = song.note_room([key(1)]);
        let settle = |delta, unit| room.limits([9.0, 10.0].map(|s| (key(1), s)).into_iter()).settle(delta, NoteStop { phase: 0.0, unit });
        assert_eq!(settle(-1.0, Some(1.0)), -1.0);
        assert_eq!(settle(-5.0, Some(1.0)), -2.5);
        assert_eq!(settle(9.0, Some(1.0)), 4.0);
        assert_eq!(settle(9.0, None), 4.5 - MIN_NOTE_LEN_BEATS);
        // 間の置けない区間を飛び越えて、さらに手前の区間に入る。
        let clips = [(1, 0.0, 4.0, 0.0), (2, 4.0, 3.5, 0.0), (3, 7.5, 1.0, 0.0), (4, 8.5, 1.5, 0.0), (5, 10.0, 1.0, 0.0), (6, 11.0, 3.5, 0.0)];
        let mut far = self::song(&clips, &[(3.0, 1.0, 60)]);
        [2, 4, 6].into_iter().for_each(|clip| make_audio(&mut far, clip));
        let limits = far.note_room([key(1)]).limits([(key(1), 3.0)].into_iter());
        assert_eq!(limits.settle(8.0, NoteStop { phase: 0.0, unit: Some(4.0) }), 0.0);
        // 格子に乗っていない始まりを、格子の線の上で止める (動かした量は線の位置から逆算する)。
        let at_half = room.limits([(key(1), 9.5)].into_iter()).settle(9.0, NoteStop { phase: -9.5, unit: Some(1.0) });
        assert_eq!(at_half, 4.5);
    }

    /// 割った片には、隣の片の上に隠れたノートが混ざっている。全部を選んで動かしても、隠れたノートのせいで止まらない。
    /// 隠れたノートは隠れたまま同じだけ動き、クリップは変わらない。
    #[test]
    fn 隠れたノートが混ざっても動かせる() {
        let song = song(&[(1, 0.0, 4.0, 0.0), (2, 4.0, 4.0, 4.0)], &[(2.0, 1.0, 60), (5.0, 1.0, 60)]);
        let stop = NoteStop { phase: 0.0, unit: Some(0.5) };
        for delta in [0.5, -0.5] {
            let starts = [2.0, 5.0].map(|start| (key(1), start));
            assert_eq!(song.note_room([key(1)]).limits(starts.into_iter()).settle(delta, stop), delta);
            let wants = [put(1, 1, 2.0 + delta, 1.0), put(1, 2, 5.0 + delta, 1.0)];
            let landing = song.plan_note_landing(&wants, None).expect("動かせる");
            let mut moved = song.clone();
            moved.land_notes(landing);
            assert_eq!((window(&moved, 1), spans(&moved, 1)), ((0.0, 4.0), vec![(2.0 + delta, 1.0), (5.0 + delta, 1.0)]));
        }
        // 隣の片の上から空きへ出ても、隠れたまま。
        let mut far = song.clone();
        far.tracks[0].clips[1].start_beat = 6.0;
        far.notes_in_clip_mut(key(1)).expect("notes")[1].start_beat = 6.0;
        let landing = far.plan_note_landing(&[put(1, 1, 0.5, 1.0), put(1, 2, 4.5, 1.0)], None).expect("動かせる");
        far.land_notes(landing);
        assert_eq!((window(&far, 1), spans(&far, 1)[1]), ((0.0, 4.0), (4.5, 1.0)));
    }

    /// 右端からはみ出したノートの左端を引いて短くしても、窓は伸びない。始まりは窓の中に残る。
    #[test]
    fn 左端を引いて短くしても窓は伸びない() {
        let song = song(&[(1, 0.0, 4.0, 0.0)], &[(3.0, 3.0, 60)]);
        let room = song.note_room([key(1)]);
        let settle = |unit, delta| room.settle_left_edge([(key(1), 3.0)].into_iter(), delta, NoteStop { phase: 0.0, unit });
        assert_eq!((settle(Some(0.25), 2.0), settle(None, 2.0)), (0.75, 1.0 - MIN_NOTE_LEN_BEATS));
        let landing = song.plan_note_landing(&[put(1, 1, 3.75, 2.25)], None).expect("置ける");
        let mut after = song.clone();
        after.land_notes(landing);
        assert_eq!((window(&after, 1), spans(&after, 1)), ((0.0, 4.0), vec![(3.75, 2.25)]));
        // 選択全体の伸縮で始まりが窓の外へ出るなら、鳴り続けるように伸びる。
        let landing = song.plan_note_landing(&[put(1, 1, 4.5, 1.5)], None).expect("置ける");
        after.land_notes(landing);
        assert_eq!(window(&after, 1), (0.0, 8.0));
    }

    /// 前の版で保存した曲には、テンポを上げて次のクリップに重なったオーディオのクリップが残っていることがある。伸びる窓が、その分を削らない。
    #[test]
    fn もともと重なっていた隣のクリップは削らない() {
        let mut song = song(&[(1, 0.0, 6.0, 0.0), (2, 4.0, 4.0, 0.0)], &[(1.0, 1.0, 60)]);
        let landing = song.plan_note_landing(&[put(2, 1, 9.0, 1.0)], None).expect("右は空き");
        song.land_notes(landing);
        assert_eq!((window(&song, 1), window(&song, 2)), ((0.0, 6.0), (4.0, 12.0)));
        // 丸ごと覆われているなら、その上へは広げず、覆っているクリップのものになる。
        song.tracks[0].clips[0].length_beats = 20.0;
        assert_eq!(land_one(&song, 2, 13.0, 1.0), Some((1, (0.0, 20.0))));
        make_audio(&mut song, 1);
        assert_eq!(land_one(&song, 2, 13.0, 1.0), None);
        assert_eq!(land_one(&song, 2, 5.0, 1.0), Some((2, (4.0, 12.0))), "重なっている所は、ノートの入るクリップのもの");
    }

    /// 中身の 0 拍より前へ置いたノートは、保存して開き直しても、割っても、時間を写しても、セクションを動かしても、
    /// 0 拍へ寄らず消えもしない。
    #[test]
    fn 中身の頭より前のノートはほかの操作を通っても残る() {
        let mut song = song(&[(1, 8.0, 4.0, 0.0)], &[(0.0, 1.0, 60), (2.0, 1.0, 62)]);
        let landing = song.plan_note_landing(&[put(1, 1, 4.5, 1.0)], None).expect("空きに置ける");
        song.land_notes(landing);
        assert_eq!((window(&song, 1), spans(&song, 1)), ((4.0, 12.0), vec![(4.5, 1.0), (10.0, 1.0)]));
        // 曲で鳴るノートの `(始まり, 長さ)`。
        let heard = |song: &Song| {
            let track = song.track_by_id(T).expect("track");
            let mut heard: Vec<(f64, f64)> = Vec::new();
            for clip in &track.clips {
                let sounding = |n: &Note| Some((clip.content_to_song_beat(n.start_beat), clip.sounding_note_len(n)?));
                heard.extend(song.clip_notes(clip).iter().filter_map(sounding));
            }
            heard.sort_by(|a, b| a.0.total_cmp(&b.0));
            heard
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a.daw");
        crate::project::save(&path, &song).expect("save");
        let loaded = crate::project::load(&path).expect("load");
        assert_eq!((window(&loaded, 1), spans(&loaded, 1)), (window(&song, 1), spans(&song, 1)));

        let mut split = song.clone();
        split.split_clip(key(1), &[5.0, 8.0]);
        assert_eq!(heard(&split), [(4.5, 0.5), (5.0, 0.5), (10.0, 1.0)]);

        let mut doubled = song.clone();
        doubled.duplicate_time_range(4.0, 12.0).expect("写せる");
        assert_eq!(heard(&doubled), [(4.5, 1.0), (10.0, 1.0), (12.5, 1.0), (18.0, 1.0)]);

        let mut moved = song.clone();
        let section = crate::model::Section { id: 1, name: String::new(), color: [0.0; 3], start_beat: 4.0, len_beats: 4.0 };
        moved.sections.push(section);
        moved.move_section(1, 12.0).expect("動く");
        assert_eq!(heard(&moved), [(6.0, 1.0), (12.5, 1.0)]);
    }
}
