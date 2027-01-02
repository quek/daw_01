//! 発音 (take) の中の読み位置。
//!
//! take の頭からの位置には 2 つの数え方がある:
//! - **拍** — Stretch / Repitch / Slice の配置。テンポが動いても、拍から素材の位置が決まる
//! - **鳴らした sample 数** — Raw と、スライスの中身。素材を元の速さで読むので、拍ではなく流れた時間で進む
//!
//! 「拍 × いまのテンポ」が流れた時間に等しいのは、テンポが一定の曲だけ。テンポのカーブがある曲でこれを使うと、
//! buffer ごとに読む位置が跳ぶ。なので鳴り続けている間は sample 数を数え続け ([`TapeCursor`])、途中から鳴らすとき
//! だけテンポの表から求める ([`Timeline`])。

use common::tempo_map::TempoMap;

use crate::stretch_engine::Voice;

/// 鳴り続けているとみなすずれ (sample)。拍と sample の往復の丸めだけを許す (1 sample 先に居る隣の片は、続きではない)。
const CONTINUITY_SAMPLES: f64 = 0.5;

/// 鳴っている間にテンポが編集されたとみなすずれ (sample)。
const EDITED_SAMPLES: f64 = 1.0;

/// セルの、同じずれ。セルの切れ目は buffer の頭のテンポで決めるので、テンポが動く buffer で撃つと、次の buffer の頭の拍が数 sample
/// ずれて見える。
const CELL_CONTINUITY_SAMPLES: f64 = 128.0;

/// 1 つの発音の読み位置。
///
/// track ごとの pool (`TrackScratch::repitch_accum`) から **発音キーと take 内の拍の連続** で引き当てる
/// ([`place_take`]) — event の並び順の位置で持たないので、track の event 数に上限が無く、分割の後ろの片は前の片の
/// 位置をそのまま引き継ぐ (切り口で丸め直さない)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TapeCursor {
    /// 鳴らしている発音 (無ければ空き)。
    voice: Option<Voice>,
    /// 最後に使った buffer の連番 (`ClipRenderState::render_seq`)。
    stamp: u64,
    /// 次に鳴らす所: take 内の拍と、take の頭から鳴らした sample 数。
    next_beat: f64,
    next_el: u64,
    /// 次に鳴らす所の sample 数を、テンポの表から求めた値。食い違えば、鳴っている間にテンポが編集された。
    next_on_timeline: f64,
    /// 最後に素材を読んだ sample (`u64::MAX` = まだ読んでいない)。エンジンは先読みするので `next_el` より先に居る。
    last_el: u64,
    /// `last_el` で読んだ素材の位置 (tape)。スライスを読んだ後は、続きが無い (`NaN`)。
    pos: f64,
    /// `last_el` で読んだ take 内の拍 ([`Self::beat_pos`])。ほかの読み方をした後は、続きが無い (`NaN`)。
    beat: f64,
    /// 鳴っているスライスの番号と、その頭の sample。
    slice: (usize, u64),
    /// 元の速さで読む発音の、素材の位置の起点 ([`RawLine::start`])。
    raw: RawStart,
    /// 数え方が、鳴らした sample 数か (`TakeSpan::timeline` を持つか)。
    native: bool,
    /// 素通しからエンジンの出力へどこまで替わったか (0 = 素通し、1 = エンジン)。鳴り始めは決まっていない (`NaN`)。
    engine: f32,
    /// 元の速さとみなせるようになってからの sample 数。
    steady: usize,
}

/// 素通しとエンジンの出力をつなぐ長さ (秒)。
const SWITCH_SECS: f64 = 0.010;

/// エンジンから素通しへ戻す前に、元の速さが続くのを待つ長さ (秒)。テンポが元の値を通り過ぎるだけの所で、行き来しない。
const STEADY_SECS: f64 = 0.050;

