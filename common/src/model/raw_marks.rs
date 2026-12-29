//! **元の速さで読む音声の event ([`AudioEvent::reads_in_real_time`]) の、隠れた頭の素材の位置**。
//!
//! 元の速さの音は拍ではなく流れた時間で進むので、「見えている頭が take の頭から何拍後か」だけでは、頭の素材が決まらない:
//! テンポの違う所へ動かす・セルにする・ほかの場所のテンポを変えると、同じ拍が別の素材になる。なので take の拍と素材の位置を
//! 結ぶ印 ([`RawMark`]) を event が持つ。
//!
//! - **読み方は 1 つ**: 見えている頭の素材は印で引き ([`AudioEvent::raw_pos`])、そこから先 (とクロスフェードで手前へ張り出した所) は、
//!   曲のその場所で流れる時間で進む。再生・波形・コードの記録・詰め直しが同じこれを使う。
//! - **印はいつも在り、いつも今の場所と合っている**: 編集のたびに [`Song::settle_raw_marks`] が、見えている頭の素材を保ったまま、
//!   今の場所のテンポで引き直す。だから窓を動かす編集 (分割・trim・上書き・貼り付けなど) は、テンポを知らずに窓だけを動かせる。
//! - 印は曲線を必要な所だけで持つ (一定のテンポなら 1 つ)。引き直しは作り直しなので、編集を重ねても増えない。

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use super::{AudioEvent, BEAT_EPS, Clip, ClipContent, ClipKey, ContentId, RawMark, Song, StretchMode};
use crate::tempo_map::TempoMap;

/// 印どうしをつなぐ曲線に許すずれ (素材の frame)。
const FIT_TOLERANCE: f64 = 0.25;

/// 今の場所と合っているとみなすずれ (素材の frame)。
const SETTLED_TOLERANCE: f64 = 0.5;

/// 分割の片どうしが続いているとみなすずれ (素材の frame)。
const JOIN_TOLERANCE: f64 = 2.0;

/// 同じ頭とみなすずれ (素材の frame)。これより大きければ印で留める。
const HEAD_TOLERANCE: f64 = 0.01;

/// 同じ event を別の拍から見せるクリップの頭の素材を留める幅 (拍)。
const PIN_BEATS: f64 = 1e-6;

/// 印の列 (`beat` の昇順) が拍 `beat` に結ぶ素材の位置。外側は端の印の速さで延ばす。
#[must_use]
pub fn raw_pos_at(marks: &[RawMark], beat: f64) -> Option<f64> {
    let next = marks.partition_point(|m| m.beat <= beat);
    let line = |m: &RawMark| m.pos + (beat - m.beat) * m.speed;
    let (Some(a), Some(b)) = (next.checked_sub(1).and_then(|i| marks.get(i)), marks.get(next)) else {
        return if next == 0 { marks.first() } else { marks.last() }.map(line);
    };
    // 両端の位置と速さを通る 3 次曲線。
    let width = b.beat - a.beat;
    let t = (beat - a.beat) / width;
    let (u, rise) = (1.0 - t, b.pos - a.pos);
    Some(a.pos + rise * t * t * (3.0 - 2.0 * t) + width * t * u * (a.speed * u - b.speed * t))
}

impl AudioEvent {
    /// 素材を元の速さで読み続けるか (切れ目の無い Slice は、全体が 1 つのスライス)。
    #[must_use]
    pub fn reads_in_real_time(&self) -> bool {
        self.stretch_mode == StretchMode::Raw || (self.stretch_mode == StretchMode::Slice && self.onsets.is_empty())
    }

    /// 印が take の拍 `beat` に結ぶ素材の位置 ([`raw_pos_at`])。
    #[must_use]
    pub fn raw_pos(&self, beat: f64) -> Option<f64> {
        raw_pos_at(&self.raw_marks, beat)
    }

