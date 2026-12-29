//! セルへの録音の取り込み (`docs/plan_session_cell_recording.md` §4.3): 出した音と同時に鳴っていた入力だけを録る。
//!
//! 描画側は、録っている音を出すたびに「入力のこのフレームからこのフレームまで」を区間 ([`TakeSpans`]) に書く。曲が止まって
//! デバイスだけが進んだ時間は区間の間に落ちるので、録った音の n フレーム目は、いつも曲が出した n フレーム目になる。書くのも読む
//! のも同じデバイスのコールバックの中 (描画の後に tap)。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use super::TakeLane;
use super::cell::CellTakeCtl;

/// まだ取り込んでいない区間を置ける数。増えるのは曲が途切れたときだけ。
const SPANS: usize = 256;

/// ループの長さは周によって 1 フレーム揺れるので、最後の区間の先もこれだけ録る (無いと、周の終わりに無音が混ざる)。終わりが決まるのは
/// そこを過ぎた後のこともあるので、いつも先まで録っておき、次の区間が来たら、その頭を先に録った分だけ飛ばす。
const LOOP_MARGIN: u64 = 2;

/// 取り込む入力の範囲 (デバイスのフレーム `[from, to)`、早い順)。
#[derive(Debug)]
pub struct TakeSpans {
    spans: Box<[[AtomicU64; 2]]>,
    written: AtomicUsize,
    /// いま取り込んでいる区間。次の区間が来るまで席を空けないので、最後の区間はいつでも伸ばせる。
    read: AtomicUsize,
    /// tap が全部取り込み終えた。
    captured: AtomicBool,
    /// 書き手が待つのをやめた (デバイスが止まっている)。tap は見つけたら手放す。
    abandoned: AtomicBool,
}

impl TakeSpans {
    pub(super) fn new() -> Self {
        Self {
            spans: (0..SPANS).map(|_| Default::default()).collect(),
            written: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            captured: AtomicBool::new(false),
            abandoned: AtomicBool::new(false),
        }
    }

    /// `[from, to)` を足す (描画側)。前の区間の続きなら伸ばす。置ききれない区間は、その分だけ録れない。
    pub fn add(&self, from: u64, to: u64) {
        let written = self.written.load(Ordering::Relaxed);
        if let Some(last) = written.checked_sub(1).map(|i| &self.spans[i % SPANS])
            && last[1].load(Ordering::Relaxed) == from
        {
            last[1].store(to, Ordering::Release);
        } else if written - self.read.load(Ordering::Acquire) < SPANS {
            let span = &self.spans[written % SPANS];
            span[0].store(from, Ordering::Relaxed);
            span[1].store(to, Ordering::Relaxed);
            self.written.store(written + 1, Ordering::Release);
        }
    }

    fn current(&self) -> Option<(u64, u64)> {
        let read = self.read.load(Ordering::Relaxed);
        (read < self.written.load(Ordering::Acquire)).then(|| {
            let [from, to] = &self.spans[read % SPANS];
            (from.load(Ordering::Relaxed), to.load(Ordering::Acquire))
        })
    }

    /// 次の区間があれば、そちらへ移る。
    fn advance(&self) -> bool {
        let next = self.read.load(Ordering::Relaxed) + 1;
        let more = next < self.written.load(Ordering::Acquire);
        if more {
            self.read.store(next, Ordering::Release);
        }
        more
    }

    pub(super) fn is_captured(&self) -> bool {
        self.captured.load(Ordering::Acquire)
    }

    pub(super) fn abandon(&self) {
        self.abandoned.store(true, Ordering::Release);
    }
}

/// tap 側の、セルへの録音 1 つ。
pub struct CellSet {
    pub(super) ctl: Arc<CellTakeCtl>,
    pub(super) lane: TakeLane,
    /// 次に取り込むデバイスのフレーム。
    pub(super) next: u64,
}

impl CellSet {
    /// この block を取り込む。録り終えた (手放してよい) ら true。確保・ロック・I/O なし。
    pub(super) fn capture<'a>(&mut self, device_frame: u64, frames: usize, channel: &impl Fn(u16) -> Option<&'a [f32]>) -> bool {
        let Some(spans) = &self.ctl.audio else { return true };
        if spans.abandoned.load(Ordering::Acquire) {
            return true;
        }
        let block_end = device_frame + frames as u64;
        while let Some((from, to)) = spans.current().map(|(from, to)| (from, to + LOOP_MARGIN)) {
            let at = self.next.max(from);
            // コールバックが飛んだ: 無音で埋めて、後ろの位置をずらさない。
            let missed = device_frame.min(to).saturating_sub(at);
            if missed > 0 {
                self.lane.skip(missed);
            }
            self.next = at + missed;
            let (lo, hi) = (self.next.max(device_frame), block_end.min(to));
            if hi > lo {
                self.lane.take(channel, (lo - device_frame) as usize, (hi - device_frame) as usize);
                self.next = hi;
            }
            if self.next < to {
                return false;
            }
            if !spans.advance() {
                break;
            }
            self.next = spans.current().map_or(self.next, |(from, _)| from + LOOP_MARGIN);
        }
        // 区間を書き終えてから終わりが立つ (どちらも、この回の描画の中)。
        let ended = self.ctl.end().is_some();
        if ended {
            spans.captured.store(true, Ordering::Release);
        }
        ended
    }
}