/// 1 区間の、エンジンの出力の割合。
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct EngineShare {
    from: f32,
    to: f32,
    per_sample: f32,
}

impl EngineShare {
    /// 途中で替わらない。
    pub(super) fn fixed(engine: bool) -> Self {
        let share = if engine { 1.0 } else { 0.0 };
        Self { from: share, to: share, per_sample: 1.0 }
    }

    pub(super) fn needs_engine(self) -> bool {
        self.from > 0.0 || self.to > 0.0
    }

    /// 素通しの出力も要るか。
    pub(super) fn blends(self) -> bool {
        self.from < 1.0 || self.to < 1.0
    }

    /// 区間の頭から `k` sample 目。
    pub(super) fn at(self, k: usize) -> f32 {
        let moved = self.per_sample * k as f32;
        if self.to > self.from { (self.from + moved).min(self.to) } else { (self.from - moved).max(self.to) }
    }
}

impl TapeCursor {
    /// 空き。
    pub const IDLE: Self = Self {
        voice: None,
        stamp: u64::MAX,
        next_beat: 0.0,
        next_el: 0,
        next_on_timeline: 0.0,
        last_el: u64::MAX,
        pos: f64::NAN,
        beat: f64::NAN,
        slice: (usize::MAX, 0),
        raw: RawStart::NONE,
        native: false,
        engine: f32::NAN,
        steady: 0,
    };

    /// この先 `frames` sample の、エンジンの出力の割合。`original` = 元の速さとみなせる (素通しでよい)。鳴り始めはすぐに、
    /// 鳴っている間は短くつないで切り替える。
    pub(super) fn switch_engine(&mut self, original: bool, frames: usize, sample_rate: u32) -> EngineShare {
        let rate = f64::from(sample_rate);
        self.steady = if original { self.steady.saturating_add(frames) } else { 0 };
        if self.engine.is_nan() {
            self.engine = if original { 0.0 } else { 1.0 };
        }
        let settled = self.steady as f64 >= STEADY_SECS * rate;
        let to = if original && (settled || self.engine < 1.0) { 0.0 } else { 1.0 };
        #[allow(clippy::cast_possible_truncation)]
        let share = EngineShare { from: self.engine, to, per_sample: (1.0 / (SWITCH_SECS * rate)) as f32 };
        self.engine = share.at(frames);
        share
    }

    /// エンジンを使わずに鳴らした / エンジンだけで鳴らした。
    pub(super) fn set_engine(&mut self, engine: bool) {
        self.engine = if engine { 1.0 } else { 0.0 };
    }

    /// `el` が、最後に読んだ次の sample か。
    fn reads_on(&self, el: u64) -> bool {
        self.last_el != u64::MAX && self.last_el.wrapping_add(1) == el
    }

    /// tape (Raw / Repitch) の素材の位置。続きなら `step` を足し、続きでなければ `anchor` から始める。
    pub(super) fn tape_pos(&mut self, el: u64, anchor: f64, step: f64) -> f64 {
        self.pos = if self.reads_on(el) && !self.pos.is_nan() { self.pos + step } else { anchor };
        (self.last_el, self.beat) = (el, f64::NAN);
        self.pos
    }

    /// 拍で位置が決まる読み方の、take 内の拍。続きなら `step` を足し、続きでなければ `anchor` から始める。
    pub(super) fn beat_pos(&mut self, el: u64, anchor: f64, step: f64) -> f64 {
        self.beat = if self.reads_on(el) && !self.beat.is_nan() { self.beat + step } else { anchor };
        (self.last_el, self.pos) = (el, f64::NAN);
        self.beat
    }

