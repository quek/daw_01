//! **ノートを置く**: 置いた所で鳴るようにクリップの窓を広げるまでを 1 つの計算にする
//! (`docs/plan_note_ownership.md`)。
//!
//! ノートを動かす・描く・貼る・写す・伸縮する操作は、どれも行き先を [`NoteWant`] で言い、
//! [`Song::plan_note_landing`] が「置いた後の姿」([`NoteLanding`]) を返し、[`Song::land_notes`] がそれを書く。
//! 試し鳴らしと確定は同じ計画を見る。
//!
//! 拍は**ピアノロールの軸の拍** ([`Song::editor_origin_beat`]。アレンジは曲の拍、セルは中身の拍) で受け取り、中身の拍へ
//! 戻すのはここだけ。左端を外へ伸ばしたクリップでは、中身の拍は負になる。

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use super::{
    BEAT_EPS, ClipContent, ClipKey, ContentId, MIN_NOTE_LEN_BEATS, MidiContent, Note, Song, at_or_after,
    beat_in_span,
};

/// 区間 `(頭, 末尾)` (軸の拍)。
type Span = (f64, f64);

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
    /// 今あるノートを動かす (長さ・高さだけを変えるときも)。
    Move(NoteKey),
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
            NoteSource::Move(key) | NoteSource::Copy(key) => key.clip,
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

/// 置いた所が別のクリップの上で、置けない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteBlocked;

/// ノートを置いた後の姿 ([`Song::plan_note_landing`])。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NoteLanding {
    contents: Vec<(ContentId, MidiContent)>,
    /// 広げた窓 (軸の拍)。
    windows: Vec<(ClipKey, Span)>,
    /// 置いたノート (渡した順。重なりで消えたものは入らない)。
    placed: Vec<NoteKey>,
}

impl NoteLanding {
    /// 曲が何も変わらないか。
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.contents.is_empty() && self.windows.is_empty()
    }

    #[must_use]
    pub fn placed(&self) -> &[NoteKey] {
        &self.placed
    }

    /// 中身 `id` の置いた後のノート。変わらない中身は `None`。
    #[must_use]
    pub fn notes(&self, id: ContentId) -> Option<&[Note]> {
        self.contents.iter().find(|(c, _)| *c == id).map(|(_, content)| content.notes.as_slice())
    }
}

/// クリップ 1 つの、今の窓と、ノートの始まりを置ける区間。
#[derive(Debug, Clone, Copy)]
struct ClipRoom {
    window: Span,
    room: Span,
}

/// クリップごとの、ノートの始まりを置ける区間。ドラッグの間は掴んだときに 1 回だけ作る。
#[derive(Debug, Clone, Default)]
pub struct NoteRoom {
    clips: HashMap<ClipKey, ClipRoom>,
}

/// 置けない所の手前で止まる位置。
#[derive(Debug, Clone, Copy)]
pub struct NoteStop {
    /// 移動量がこの値 + `unit` の整数倍になる所が止まれる線。
    pub phase: f64,
    /// 線の間隔。`None` = 線が無い (最短のノートの分だけ手前で止まる)。
    pub unit: Option<f64>,
}

impl NoteStop {
    /// 右へ `delta` 動かしたい。`limit` に届くなら、その手前で最後に止まれる所。
    fn rightward(self, delta: f64, limit: f64) -> f64 {
        let stopped = match self.unit.filter(|u| *u > 0.0) {
            Some(_) if !at_or_after(delta, limit) => return delta,
            Some(unit) => self.phase + (((limit - self.phase - BEAT_EPS) / unit).ceil() - 1.0) * unit,
            None => delta.min(limit - MIN_NOTE_LEN_BEATS),
        };
        stopped.max(0.0)
    }
}

/// 限りが無い区間。
const EVERYWHERE: Span = (f64::NEG_INFINITY, f64::INFINITY);

impl NoteRoom {
    /// クリップ `key` の拍 `start` で始まるノートが、窓の中に居る (鳴る) か。
    #[must_use]
    pub fn sounds(&self, key: ClipKey, start: f64) -> bool {
        self.clips.get(&key).is_some_and(|c| beat_in_span(start, c.window.0, c.window.1))
    }

