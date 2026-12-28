//! **ノートを置ける所**: トラックのクリップの並びから、拍ごとに「そこに置いたノートがどのクリップのものになるか」を引く
//! (`docs/plan_note_ownership.md` §1「落ち先」)。
//!
//! 落ち先を決めるのはこのファイルの [`NoteLane::owner`] だけで、掴んでいる間の引き戻し ([`NoteLimits::settle`]) と
//! 置く計算 ([`Song::plan_note_landing`]) が同じ並びを見る。拍はピアノロールの軸の拍 ([`Song::editor_origin_beat`])。

use std::collections::HashMap;

use super::{BEAT_EPS, ClipKey, MIN_NOTE_LEN_BEATS, Song, at_or_after, beat_in_span, same_beat};

/// 区間 `(頭, 末尾)` (軸の拍)。
pub(super) type Span = (f64, f64);

/// 限りが無い区間。
pub(super) const EVERYWHERE: Span = (f64::NEG_INFINITY, f64::INFINITY);

/// トラックを、クリップの端で割った 1 区間。
#[derive(Debug, Clone)]
struct Stretch {
    span: Span,
    /// ここにあるクリップと、ノートの入るクリップか (始まりの順)。空なら空き。前の版で保存した曲には、
    /// 重なったクリップが残っていることがあるので、2 つ以上のことがある。
    on: Vec<(ClipKey, bool)>,
}

impl Stretch {
    /// ここのノートの入るクリップ。重なっていれば `from`、無ければ後から始まるもの。
    fn note_clip(&self, from: ClipKey) -> Option<ClipKey> {
        let clips = || self.on.iter().filter(|(_, notes)| *notes).map(|(key, _)| *key);
        clips().find(|key| *key == from).or_else(|| clips().next_back())
    }

    fn takes_notes(&self) -> bool {
        self.on.iter().any(|(_, notes)| *notes)
    }
}

/// トラック 1 本のアレンジの並び。曲の頭から終わりの無い空きまでを、隙間なく覆う。空きどうしは隣り合わない。
#[derive(Debug, Clone, Default)]
pub(super) struct NoteLane {
    stretches: Vec<Stretch>,
    /// ノートを置けない区間 (昇順。続く区間は 1 つにしてある)。
    blocked: Vec<Span>,
}

impl NoteLane {
    /// `clips` = `(クリップ, 窓, ノートの入るクリップか)`。
    fn new(mut clips: Vec<(ClipKey, Span, bool)>) -> Self {
        clips.retain(|(_, (start, end), _)| end - start > BEAT_EPS);
        clips.sort_by(|a, b| a.1.0.total_cmp(&b.1.0));
        let mut edges: Vec<f64> = clips.iter().flat_map(|(_, span, _)| [span.0, span.1]).chain([0.0]).collect();
        edges.retain(|e| *e >= 0.0);
        edges.sort_by(f64::total_cmp);
        edges.dedup_by(|b, a| same_beat(*a, *b));
        edges.push(f64::INFINITY);
        let mut stretches = Vec::with_capacity(edges.len());
        let mut waiting = clips.into_iter().peekable();
        let mut active: Vec<(ClipKey, Span, bool)> = Vec::new();
        for pair in edges.windows(2) {
            let span = (pair[0], pair[1]);
            while let Some(clip) = waiting.next_if(|(_, window, _)| at_or_after(span.0, window.0)) {
                active.push(clip);
            }
            active.retain(|(_, window, _)| !at_or_after(span.0, window.1));
            stretches.push(Stretch { span, on: active.iter().map(|(key, _, notes)| (*key, *notes)).collect() });
        }
        let mut lane = Self { stretches, blocked: vec![(f64::NEG_INFINITY, 0.0)] };
        for i in 0..lane.stretches.len() {
            let here = &lane.stretches[i];
            let near = |j: Option<usize>| j.and_then(|j| lane.stretches.get(j)).is_some_and(Stretch::takes_notes);
            if here.takes_notes() || here.on.is_empty() && (near(i.checked_sub(1)) || near(Some(i + 1))) {
                continue;
            }
            let (start, end) = here.span;
            match lane.blocked.last_mut().filter(|b| b.1 == start) {
                Some(last) => last.1 = end,
                None => lane.blocked.push((start, end)),
            }
        }
        lane
    }

    /// 拍 `start` に置いたノートのクリップ。`from` = 元のクリップとその窓の頭。置けなければ `None`。
    ///
    /// 空きでは、そこに接するクリップのうち `from` から見て来た側のもの (`from` が接していれば必ず `from`)。それがノートの
    /// 入らないクリップなら反対側。
    pub(super) fn owner(&self, from: (ClipKey, f64), start: f64) -> Option<ClipKey> {
        let i = self.stretches.partition_point(|s| at_or_after(start, s.span.0)).checked_sub(1)?;
        let here = &self.stretches[i];
        if !here.on.is_empty() {
            return here.note_clip(from.0);
        }
        let near = |j: Option<usize>| self.stretches.get(j?)?.note_clip(from.0);
        let (left, right) = (near(i.checked_sub(1)), near(Some(i + 1)));
        if at_or_after(from.1, here.span.1) { right.or(left) } else { left.or(right) }
    }