    /// 鳴らすスライスと、その頭からの sample 数。`found` は拍から求めた番号、`since` はその頭からの sample 数。
    /// 続きなら数え続ける。拍の丸めで 1 つ前の番号に見えても戻らない。
    pub(super) fn slice_elapsed(&mut self, el: u64, found: usize, since: impl Fn() -> u64) -> (usize, u64) {
        let (playing, from) = self.slice;
        // 頭からの数だけで決まるので、読み飛ばした所 (フェードで音量が 0 の sample) があってもよい。
        let reads_on = self.last_el != u64::MAX && self.last_el.wrapping_add(1) <= el;
        (self.last_el, self.pos, self.beat) = (el, f64::NAN, f64::NAN);
        if reads_on && (playing == found || playing == found + 1) {
            return (playing, el.wrapping_sub(from));
        }
        let since = since();
        self.slice = (found, el.wrapping_sub(since));
        (found, since)
    }
}

/// take の頭から、曲を頭どおりに再生したときに流れている sample 数。
#[derive(Clone, Copy)]
pub(super) struct Timeline<'a> {
    pub tempo: &'a TempoMap,
    /// take の頭の曲の拍 (セルは、いまの周回での位置)。
    pub origin: f64,
    pub sample_rate: u32,
    pub samples_per_beat: f64,
    /// [`TakeSpan::cell`]。
    pub cell: bool,
}

impl Timeline<'_> {
    pub(super) fn elapsed(&self, beat: f64) -> f64 {
        if !self.tempo.varies() {
            return beat * self.samples_per_beat;
        }
        self.tempo.seconds_between(self.origin, self.origin + beat) * f64::from(self.sample_rate)
    }

    /// 拍 `beat` から `samples` sample 進んだ拍。
    pub(super) fn beat_after(&self, beat: f64, samples: f64) -> f64 {
        let from = self.tempo.beat_to_seconds(self.origin + beat);
        self.tempo.seconds_to_beat(from + samples / f64::from(self.sample_rate)) - self.origin
    }

    /// 発音の途中で、いまのテンポの表と突き合わせてよいか。テンポが動く曲のセルは、曲がループで戻ると「頭から流れた
    /// 時間」が別の値になるので、突き合わせない。
    fn comparable(&self) -> bool {
        !(self.cell && self.tempo.varies())
    }

    /// `c` が最後に鳴らした後で、テンポが編集されたか。
    fn edited_since(&self, c: &TapeCursor) -> bool {
        self.comparable() && (self.elapsed(c.next_beat) - c.next_on_timeline).abs() > EDITED_SAMPLES
    }
}

/// 元の速さで読む発音の錨 ([`common::model::Clip::raw_anchor`])。
#[derive(Clone, Copy)]
pub(super) struct RawLine {
    /// 錨の、take 内の拍。
    pub head_beat: f64,
    /// そこで読む素材の位置 (source 窓の頭から、読む向きの frame)。
    pub head_pos: f64,
}

/// 素材の位置 = `at + 鳴らした sample 数 * per_sample`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct RawStart {
    pub at: f64,
    pub per_sample: f64,
}

/// 同じ起点とみなすずれ (source frame)。
const RAW_TOLERANCE: f64 = 1.0;

impl RawStart {
    const NONE: Self = Self { at: 0.0, per_sample: 0.0 };
}

impl RawLine {
    /// 1 sample に `per_sample` frame 進むときの起点。take の頭から読むのと同じなら、ちょうど 0 (表の刻みの誤差を持ち込まない)。
    fn start(&self, timeline: &Timeline, per_sample: f64) -> RawStart {
        let at = self.head_pos - timeline.elapsed(self.head_beat) * per_sample;
        RawStart { at: if at.abs() > RAW_TOLERANCE { at } else { 0.0 }, per_sample }
    }
}