    /// クリップ `key` の拍 `start` のノートの、始まりを置ける区間。`led` = 一緒に動かすノートに、鳴っているものがある。
    ///
    /// 窓の外に隠れたノートは、鳴っているノートと一緒なら**付いていくだけ** (縛らず、窓も広げない) — 選択に混ざっただけで
    /// 全部が動かなくなったり、隠れていたノートが鳴り出したりしないように。隠れたノートだけを動かすときは、ほかと同じに
    /// 置く。ただし、もともと置けない所に居るなら縛らない。[`Song::plan_note_landing`] も同じ扱い。
    #[must_use]
    pub fn bounds(&self, key: ClipKey, start: f64, led: bool) -> Span {
        let Some(clip) = self.clips.get(&key).filter(|_| !led || self.sounds(key, start)) else { return EVERYWHERE };
        if beat_in_span(start, clip.room.0, clip.room.1) { clip.room } else { EVERYWHERE }
    }

    /// 移動量 `delta` を、`starts` (クリップと始まり) の全部が置ける所まで、元の所へ向けて引き戻す。
    ///
    /// 1 つずつ止めると並びが崩れ、逆へ動かしても元に戻らないので、全部に同じ量を返す。左は端ちょうどで止まり、右は
    /// 端の手前の線 (`stop`) で止まる — 端すれすれに置くと、ほとんど鳴らないノートができる。
    #[must_use]
    pub fn settle(&self, starts: impl Iterator<Item = (ClipKey, f64)> + Clone, delta: f64, stop: NoteStop) -> f64 {
        let led = starts.clone().any(|(key, start)| self.sounds(key, start));
        settled(starts.map(|(key, start)| (self.bounds(key, start, led), start)), delta, stop)
    }

    /// [`Self::settle`] の、左端だけを引くとき。短くして隠れてしまわないよう、窓の中に居たノートの始まりは、右は窓の
    /// 終わりの手前まで。
    #[must_use]
    pub fn settle_left_edge(
        &self,
        starts: impl Iterator<Item = (ClipKey, f64)> + Clone,
        delta: f64,
        stop: NoteStop,
    ) -> f64 {
        let led = starts.clone().any(|(key, start)| self.sounds(key, start));
        let bounds = |(key, start)| {
            let (lo, hi) = self.bounds(key, start, led);
            let end = self.clips.get(&key).filter(|_| self.sounds(key, start)).map_or(hi, |c| c.window.1);
            ((lo, hi.min(end)), start)
        };
        settled(starts.map(bounds), delta, stop)
    }
}

/// `(置ける区間, 始まり)` の全部が収まるように引き戻した移動量。
fn settled(starts: impl Iterator<Item = (Span, f64)>, delta: f64, stop: NoteStop) -> f64 {
    let (lo, hi) =
        starts.fold(EVERYWHERE, |(lo, hi), (room, start)| (lo.max(room.0 - start), hi.min(room.1 - start)));
    if delta < 0.0 { delta.max(lo.min(0.0)) } else { stop.rightward(delta, hi) }
}

/// 1 つのクリップへ置く分。
struct Home {
    content_id: ContentId,
    /// 中身の 0 拍 (軸の拍)。
    origin: f64,
    window: Span,
    room: Span,
    /// 窓に入れたい区間。
    need: Span,
    /// `need` に入れたノートの、いちばん後ろの始まり。
    last_start: f64,
}

/// 解決した [`NoteWant`]。
struct Put {
    clip: ClipKey,
    content_id: ContentId,
    /// 元のノートの id (新しいノートなら `None`)。
    source: Option<u32>,
    /// 元のノートそのものを動かすか (そうでなければ新しい id で足す)。
    is_move: bool,
    /// 置いた後のノート (中身の拍)。
    note: Note,
    changed: bool,
    /// 元のノートの始まり (軸の拍)。
    from: f64,
    /// 元のノートが、窓の外に隠れている。
    hidden: bool,
    start_moved: bool,
    /// 置く所が窓に入っていなければ、窓を広げる。
    grows: bool,
}

const NOTHING: Span = (f64::INFINITY, f64::NEG_INFINITY);

fn union(a: Span, b: Span) -> Span {
    (a.0.min(b.0), a.1.max(b.1))
}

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

fn end_of(n: &Note) -> f64 {
    n.start_beat + n.duration_beats
}