    /// 元の速さで読む event が、take の頭 (0 拍) で読む素材の位置 (source 窓の頭から、読む向きの frame。負なら、まだ素材が始まって
    /// いない)。見えている頭 — event の頭から `seen_from` 拍後 (クリップの窓が頭を隠していなければ 0) — の素材を印で引き、
    /// `advance(a, b)` (take の拍 `a` から `b` までに進む frame。移調で速く読む分も含む) で戻す。take の頭から読むのと
    /// 1 frame も違わなければ、ちょうど 0。
    #[must_use]
    pub fn raw_start(&self, seen_from: f64, advance: &dyn Fn(f64, f64) -> f64) -> f64 {
        let head = self.take_head_beats + seen_from.max(0.0);
        let start = self.raw_pos(head).map_or(0.0, |pos| pos - advance(0.0, head));
        if start.abs() > 1.0 { start } else { 0.0 }
    }

    /// 分割の片 `self` の終わりの素材が、`next` の頭の素材に続くか (どちらかに印が無ければ、拍だけで決まる)。
    pub(super) fn raw_continues_into(&self, next: &Self) -> bool {
        match (self.raw_pos(next.take_head_beats), next.raw_pos(next.take_head_beats)) {
            (Some(end), Some(head)) => (end - head).abs() <= JOIN_TOLERANCE,
            _ => true,
        }
    }

    /// take の端から、窓の外の素材 `available` frame まで伸ばせる (拍, 端が source 窓からはみ出している frame, 1 拍に進む frame)。
    /// はみ出しが負なら、窓の中に余りがある。
    fn raw_reach(&self, at_end: bool, available: u64) -> Option<(f64, f64, f64)> {
        #[allow(clippy::cast_precision_loss)]
        let (window, available) = (self.source_window_frames() as f64, available as f64);
        let (over, speed) = if at_end {
            (self.raw_pos(self.take_length_beats())? - window, self.raw_marks.last()?.speed)
        } else {
            (-self.raw_pos(0.0)?, self.raw_marks.first()?.speed)
        };
        Some((((available - over) / speed).max(0.0), over, speed))
    }

    /// take の端の先に、素材が残っている拍。印の無い event は `None`。
    pub(super) fn raw_room(&self, at_end: bool, available: u64) -> Option<f64> {
        self.raw_reach(at_end, available).map(|(room, ..)| room)
    }

    /// take を頭の手前 / 尻の先へ伸ばすとき、source 窓へ足す frame と、実際に伸ばせる拍。伸ばせなければ `None`。
    pub(super) fn raw_extension(&self, at_end: bool, beats: f64, available: u64) -> Option<(u64, f64)> {
        let (room, over, speed) = self.raw_reach(at_end, available)?;
        let granted = beats.min(room);
        if granted.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let frames = (over + granted * speed).ceil().max(0.0) as u64;
        Some((frames.min(available), granted))
    }

    /// 印を保存・貼り付けの値として使えるか。使えなければ捨てる (次の編集で作り直す)。
    pub fn sanitize_raw_marks(&mut self) {
        let finite = |m: &RawMark| m.beat.is_finite() && m.pos.is_finite() && m.speed.is_finite() && m.speed > 0.0;
        if !(self.raw_marks.iter().all(finite) && self.raw_marks.is_sorted_by(|a, b| a.beat <= b.beat)) {
            self.raw_marks.clear();
        }
    }
}

/// クリップ 1 つから見た中身。
#[derive(Clone, Copy)]
struct View {
    key: ClipKey,
    /// content の 0 拍が居る曲の拍。ランチャーのセルは曲のどこで鳴るか決まらないので `None` (曲の基本のテンポで測る)。
    origin: Option<f64>,
    window: (f64, f64),
}

/// 見えている頭: take の拍と、take の頭が居る曲の拍。
#[derive(Clone, Copy)]
struct Head {
    beat: f64,
    take_start: Option<f64>,
}

impl View {
    fn of(key: ClipKey, clip: &Clip, is_cell: bool) -> Self {
        Self { key, origin: (!is_cell).then(|| clip.content_origin_beat()), window: clip.content_window() }
    }

    fn head(&self, e: &AudioEvent) -> Head {
        let hidden = (self.window.0 - e.event_start_in_clip_beats).max(0.0);
        Head { beat: e.take_head_beats + hidden, take_start: self.origin.map(|o| o + e.take_start_in_clip_beats()) }
    }