    /// 拍 `start` が、ノートを置けない区間にあるなら、その区間。
    pub(super) fn blocked_at(&self, start: f64) -> Option<Span> {
        let i = self.blocked.partition_point(|b| at_or_after(start, b.0)).checked_sub(1)?;
        self.blocked.get(i).copied().filter(|b| beat_in_span(start, b.0, b.1))
    }

    /// 窓が `window` のクリップを、両側の空きへ広げられる範囲。
    fn room(&self, window: Span) -> Span {
        let gap = |s: &&Stretch| s.on.is_empty();
        let before = self.stretches.iter().find(|s| same_beat(s.span.1, window.0)).filter(gap);
        let after = self.stretches.iter().find(|s| same_beat(s.span.0, window.1)).filter(gap);
        (before.map_or(window.0, |s| s.span.0), after.map_or(window.1, |s| s.span.1))
    }
}

/// クリップ 1 つの、今の窓と、窓を広げられる範囲 (軸の拍)。
#[derive(Debug, Clone, Copy)]
pub(super) struct ClipRoom {
    pub(super) window: Span,
    pub(super) room: Span,
    /// ランチャーのセルか。セルは時間軸に居ないので、限りが無く、ノートはいつも自分のもの。
    pub(super) cell: bool,
}

/// ノートを置ける所。ドラッグの間は掴んだときに 1 回だけ作る。
#[derive(Debug, Clone, Default)]
pub struct NoteRoom {
    clips: HashMap<ClipKey, ClipRoom>,
    lanes: HashMap<u32, NoteLane>,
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

/// 重なる区間と続く区間を 1 つにして、昇順に並べる。
fn merge_spans(spans: &mut Vec<Span>) {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    spans.dedup_by(|next, last| {
        let joins = at_or_after(last.1, next.0);
        if joins {
            last.1 = last.1.max(next.1);
        }
        joins
    });
}

/// 一緒に動かすノートの、止まる所 ([`NoteRoom::limits`])。
#[derive(Debug, Clone, Default)]
pub struct NoteLimits {
    /// どれかのノートが置けない所に着く移動量の区間 (昇順、重ならない)。
    blocked: Vec<Span>,
}

impl NoteLimits {
    /// もう `moved` だけ動かした所から見た、止まる所。
    #[must_use]
    pub fn after(&self, moved: f64) -> Self {
        Self { blocked: self.blocked.iter().map(|(lo, hi)| (lo - moved, hi - moved)).collect() }
    }

    /// 移動量 `delta` を、全部のノートが置ける所まで、元の所へ向けて引き戻す。途中に置けない所があっても、飛び越えた先に
    /// 全部が置けるならそのまま。
    ///
    /// 1 つずつ止めると並びが崩れ、逆へ動かしても元に戻らないので、全部に同じ量を返す。左は端ちょうどで止まり、右は
    /// 端の手前の線 (`stop`) で止まる — 端すれすれに置くと、ほとんど鳴らないノートができる。
    #[must_use]
    pub fn settle(&self, mut delta: f64, stop: NoteStop) -> f64 {
        let before = self.blocked.partition_point(|b| at_or_after(delta, b.0));
        // 手前の線が、さらに手前の区間に入ることがある (線の間隔が広いと、間の区間を飛び越える)。
        for &(lo, hi) in self.blocked[..before].iter().rev() {
            if !at_or_after(delta, lo) {
                continue;
            }
            if at_or_after(delta, hi) {
                break;
            }
            if delta < 0.0 {
                return hi.min(0.0);
            }
            delta = stop.rightward(delta, lo);
        }
        delta
    }
}

impl NoteRoom {
    pub(super) fn clip(&self, key: ClipKey) -> Option<ClipRoom> {
        self.clips.get(&key).copied()
    }

    /// クリップ `key` のトラックの並び。セルなら `None`。
    pub(super) fn lane(&self, key: ClipKey) -> Option<&NoteLane> {
        self.clips.get(&key).filter(|c| !c.cell).and_then(|_| self.lanes.get(&key.track_id))
    }

    /// クリップ `key` の拍 `start` で始まるノートが、窓の中に居る (鳴る) か。
    #[must_use]
    pub fn sounds(&self, key: ClipKey, start: f64) -> bool {
        self.clips.get(&key).is_some_and(|c| beat_in_span(start, c.window.0, c.window.1))
    }