impl Song {
    /// クリップ `key` に接する空きも含めて、窓を広げられる範囲 (軸の拍)。アレンジは前のクリップの終わり (無ければ曲の
    /// 頭) から次のクリップの頭まで。セルは時間軸に居ないので限りが無い。
    fn clip_room(&self, key: ClipKey) -> Option<Span> {
        if self.is_session_clip(key) {
            return Some((f64::NEG_INFINITY, f64::INFINITY));
        }
        let track = self.track_by_id(key.track_id)?;
        let (start, end) = track.clip_by_id(key.clip_id)?.song_window();
        let (mut lo, mut hi) = (0.0_f64, f64::INFINITY);
        for other in track.clips.iter().filter(|c| c.id != key.clip_id) {
            let (s, e) = other.song_window();
            if !at_or_after(start, s) {
                hi = hi.min(s);
            } else if at_or_after(end, e) {
                lo = lo.max(e);
            } else {
                // 自分を丸ごと覆っているクリップの上へは、どちらにも広げない。
                (lo, hi) = (lo.max(e), hi.min(end));
            }
        }
        // 重なったクリップ (テンポを上げると起きる) があっても、自分の窓は必ず入る。
        Some((lo.min(start), hi.max(end)))
    }

    /// `clips` のノートの始まりを置ける区間。
    #[must_use]
    pub fn note_room(&self, clips: impl IntoIterator<Item = ClipKey>) -> NoteRoom {
        let mut room = NoteRoom::default();
        for key in clips {
            if let Entry::Vacant(e) = room.clips.entry(key)
                && let Some(home) = self.landing_home(key)
            {
                e.insert(ClipRoom { window: home.window, room: home.room });
            }
        }
        room
    }

    /// ノートの入るクリップ `key` への置き場所。
    fn landing_home(&self, key: ClipKey) -> Option<Home> {
        let clip = self.clip_by_key(key)?;
        let content_id = clip.content_id;
        self.clip_contents.get(&content_id)?.notes()?;
        let origin = self.editor_origin_beat(key);
        // アレンジは曲の拍の窓をそのまま使う (中身の拍から戻すと、動かしていない端が誤差の分だけずれる)。
        let window = if self.is_session_clip(key) { clip.content_window() } else { clip.song_window() };
        Some(Home { content_id, origin, window, room: self.clip_room(key)?, need: NOTHING, last_start: f64::NEG_INFINITY })
    }

    /// `wants` を置いた後の姿を求める (曲は変えない)。消えたノートと、ノートの入らないクリップの分は飛ばす。1 つでも
    /// 置けなければ全体を断る。
    ///
    /// - 同じ中身の同じノートを何度動かそうとしても、効くのは先に来た 1 つ。
    /// - 同じ高さで重なったら、いま置いた方が残る ([`resolve_note_overlaps`])。
    /// - 窓が広がるのは、いま置いたノートのためだけ。高さだけ・短くするだけでは広がらない。
    pub fn plan_note_landing(&self, wants: &[NoteWant], range: Option<&RangeCopy>) -> Result<NoteLanding, NoteBlocked> {
        let mut homes: HashMap<ClipKey, Option<Home>> = HashMap::new();
        let puts = self.resolve_puts(wants, &mut homes)?;
        let mut homes: Vec<(ClipKey, Home)> =
            homes.into_iter().filter_map(|(k, h)| Some((k, h.filter(|h| h.need != NOTHING)?))).collect();
        homes.sort_by(|(a, x), (b, y)| {
            a.track_id.cmp(&b.track_id).then(x.window.0.total_cmp(&y.window.0)).then(a.clip_id.cmp(&b.clip_id))
        });
        let mut landing = NoteLanding::default();
        let bar = crate::note_value::beats_per_bar(self.time_sig);
        for (i, (key, home)) in homes.iter().enumerate() {
            let key = *key;
            let mut room = home.room;
            // 1 つの空きへ両側から伸びるとき: 後ろのクリップの必要分の手前までを前のクリップが取り (ノートの尻は切れる)、
            // 残りを後ろのクリップが取る。
            let same_track = |k: ClipKey| k.track_id == key.track_id && !self.is_session_clip(k);
            if same_track(key) {
                let later = homes[i + 1..].iter().take_while(|(k, _)| k.track_id == key.track_id);
                for (_, next) in later.filter(|(k, h)| same_track(*k) && at_or_after(h.window.0, home.window.1)) {
                    let start = next.need.0.min(next.window.0);
                    if at_or_after(home.last_start, start) {
                        return Err(NoteBlocked);
                    }
                    room.1 = room.1.min(start);
                }
                for (_, taken) in landing.windows.iter().filter(|(k, _)| same_track(*k)) {
                    room.0 = room.0.max(taken.1);
                }
            }
            let need = range.map_or(home.need, |range| union(home.need, range.dest));
            // 小節の線の原点は、アレンジは曲の頭、セルはループの頭。
            let phase = if self.is_session_clip(key) { home.window.0 } else { 0.0 };
            let next = grown(home.window, need, (phase, bar), room);
            if next != home.window {
                landing.windows.push((key, next));
            }
        }
        let mut seen = HashSet::new();
        for id in puts.iter().map(|p| p.content_id).filter(|id| seen.insert(*id)) {
            self.place_puts(id, puts.iter().filter(|p| p.content_id == id).collect(), range, &mut landing);
        }
        Ok(landing)
    }