    fn shows(&self, e: &AudioEvent) -> bool {
        let (start, end) = (e.event_start_in_clip_beats, e.event_start_in_clip_beats + e.event_length_beats);
        start < self.window.1 && end > self.window.0
    }
}

/// 曲のテンポの上で、元の速さで進む量。
struct Clock {
    /// テンポカーブがある曲だけ。
    curve: Option<TempoMap>,
    bpm: f64,
}

impl Clock {
    fn of(song: &Song) -> Self {
        let curve = crate::tempo_map::has_tempo_automation(song).then(|| TempoMap::from_song(song));
        Self { curve, bpm: f64::from(song.bpm.max(1.0)) }
    }

    /// take の拍 `a` から `b` までに流れる秒数。
    fn seconds(&self, take_start: Option<f64>, a: f64, b: f64) -> f64 {
        match (&self.curve, take_start) {
            (Some(map), Some(start)) => map.seconds_between(start + a, start + b),
            _ => (b - a) * 60.0 / self.bpm,
        }
    }

    /// 頭 `head` で素材 `pos` を読み、1 秒に `rate` frame 進む take (長さ `len` 拍) の印。`exact` の拍は、近似せずに通る。
    fn marks(&self, head: Head, pos: f64, rate: f64, len: f64, exact: &[f64]) -> Vec<RawMark> {
        let at = |beat: f64| pos + self.seconds(head.take_start, head.beat, beat) * rate;
        let (Some(map), Some(start)) = (&self.curve, head.take_start) else {
            return vec![RawMark { beat: 0.0, pos: at(0.0), speed: rate * 60.0 / self.bpm }];
        };
        let inside = |b: &f64| *b > BEAT_EPS && *b < len - BEAT_EPS;
        let mut ends: Vec<f64> = exact.iter().copied().filter(inside).chain([0.0, len]).collect();
        ends.sort_by(f64::total_cmp);
        ends.dedup();
        let mut out = Vec::new();
        for w in ends.windows(2) {
            let between = map.marks_between(start + w[0], start + w[1]).map(|b| b - start);
            let between = between.filter(|b| *b > w[0] + BEAT_EPS && *b < w[1] - BEAT_EPS);
            let nodes: Vec<(f64, f64)> = std::iter::once(w[0]).chain(between).chain([w[1]]).map(|b| (b, at(b))).collect();
            fit(&nodes, &mut out);
        }
        out
    }
}

/// 折れ線 `nodes` (拍, 位置) を、位置と速さを通る 3 次曲線の列にして足す。ずれが許す幅を越えれば半分に割り、隣どうしは直線。
fn fit(nodes: &[(f64, f64)], out: &mut Vec<RawMark>) {
    let speed = |i: usize| (nodes[i + 1].1 - nodes[i].1) / (nodes[i + 1].0 - nodes[i].0);
    let last = nodes.len() - 1;
    let mut stack = vec![(0, last)];
    while let Some((i, j)) = stack.pop() {
        // 折れ線の角の速さは、両側の平均。
        let corner = |k: usize| (speed(k.saturating_sub(1)) + speed(k.min(last - 1))) * 0.5;
        let (from, to) = if j == i + 1 { (speed(i), speed(i)) } else { (corner(i), corner(j)) };
        let piece = [(i, from), (j, to)].map(|(k, speed)| RawMark { beat: nodes[k].0, pos: nodes[k].1, speed });
        let off = |&(beat, pos): &(f64, f64)| raw_pos_at(&piece, beat).is_none_or(|p| (p - pos).abs() > FIT_TOLERANCE);
        if nodes[i + 1..j].iter().any(off) {
            let mid = usize::midpoint(i, j);
            stack.extend([(mid, j), (i, mid)]);
            continue;
        }
        if out.last() != Some(&piece[0]) {
            out.push(piece[0]);
        }
        out.push(piece[1]);
    }
}

/// 1 拍に進む frame の下限 (印の速さは、伸ばせる拍を求める割り算に使う)。
const MIN_SPEED: f64 = 1.0;