/// これから描く区間。
#[derive(Clone, Copy)]
pub(super) struct TakeSpan<'a> {
    pub voice: Voice,
    /// 区間の頭の take 内の拍。
    pub beat: f64,
    /// 同じ所を、いまのテンポで sample に写した値。
    pub beat_el: u64,
    pub frames: usize,
    /// 区間の長さ (拍)。
    pub beats: f64,
    /// 区間の平均。
    pub samples_per_beat: f64,
    /// セルか (曲の位置が戻っても、そのまま鳴り続ける)。
    pub cell: bool,
    /// 元の速さで読む発音 (Raw と、スライスの中身) だけが持つ。拍から位置が決まる発音の sample 数は、続きを見分ける
    /// 目盛りでしかない。
    pub timeline: Option<Timeline<'a>>,
    /// 錨と、1 sample に進む source frame。
    pub raw: Option<(RawLine, f64)>,
}

impl TakeSpan<'_> {
    fn raw_start(&self) -> RawStart {
        match (&self.raw, &self.timeline) {
            (Some((line, per_sample)), Some(t)) => line.start(t, *per_sample),
            _ => RawStart::NONE,
        }
    }
}

/// この buffer か、直前の buffer で鳴ったか。
fn is_recent(c: &TapeCursor, stamp: u64) -> bool {
    c.voice.is_some() && (c.stamp == stamp || c.stamp == stamp.wrapping_sub(1))
}

/// 重ねて鳴っている同じ発音の、`span` の頭での sample 数と、そこで鳴っているスライス。
fn beside(cursors: &[TapeCursor], span: &TakeSpan, stamp: u64) -> Option<(u64, Option<(usize, u64)>)> {
    let ahead = |c: &TapeCursor| (c.next_beat - span.beat) * span.samples_per_beat;
    let edited = |c: &TapeCursor| span.timeline.as_ref().is_some_and(|t| t.edited_since(c));
    let near = |c: &TapeCursor| is_recent(c, stamp) && ahead(c).abs() <= span.frames as f64 + 1.0;
    let c = cursors.iter().find(|c| c.voice.is_some_and(|v| v.continues_into(span.voice)) && near(c) && !edited(c))?;
    #[allow(clippy::cast_possible_truncation)]
    let el = c.next_el.checked_add_signed(-(ahead(c).round() as i64))?;
    Some((el, Some(c.slice).filter(|&(i, from)| i != usize::MAX && from <= el)))
}

/// [`place_take`] の結果。
#[derive(Clone, Copy)]
pub(super) struct Placed {
    /// pool の番号。
    pub cursor: Option<usize>,
    /// 区間の頭の、take の頭からの sample 数。
    pub el: u64,
    /// 元の速さで読む発音の、`el` = 0 の素材の位置。
    pub raw_at: f64,
}