    /// `wants` を中身の拍に直し、クリップごとの置き場所 (`homes`) に、窓へ入れたい区間を集める。
    fn resolve_puts(
        &self,
        wants: &[NoteWant],
        homes: &mut HashMap<ClipKey, Option<Home>>,
    ) -> Result<Vec<Put>, NoteBlocked> {
        let mut notes: HashMap<ContentId, HashMap<u32, &Note>> = HashMap::new();
        let mut moved: HashSet<(ContentId, u32)> = HashSet::new();
        let mut puts = Vec::with_capacity(wants.len());
        for want in wants {
            let clip = want.from();
            let Some(home) = homes.entry(clip).or_insert_with(|| self.landing_home(clip)) else { continue };
            let content_id = home.content_id;
            let (old, source, is_move) = match &want.source {
                NoteSource::New { note, .. } => (&**note, None, false),
                NoteSource::Move(key) | NoteSource::Copy(key) => {
                    let all = || self.clip_contents.get(&content_id).and_then(ClipContent::notes).unwrap_or_default();
                    let index = notes.entry(content_id).or_insert_with(|| all().iter().map(|n| (n.id, n)).collect());
                    let Some(&note) = index.get(&key.note) else { continue };
                    (note, Some(key.note), matches!(want.source, NoteSource::Move(_)))
                }
            };
            if let Some(id) = source
                && is_move
                && !moved.insert((content_id, id))
            {
                continue;
            }
            let from = home.origin + old.start_beat;
            let hidden = source.is_some() && !beat_in_span(from, home.window.0, home.window.1);
            let mut note = old.clone();
            note.pitch = want.pitch;
            let start = want.start - home.origin;
            let start_moved = !is_move || (start - old.start_beat).abs() > SAME_PLACE;
            if start_moved {
                note.start_beat = start;
            }
            if let Some(len) = want.len.filter(|len| (len - old.duration_beats).abs() > SAME_PLACE) {
                // もともと最短より短いノートは、その長さが下限 (端を引いた絵と同じ)。
                note.duration_beats = len.max(MIN_NOTE_LEN_BEATS.min(old.duration_beats));
            }
            let end_later = !is_move || end_of(&note) > end_of(old) + SAME_PLACE;
            let start_earlier = note.start_beat < old.start_beat - SAME_PLACE;
            let outside = !beat_in_span(home.origin + note.start_beat, home.window.0, home.window.1);
            // 隠れているノートを短くしただけなら広げない。
            let grows = end_later || (outside && (start_earlier || (start_moved && !hidden)));
            let changed = !is_move || note != *old;
            puts.push(Put { clip, content_id, source, is_move, note, changed, from, hidden, start_moved, grows });
        }
        // 鳴っているノートと一緒なら、隠れたノートは付いていくだけ ([`NoteRoom::bounds`])。
        let led = puts.iter().any(|p| p.source.is_some() && !p.hidden);
        for put in puts.iter().filter(|p| !(led && p.hidden)) {
            let Some(Some(home)) = homes.get_mut(&put.clip) else { continue };
            let placeable = |beat| beat_in_span(beat, home.room.0, home.room.1);
            let placed = (home.origin + put.note.start_beat, home.origin + end_of(&put.note));
            if !placeable(placed.0) {
                if put.start_moved && (!put.hidden || placeable(put.from)) {
                    return Err(NoteBlocked);
                }
            } else if put.grows {
                home.need = union(home.need, placed);
                home.last_start = home.last_start.max(placed.0);
            }
        }
        Ok(puts)
    }