/// `marks` のうち拍 `beat` だけを `pos` にする。
fn pin(marks: &mut Vec<RawMark>, beat: f64, pos: f64) {
    let around = [-2.0, -1.0, 1.0, 2.0].map(|n| beat + n * PIN_BEATS);
    let outside = [around[0], around[3]].map(|b| raw_pos_at(marks, b).unwrap_or(pos));
    let speed = |b: f64| (raw_pos_at(marks, b + PIN_BEATS).unwrap_or(pos) - raw_pos_at(marks, b - PIN_BEATS).unwrap_or(pos)) / (2.0 * PIN_BEATS);
    let speed = |b: f64| speed(b).max(MIN_SPEED);
    let (before, after) = (speed(around[0]), speed(around[3]));
    let step = |a: f64, b: f64| ((b - a) / PIN_BEATS).abs().max(MIN_SPEED);
    let new = [
        RawMark { beat: around[0], pos: outside[0], speed: before },
        RawMark { beat: around[0], pos: outside[0], speed: step(outside[0], pos) },
        RawMark { beat: around[1], pos, speed: before },
        RawMark { beat: around[2], pos, speed: after },
        RawMark { beat: around[3], pos: outside[1], speed: step(pos, outside[1]) },
        RawMark { beat: around[3], pos: outside[1], speed: after },
    ];
    marks.retain(|m| m.beat < around[0] || m.beat > around[3]);
    let i = marks.partition_point(|m| m.beat < around[0]);
    marks.splice(i..i, new);
}

/// 2 つの印の列が、同じ拍を同じ素材に結ぶか。
fn agree(a: &[RawMark], b: &[RawMark], len: f64) -> bool {
    let mut beats: Vec<f64> = a.iter().chain(b).map(|m| m.beat).chain([0.0, len]).collect();
    beats.sort_by(f64::total_cmp);
    let between = beats.windows(2).map(|w| f64::midpoint(w[0], w[1]));
    let same = |beat: f64| match (raw_pos_at(a, beat), raw_pos_at(b, beat)) {
        (Some(p), Some(q)) => (p - q).abs() <= SETTLED_TOLERANCE,
        _ => false,
    };
    beats.iter().copied().chain(between).all(same)
}

/// 見えている頭の素材を決める式。引数は (中身, その中の何番目か), event, 頭, テンポ, 1 秒に進む frame。
type HeadPos<'a> = &'a dyn Fn((ContentId, usize), &AudioEvent, &Head, &Clock, f64) -> f64;

/// 編集のたびに曲全体を測り直さないための、印を決めるものの指紋 ([`Song::settle_raw_marks_watched`])。
#[derive(Debug, Default)]
pub struct RawMarksWatch(Option<u64>);

impl Song {
    /// 元の速さで読む event 全部の印を、見えている頭の素材を保ったまま、今の場所のテンポに合わせる (module doc)。変わったら `true`。
    pub fn settle_raw_marks(&mut self) -> bool {
        self.settle(None, None, &|_, e, head, clock, rate| {
            raw_pos_at(&e.raw_marks, head.beat).unwrap_or_else(|| clock.seconds(head.take_start, 0.0, head.beat) * rate)
        })
        .0
    }

    /// [`Self::settle_raw_marks`]。前に合わせた時から、印を決めるもの (テンポ・クリップの窓・event) が変わっていなければ何もしない。
    pub fn settle_raw_marks_watched(&mut self, watch: &mut RawMarksWatch) -> bool {
        let now = self.raw_marks_fingerprint();
        if watch.0 == Some(now) {
            return false;
        }
        let changed = self.settle_raw_marks();
        watch.0 = Some(if changed { self.raw_marks_fingerprint() } else { now });
        changed
    }

    /// `keys` の中身を切る前に、そのクリップの今の場所に印を合わせる (同じ編集の中で動かしてから切っても、切り口の素材が正しい)。
    pub(super) fn settle_raw_marks_of(&mut self, keys: &[ClipKey]) {
        self.settle(Some(keys), None, &|_, e, head, clock, rate| {
            raw_pos_at(&e.raw_marks, head.beat).unwrap_or_else(|| clock.seconds(head.take_start, 0.0, head.beat) * rate)
        });
    }

