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

/// 鳴り続けているとみなすずれ (sample)。拍と sample の往復の丸めだけを許す。
const CONTINUITY_SAMPLES: f64 = 1.0;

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
    /// [`super::RenderedEvent::stream_key`] (`u64::MAX` = 空き)。
    key: u64,
    /// 最後に使った buffer の連番 (`ClipRenderState::render_seq`)。
    stamp: u64,
    /// 次に鳴らす所: take 内の拍と、take の頭から鳴らした sample 数。
    next_beat: f64,
    next_el: u64,
    /// 次に鳴らす所の sample 数を、テンポの表から求めた値。食い違えば、鳴っている間にテンポが編集された。
    next_on_timeline: f64,
    /// 最後に素材を読んだ sample (`u64::MAX` = まだ読んでいない)。エンジンは先読みするので `next_el` より先に居る。
    last_el: u64,
    /// `last_el` で読んだ素材の位置 (tape)。
    pos: f64,
    /// 鳴っているスライスの番号と、その頭の sample。
    slice: (usize, u64),
}

impl TapeCursor {
    /// 空き。
    pub const IDLE: Self = Self {
        key: u64::MAX,
        stamp: u64::MAX,
        next_beat: 0.0,
        next_el: 0,
        next_on_timeline: 0.0,
        last_el: u64::MAX,
        pos: 0.0,
        slice: (usize::MAX, 0),
    };

    /// `el` が、最後に読んだ次の sample か。
    fn reads_on(&self, el: u64) -> bool {
        self.last_el != u64::MAX && self.last_el.wrapping_add(1) == el
    }

    /// tape (Raw / Repitch) の素材の位置。続きなら `step` を足し、続きでなければ `anchor` から始める。
    pub(super) fn tape_pos(&mut self, el: u64, anchor: f64, step: f64) -> f64 {
        self.pos = if self.reads_on(el) { self.pos + step } else { anchor };
        self.last_el = el;
        self.pos
    }

    /// 鳴らすスライスと、その頭からの sample 数。`found` / `since` は拍から求めた番号と sample 数。
    /// 続きなら数え続ける。拍の丸めで 1 つ前の番号に見えても戻らない。
    pub(super) fn slice_elapsed(&mut self, el: u64, found: usize, since: u64) -> (usize, u64) {
        let (playing, from) = self.slice;
        let reads_on = self.reads_on(el);
        self.last_el = el;
        if reads_on && (playing == found || playing == found + 1) {
            return (playing, el.wrapping_sub(from));
        }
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
    fn elapsed(&self, beat: f64) -> f64 {
        if !self.tempo.varies() {
            return beat * self.samples_per_beat;
        }
        self.tempo.seconds_between(self.origin, self.origin + beat) * f64::from(self.sample_rate)
    }

    /// 発音の途中で、いまのテンポの表と突き合わせてよいか。テンポが動く曲のセルは、曲がループで戻ると「頭から流れた
    /// 時間」が別の値になるので、突き合わせない。
    fn comparable(&self) -> bool {
        !(self.cell && self.tempo.varies())
    }
}

/// これから描く区間。
#[derive(Clone, Copy)]
pub(super) struct TakeSpan<'a> {
    pub key: u64,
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
    /// 元の速さで読む発音 (Raw / 印の無い Slice) だけが持つ。拍から位置が決まる発音の sample 数は、続きを見分ける
    /// 目盛りでしかない。
    pub timeline: Option<Timeline<'a>>,
}

/// この buffer か、直前の buffer で鳴ったか。
fn is_recent(c: &TapeCursor, stamp: u64) -> bool {
    c.key != u64::MAX && (c.stamp == stamp || c.stamp == stamp.wrapping_sub(1))
}

/// 重ねて鳴っている同じ発音の、`span` の頭での sample 数。
fn beside(cursors: &[TapeCursor], span: &TakeSpan, stamp: u64) -> Option<u64> {
    let ahead = |c: &TapeCursor| (c.next_beat - span.beat) * span.samples_per_beat;
    let c = cursors.iter().find(|c| c.key == span.key && is_recent(c, stamp) && ahead(c).abs() <= span.frames as f64 + 1.0)?;
    #[allow(clippy::cast_possible_truncation)]
    c.next_el.checked_add_signed(-(ahead(c).round() as i64))
}

/// `span` を鳴らす位置を引き当て、`(pool の番号, 区間の頭の sample 数)` を返す (RT)。
///
/// 1. その発音の **続き** — この buffer で既に使われていても取る (分割の前の片が buffer の途中で鳴り終えた位置から
///    後ろの片が続ける)。直前の buffer より前に鳴り終えたものは取らない (前に再生したときの位置が残っている)
/// 2. 直前の buffer にも使われていないもの (鳴り終わった発音の使い回し)
/// 3. この buffer で使われていないもの
///
/// 続きでなければ空にして、途中から鳴らし始める。重ねて鳴っている同じ発音 (クロスフェードの隣の片) があれば、
/// それと同じ位置から。取れなければ番号は `None` (毎回、拍とテンポの表から求める)。
/// RT-safe: 線形探索のみ (pool は `MAX_TAPE_STREAMS_PER_TRACK`)。
pub(super) fn place_take(cursors: &mut [TapeCursor], span: &TakeSpan, stamp: u64) -> (Option<usize>, u64) {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let start = match &span.timeline {
        // 頭から鳴らすなら、表の刻みの誤差を持ち込まない。
        Some(t) if span.beat_el > 0 && t.tempo.varies() => {
            beside(cursors, span, stamp).unwrap_or_else(|| (t.elapsed(span.beat) + 1e-3).max(0.0) as u64)
        }
        _ => span.beat_el,
    };
    let edited = |c: &TapeCursor| {
        span.timeline
            .as_ref()
            .is_some_and(|t| t.comparable() && (t.elapsed(span.beat) - c.next_on_timeline).abs() > CONTINUITY_SAMPLES)
    };
    let slack = if span.cell { CELL_CONTINUITY_SAMPLES } else { CONTINUITY_SAMPLES };
    let continues = |c: &TapeCursor| {
        c.key == span.key
            && is_recent(c, stamp)
            && (c.next_beat - span.beat).abs() * span.samples_per_beat <= slack
            && !edited(c)
    };
    let pick = cursors
        .iter()
        .position(continues)
        .or_else(|| cursors.iter().position(|c| !is_recent(c, stamp)))
        .or_else(|| cursors.iter().position(|c| c.stamp != stamp));
    let Some(cursor) = pick.and_then(|i| cursors.get_mut(i)) else {
        return (None, start);
    };
    if !continues(cursor) {
        *cursor = TapeCursor { key: span.key, next_el: start, ..TapeCursor::IDLE };
    }
    let el_start = cursor.next_el;
    cursor.stamp = stamp;
    cursor.next_el = el_start.saturating_add(span.frames as u64);
    cursor.next_beat = span.beat + span.beats;
    cursor.next_on_timeline = span.timeline.as_ref().map_or(0.0, |t| t.elapsed(cursor.next_beat));
    (pick, el_start)
}