    /// 中身 `id` に `puts` を置く。
    fn place_puts(&self, id: ContentId, puts: Vec<&Put>, range: Option<&RangeCopy>, landing: &mut NoteLanding) {
        let key = |put: &Put, note| NoteKey { clip: put.clip, note };
        if !puts.iter().any(|p| p.changed) {
            landing.placed.extend(puts.iter().filter_map(|p| Some(key(p, p.source?))));
            return;
        }
        let Some(ClipContent::Midi(content)) = self.clip_contents.get(&id) else { return };
        let mut content = content.clone();
        if let Some((range, first)) = range.zip(puts.first()) {
            let sources: HashSet<u32> = puts.iter().filter_map(|p| p.source).collect();
            let origin = self.editor_origin_beat(first.clip);
            let dest = (range.dest.0 - origin, range.dest.1 - origin);
            // 行は中身で比べる (リンクした写しや割った片では、選んだ側と写した側の住所が違うことがある)。
            let same_content = |key| self.clip_by_key(key).is_some_and(|c| c.content_id == id);
            let rows: HashSet<u8> = range.rows.iter().filter(|row| same_content(row.0)).map(|row| row.1).collect();
            // 残すと、次の `D` で一緒に写されて増えていく。
            let replaced = |n: &Note| rows.contains(&n.pitch) && super::spans_overlap((n.start_beat, end_of(n)), dest);
            content.notes.retain(|n| sources.contains(&n.id) || !replaced(n));
        }
        let moves = puts.iter().filter(|p| p.is_move).filter_map(|p| Some((p.source?, &p.note)));
        let mut written = edit_notes(&mut content.notes, moves, Note::clone_from);
        let mut placed: Vec<NoteKey> = Vec::with_capacity(puts.len());
        for put in puts {
            let note = match put.source.filter(|_| put.is_move) {
                Some(id) => id,
                None => {
                    // 元の id (別の中身や写しの元のもの) は使わない — id は中身の中で一意。
                    let id = content.alloc_note_id();
                    content.notes.push(Note { id, ..put.note.clone() });
                    written.push(id);
                    id
                }
            };
            placed.push(key(put, note));
        }
        resolve_note_overlaps(&mut content.notes, &written);
        let alive: HashSet<u32> = content.notes.iter().map(|n| n.id).collect();
        landing.placed.extend(placed.into_iter().filter(|k| alive.contains(&k.note)));
        landing.contents.push((id, content));
    }