    /// クリップ `key` の拍 `start` にあるノートを縛る並び。縛らないなら `None`。`led` = 一緒に動かすノートに、鳴っている
    /// ものがある。
    ///
    /// 窓の外に隠れたノートは、鳴っているノートと一緒なら**付いていくだけ** (縛らず、窓も広げない) — 混ざっただけで全部が
    /// 動かなくなったり、隠れていたノートが鳴り出したりしないように。もともと置けない所に居るノートも縛らない。
    /// [`Song::plan_note_landing`] も同じ扱い。
    fn binding(&self, key: ClipKey, start: f64, led: bool) -> Option<&NoteLane> {
        self.lane(key).filter(|lane| (!led || self.sounds(key, start)) && lane.blocked_at(start).is_none())
    }

    /// 拍 `start` から `to` へ動かすクリップ `key` のノートが、置けない所に着くなら、その区間。
    #[must_use]
    pub fn blocked(&self, key: ClipKey, start: f64, to: f64, led: bool) -> Option<Span> {
        self.binding(key, start, led)?.blocked_at(to)
    }

    /// `starts` (クリップと始まり) を同じ量だけ動かすときの、止まる所。掴んだときに 1 回だけ作る。
    #[must_use]
    pub fn limits(&self, starts: impl Iterator<Item = (ClipKey, f64)> + Clone) -> NoteLimits {
        let led = starts.clone().any(|(key, start)| self.sounds(key, start));
        let mut bound: Vec<(u32, f64)> =
            starts.filter(|&(key, start)| self.binding(key, start, led).is_some()).map(|(key, start)| (key.track_id, start)).collect();
        bound.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        bound.dedup();
        let mut blocked: Vec<Span> = Vec::new();
        let mut merged = 0;
        for (track, start) in bound {
            let spans = self.lanes.get(&track).map_or(&[][..], |lane| lane.blocked.as_slice());
            blocked.extend(spans.iter().map(|(lo, hi)| (lo - start, hi - start)));
            // ノート数 × 区間の数を溜め込まないよう、倍に増えるたびにまとめる。
            if blocked.len() > 2 * merged + 1024 {
                merge_spans(&mut blocked);
                merged = blocked.len();
            }
        }
        merge_spans(&mut blocked);
        NoteLimits { blocked }
    }

    /// 左端だけを引く移動量 `delta` を引き戻す ([`NoteLimits::settle`] と同じ止まり方)。ノートは今のクリップのまま: 左は隣との境目
    /// まで、右は、短くして隠れてしまわないよう窓の終わりの手前まで。
    #[must_use]
    pub fn settle_left_edge(
        &self,
        starts: impl Iterator<Item = (ClipKey, f64)> + Clone,
        delta: f64,
        stop: NoteStop,
    ) -> f64 {
        let led = starts.clone().any(|(key, start)| self.sounds(key, start));
        let (lo, hi) = starts.fold(EVERYWHERE, |(lo, hi), (key, start)| {
            let bounds = match self.clips.get(&key) {
                Some(c) if self.sounds(key, start) => (c.room.0, c.window.1),
                Some(c) if !led && beat_in_span(start, c.room.0, c.room.1) => c.room,
                _ => EVERYWHERE,
            };
            (lo.max(bounds.0 - start), hi.min(bounds.1 - start))
        });
        if delta < 0.0 { delta.max(lo.min(0.0)) } else { stop.rightward(delta, hi) }
    }
}

impl Song {
    /// `clips` のノートを置ける所。
    #[must_use]
    pub fn note_room(&self, clips: impl IntoIterator<Item = ClipKey>) -> NoteRoom {
        let mut room = NoteRoom::default();
        for key in clips {
            self.add_note_room(&mut room, key);
        }
        room
    }

    /// `room` にクリップ `key` を足す。
    pub(super) fn add_note_room(&self, room: &mut NoteRoom, key: ClipKey) {
        if room.clips.contains_key(&key) {
            return;
        }
        let Some(clip) = self.clip_by_key(key) else { return };
        // アレンジは曲の拍の窓をそのまま使う (中身の拍から戻すと、動かしていない端が誤差の分だけずれる)。
        let found = if self.is_session_clip(key) {
            ClipRoom { window: clip.content_window(), room: EVERYWHERE, cell: true }
        } else {
            let lane = room.lanes.entry(key.track_id).or_insert_with(|| self.note_lane(key.track_id));
            let window = clip.song_window();
            ClipRoom { window, room: lane.room(window), cell: false }
        };
        room.clips.insert(key, found);
    }

    fn note_lane(&self, track_id: u32) -> NoteLane {
        let clips = self.track_by_id(track_id).map_or(&[][..], |t| t.clips.as_slice());
        let takes_notes = |c: &super::Clip| self.clip_contents.get(&c.content_id).is_some_and(|c| c.notes().is_some());
        NoteLane::new(
            clips.iter().map(|c| (ClipKey { track_id, clip_id: c.id }, c.song_window(), takes_notes(c))).collect(),
        )
    }
}