    /// v59 までのファイル: 隠れた頭の素材を、旧い規則「隠れた拍 × 見えている頭でのテンポ」で求めて印にする (開いただけでは、鳴り
    /// 出す素材が変わらない)。同じ頭を違うテンポで見ているクリップが複数あれば、曲で先にある方に合わせる。返り値は
    /// (頭の隠れた event の数, 合わせられなかった頭の数)。
    pub fn adopt_beat_counted_raw_heads(&mut self) -> (usize, usize) {
        let curve = crate::automation::SongTempoCurve::of(self);
        let base = self.bpm;
        let bpm = |head: &Head| f64::from(head.take_start.map_or(base, |s| curve.at(s + head.beat)).max(1.0));
        let heads: HashMap<(ContentId, usize, u64, u64), f64> = {
            let mut heads = HashMap::new();
            for (id, views) in self.raw_views() {
                let Some(ClipContent::Audio(a)) = self.clip_contents.get(&id) else { continue };
                for (i, e) in a.events.iter().enumerate() {
                    for head in views.iter().map(|v| v.head(e)) {
                        heads.insert(head_id(id, i, &head), head.beat * 60.0 / bpm(&head));
                    }
                }
            }
            heads
        };
        let (_, hidden, conflicts) = self.settle(None, Some(1.0), &|id, _, head, clock, rate| {
            let secs = heads.get(&head_id(id.0, id.1, head)).copied();
            secs.unwrap_or_else(|| clock.seconds(head.take_start, 0.0, head.beat)) * rate
        });
        (hidden, conflicts)
    }

    /// 元の速さで読む event (か、要らなくなった印) を持つ中身と、それを見せるクリップ (曲の順、その後にセル)。
    fn raw_views(&self) -> HashMap<ContentId, Vec<View>> {
        let raw = |c: &ClipContent| matches!(c, ClipContent::Audio(a) if a.events.iter().any(|e| e.reads_in_real_time() || !e.raw_marks.is_empty()));
        let mut views: HashMap<ContentId, Vec<View>> =
            self.clip_contents.iter().filter(|(_, c)| raw(c)).map(|(&id, _)| (id, Vec::new())).collect();
        if views.is_empty() {
            return views;
        }
        for track in &self.tracks {
            let clips = track.clips.iter().map(|c| (c, false)).chain(track.session_clips.iter().map(|c| (&c.clip, true)));
            for (clip, is_cell) in clips {
                if let Some(views) = views.get_mut(&clip.content_id) {
                    views.push(View::of(ClipKey { track_id: track.id, clip_id: clip.id }, clip, is_cell));
                }
            }
        }
        for views in views.values_mut() {
            views.sort_by(|a, b| a.origin.is_none().cmp(&b.origin.is_none()).then((a.window.0 + a.origin.unwrap_or(0.0)).total_cmp(&(b.window.0 + b.origin.unwrap_or(0.0)))));
        }
        views
    }