/// `span` を鳴らす位置を引き当てる (RT)。
///
/// 1. その発音の **続き** — この buffer で既に使われていても取る (分割の前の片が buffer の途中で鳴り終えた位置から
///    後ろの片が続ける)。直前の buffer より前に鳴り終えたものは取らない (前に再生したときの位置が残っている)
/// 2. 直前の buffer にも使われていないもの (鳴り終わった発音の使い回し)
/// 3. この buffer で使われていないもの
///
/// 続きでなければ空にして、途中から鳴らし始める。重ねて鳴っている同じ発音 (クロスフェードの隣の片) があれば、
/// それと同じ位置から。取れなければ番号は `None` (毎回、拍とテンポの表から求める)。
/// RT-safe: 線形探索のみ (pool は `MAX_TAPE_STREAMS_PER_TRACK`)。
pub(super) fn place_take(cursors: &mut [TapeCursor], span: &TakeSpan, stamp: u64) -> Placed {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (start, slice) = match &span.timeline {
        // 頭から鳴らすなら、表の刻みの誤差を持ち込まない。
        Some(t) if span.beat_el > 0 && t.tempo.varies() => {
            beside(cursors, span, stamp).unwrap_or_else(|| ((t.elapsed(span.beat) + 1e-3).max(0.0) as u64, None))
        }
        _ => (span.beat_el, None),
    };
    let raw = span.raw_start();
    let off = |c: &TapeCursor| (c.next_beat - span.beat).abs() * span.samples_per_beat;
    let continues = |c: &TapeCursor| {
        // この buffer で鳴り終えた片の続きなら、同じ拍で測っている。
        let slack = if span.cell && c.stamp != stamp { CELL_CONTINUITY_SAMPLES } else { CONTINUITY_SAMPLES };
        c.voice.is_some_and(|v| v.continues_into(span.voice))
            && is_recent(c, stamp)
            && off(c) <= slack
            && !span.timeline.as_ref().is_some_and(|t| t.edited_since(c))
    };
    let nearest = cursors.iter().enumerate().filter(|(_, c)| continues(c)).min_by(|(_, a), (_, b)| off(a).total_cmp(&off(b)));
    let pick = nearest
        .map(|(i, _)| i)
        .or_else(|| cursors.iter().position(|c| !is_recent(c, stamp)))
        .or_else(|| cursors.iter().position(|c| c.stamp != stamp));
    let Some(cursor) = pick.and_then(|i| cursors.get_mut(i)) else {
        return Placed { cursor: None, el: start, raw_at: raw.at };
    };
    if !continues(cursor) {
        *cursor = TapeCursor { voice: Some(span.voice), next_el: start, raw, native: span.timeline.is_some(), ..TapeCursor::IDLE };
        if let Some(slice) = slice {
            // 重なる片と同じスライスの続き。
            (cursor.slice, cursor.last_el, cursor.pos) = (slice, start.wrapping_sub(1), f64::NAN);
        }
    }
    if cursor.native != span.timeline.is_some() {
        // 鳴っている間に数え方が替わった (クリップの設定か、曲のテンポが編集された)。
        (cursor.native, cursor.next_el, cursor.last_el) = (span.timeline.is_some(), start, u64::MAX);
    }
    if cursor.raw.per_sample != raw.per_sample {
        // 移調が替わった。読んでいる所からそのまま進む。
        cursor.raw = raw;
    } else if span.timeline.as_ref().is_some_and(Timeline::comparable) && (cursor.raw.at - raw.at).abs() > 2.0 * RAW_TOLERANCE {
        // 拍は続いているが、素材は続いていない (違うテンポの所で割って並べた片)。
        (cursor.raw, cursor.last_el) = (raw, u64::MAX);
    }
    let el_start = cursor.next_el;
    cursor.voice = Some(span.voice);
    cursor.stamp = stamp;
    cursor.next_el = el_start.saturating_add(span.frames as u64);
    cursor.next_beat = span.beat + span.beats;
    cursor.next_on_timeline = span.timeline.as_ref().map_or(f64::NAN, |t| t.elapsed(cursor.next_beat));
    Placed { cursor: pick, el: el_start, raw_at: cursor.raw.at }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 重なりが buffer の端の 1 frame だけのとき、1 sample 先に居る隣の片を自分の続きと取り違えない。
    #[test]
    fn 重なりが_1_frame_でも隣の片の位置は取らない() {
        let spb = 24_000.0;
        let span = |el: u64, frames: usize| TakeSpan {
            voice: Voice { key: 1, piece: 1, read: 0.0 },
            beat: el as f64 / spb,
            beat_el: el,
            frames,
            beats: frames as f64 / spb,
            samples_per_beat: spb,
            cell: false,
            timeline: None,
            raw: None,
        };
        let mut pool = [TapeCursor::IDLE; 4];
        // 前の片が 512 まで、後ろの片が 256 から 512 まで鳴り、次の buffer では前の片が 1 frame だけ残る。
        for (el, frames, stamp) in [(0, 512, 1), (256, 256, 1)] {
            place_take(&mut pool, &span(el, frames), stamp);
        }
        let front = place_take(&mut pool, &span(512, 1), 2);
        let back = place_take(&mut pool, &span(512, 512), 2);
        assert_ne!(front.cursor, back.cursor);
        assert_eq!(back.el, 512);
    }
}