    /// [`Self::plan_note_landing`] の結果を曲へ書く。返り値は置いたノート。
    pub fn land_notes(&mut self, landing: NoteLanding) -> Vec<NoteKey> {
        for (id, content) in landing.contents {
            self.clip_contents.insert(id, ClipContent::Midi(content));
        }
        for (key, (start, end)) in landing.windows {
            let is_cell = self.is_session_clip(key);
            let Some(clip) = self.clip_by_key_mut(key) else { continue };
            // 空きの中で伸ばすだけなので、窓の値だけを書く。[`Self::trim_clip`] は新しい窓の全体で隣を削るので、もともと
            // 重なっていたクリップ (テンポを上げたオーディオ) まで切ってしまう。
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
pub fn resolve_note_overlaps(notes: &mut Vec<Note>, winners: &[u32]) {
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
        // 勝つ側は互いに重ならず開始順なので、終わりも昇順。相手ごとに、重なりうる所だけを当てる。
        let won: Vec<Span> = won.iter().map(|&w| span(&notes[w])).filter(|(start, end)| *end > start + BEAT_EPS).collect();
        for l in lost {
            let (start, end) = span(&notes[l]);
            let first = won.partition_point(|w| w.1 <= start);
            let hits = won[first..].iter().take_while(|w| w.0 < end);
            deleted[l] = hits.into_iter().any(|&w| !yield_to(&mut notes[l], w));
        }
    }
    let mut dead = deleted.into_iter();
    notes.retain(|_| !dead.next().unwrap_or(false));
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
    use super::*;
    use crate::model::{Clip, Track};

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

    /// 頭が 8 拍・中身の頭を 1 拍詰めた 1 小節のクリップ (中身の 0 拍 = 曲の 7 拍) の、曲の 9 拍のノートを動かす。
    /// 前のクリップは 2 拍で終わり、次のクリップは 21 拍から。窓は小節線まで、隣があればその手前まで広がる。
    #[test]
    fn 置いた所が空きなら小節の線まで窓が伸びる() {
        let cases = [
            (10.0, 1.0, Some((8.0, 12.0)), "窓の中"),
            (7.5, 1.0, Some((4.0, 12.0)), "左の空き"),
            (3.0, 1.0, Some((2.0, 12.0)), "左の隣の手前"),
            (1.0, 1.0, None, "左の隣の上"),
            (11.5, 1.0, Some((8.0, 16.0)), "尻だけはみ出す"),
            (13.0, 1.0, Some((8.0, 16.0)), "右の空き"),
            (12.0, 4.0, Some((8.0, 16.0)), "小節の線ちょうどで終わる"),
            (20.0, 4.0, Some((8.0, 21.0)), "尻が右の隣にかかる"),
            (21.0, 1.0, None, "右の隣の上"),
        ];
        for (start, len, want, what) in cases {
            let mut song = song(&[(1, 8.0, 4.0, 1.0), (2, 0.0, 2.0, 0.0), (3, 21.0, 4.0, 0.0)], &[(2.0, 1.0, 60)]);
            let landing = song.plan_note_landing(&[put(1, 1, start, len)], None);
            assert_eq!(landing.is_ok(), want.is_some(), "{what}");
            let Some(want) = want else { continue };
            assert_eq!(song.land_notes(landing.expect(what)), [NoteKey { clip: key(1), note: 1 }], "{what}");
            assert_eq!(window(&song, 1), want, "{what}");
            assert_eq!(spans(&song, 1), [(start, len)], "{what}");
            assert_eq!((window(&song, 2), window(&song, 3)), ((0.0, 2.0), (21.0, 25.0)), "{what}: 隣は変わらない");
        }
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
        assert_eq!(song.land_notes(landing).len(), 1);
        assert_eq!(spans(&song, 1), [(1.0, 1.0), (2.0, 1.0)]);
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
        let song = song(&[(1, 8.0, 4.0, 0.0), (2, 0.0, 6.5, 0.0), (3, 14.5, 4.0, 0.0)], &[]);
        let room = song.note_room([key(1)]);
        let settle = |delta, unit| room.settle([9.0, 10.0].map(|s| (key(1), s)).into_iter(), delta, NoteStop { phase: 0.0, unit });
        assert_eq!(settle(-1.0, Some(1.0)), -1.0);
        assert_eq!(settle(-5.0, Some(1.0)), -2.5);
        assert_eq!(settle(9.0, Some(1.0)), 4.0);
        assert_eq!(settle(9.0, None), 4.5 - MIN_NOTE_LEN_BEATS);
        // 格子に乗っていない始まりを、格子の線の上で止める (動かした量は線の位置から逆算する)。
        let at_half = room.settle([(key(1), 9.5)].into_iter(), 9.0, NoteStop { phase: -9.5, unit: Some(1.0) });
        assert_eq!(at_half, 4.5);
    }

    /// 割った片には、隣の片の上に隠れたノートが混ざっている。全部を選んで動かしても、隠れたノートのせいで止まらない。
    /// 隠れたノートは隠れたまま同じだけ動き、クリップは変わらない。
    #[test]
    fn 隠れたノートが混ざっても動かせる() {
        let mut song = song(&[(1, 0.0, 4.0, 0.0), (2, 4.0, 4.0, 4.0)], &[(2.0, 1.0, 60), (5.0, 1.0, 60)]);
        let stop = NoteStop { phase: 0.0, unit: Some(0.5) };
        for delta in [0.5, -0.5] {
            let starts = [2.0, 5.0].map(|start| (key(1), start));
            assert_eq!(song.note_room([key(1)]).settle(starts.into_iter(), delta, stop), delta);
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
        // 見えていたノートを隣の上へ動かすのは断る。
        assert_eq!(song.plan_note_landing(&[put(1, 1, 4.5, 1.0)], None), Err(NoteBlocked));
        song.tracks[0].clips.pop();
        assert!(song.plan_note_landing(&[put(1, 1, 4.5, 1.0)], None).is_ok());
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

    /// テンポを上げると、秒で長さの決まるオーディオのクリップは次のクリップに重なる。伸びる窓が、その分を削らない。
    #[test]
    fn もともと重なっていた隣のクリップは削らない() {
        let mut song = song(&[(1, 0.0, 6.0, 0.0), (2, 4.0, 4.0, 0.0)], &[(1.0, 1.0, 60)]);
        let landing = song.plan_note_landing(&[put(2, 1, 9.0, 1.0)], None).expect("右は空き");
        song.land_notes(landing);
        assert_eq!((window(&song, 1), window(&song, 2)), ((0.0, 6.0), (4.0, 12.0)));
        // 丸ごと覆われているなら、その上へは広げない。
        song.tracks[0].clips[0].length_beats = 20.0;
        assert_eq!(song.plan_note_landing(&[put(2, 1, 13.0, 1.0)], None), Err(NoteBlocked));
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

#[cfg(test)]
mod note_overlap_tests {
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