    /// 印を合わせる本体。`only` = 触る中身を、このクリップの見ているものに絞り、このクリップの場所に合わせる。`conflict_over` =
    /// 同じ頭の素材がこれより違うクリップを数える (frame)。返り値は
    /// (変わったか, 頭の隠れた event の数, 同じ頭を保てなかった数)。
    fn settle(
        &mut self,
        only: Option<&[ClipKey]>,
        conflict_over: Option<f64>,
        pos_of: HeadPos<'_>,
    ) -> (bool, usize, usize) {
        let mut views = self.raw_views();
        if let Some(keys) = only {
            views.retain(|_, v| v.iter().any(|v| keys.contains(&v.key)));
            views.values_mut().for_each(|v| v.sort_by_key(|v| !keys.contains(&v.key)));
        }
        if views.is_empty() {
            return (false, 0, 0);
        }
        let clock = Clock::of(self);
        let (mut changed, mut hidden, mut conflicts) = (false, 0, 0);
        for (id, views) in views {
            let Some(ClipContent::Audio(audio)) = self.clip_contents.get_mut(&id) else { continue };
            for (i, e) in audio.events.iter_mut().enumerate() {
                e.sanitize_raw_marks();
                if !e.reads_in_real_time() {
                    changed |= !std::mem::take(&mut e.raw_marks).is_empty();
                    continue;
                }
                let Some(source) = self.media.audio_sources.get(&e.source_id) else { continue };
                let rate = f64::from(source.sample_rate) * crate::audio_render::pitch_factor(e.pitch_semitones);
                let shown = views.iter().filter(|v| v.shows(e));
                let mut heads: Vec<(Head, f64)> = shown.map(|v| v.head(e)).map(|h| (h, pos_of((id, i), e, &h, &clock, rate))).collect();
                if heads.is_empty() {
                    // どのクリップにも見えていない event は、自分の頭を見せているとみなす。
                    let Some(view) = views.first() else { continue };
                    let head = Head { beat: e.take_head_beats, ..view.head(e) };
                    heads.push((head, pos_of((id, i), e, &head, &clock, rate)));
                }
                let (head, pos) = heads[0];
                let len = e.take_length_beats();
                let exact: Vec<f64> = heads.iter().map(|(h, _)| h.beat).collect();
                let mut marks = clock.marks(head, pos, rate, len, &exact);
                hidden += usize::from(heads.iter().any(|(h, _)| h.beat > BEAT_EPS));
                let mut kept = vec![(head.beat, pos)];
                for (other, pos) in heads.drain(1..) {
                    if let Some(&(_, first)) = kept.iter().find(|(b, _)| (b - other.beat).abs() < 8.0 * PIN_BEATS) {
                        conflicts += usize::from(conflict_over.is_some_and(|over| (first - pos).abs() > over));
                        continue;
                    }
                    kept.push((other.beat, pos));
                    if raw_pos_at(&marks, other.beat).is_some_and(|p| (p - pos).abs() > HEAD_TOLERANCE) {
                        pin(&mut marks, other.beat, pos);
                    }
                }
                if !agree(&e.raw_marks, &marks, len) {
                    e.raw_marks = marks;
                    changed = true;
                }
            }
        }
        (changed, hidden, conflicts)
    }

    /// 印を決めるもの全部の指紋。
    fn raw_marks_fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let views = self.raw_views();
        let mut ids: Vec<&ContentId> = views.keys().collect();
        if ids.is_empty() {
            return 0;
        }
        ids.sort_unstable();
        self.bpm.to_bits().hash(&mut h);
        for clip in crate::automation::song_tempo_lane(self).into_iter().flat_map(|lane| &lane.clips) {
            for v in [clip.start_beat, clip.length_beats, clip.content_offset_beats] {
                v.to_bits().hash(&mut h);
            }
            if let Some(ClipContent::Automation(a)) = self.clip_contents.get(&clip.content_id) {
                for p in &a.points {
                    (p.time_beat.to_bits(), p.value.to_bits()).hash(&mut h);
                    format!("{:?}", p.curve).hash(&mut h);
                }
            }
        }
        for id in ids {
            id.hash(&mut h);
            for v in &views[id] {
                (v.key, v.origin.map(f64::to_bits), v.window.0.to_bits(), v.window.1.to_bits()).hash(&mut h);
            }
            let Some(ClipContent::Audio(a)) = self.clip_contents.get(id) else { continue };
            for e in &a.events {
                let rate = self.media.audio_sources.get(&e.source_id).map(|s| s.sample_rate);
                (e.source_id, rate, e.source_start_frames, e.source_end_frames, e.reads_in_real_time()).hash(&mut h);
                e.pitch_semitones.to_bits().hash(&mut h);
                for v in [e.event_start_in_clip_beats, e.event_length_beats, e.take_head_beats, e.take_tail_beats] {
                    v.to_bits().hash(&mut h);
                }
                for m in &e.raw_marks {
                    (m.beat.to_bits(), m.pos.to_bits(), m.speed.to_bits()).hash(&mut h);
                }
            }
        }
        h.finish()
    }
}

fn head_id(content: ContentId, event: usize, head: &Head) -> (ContentId, usize, u64, u64) {
    (content, event, head.beat.to_bits(), head.take_start.unwrap_or(f64::NAN).to_bits())
}
