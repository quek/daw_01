//! 書き出しの終わりを決める: 曲の本体の後、響きが消えるまで描いて WAV に書く (`docs/plan_plugin_spec_fixes.md` の「8」)。
//!
//! 間の空くディレイは、次の繰り返しが来るまで無音が続く。だから無音が続いた長さだけでは止めず、つながりに沿った響きの長さ
//! ([`crate::graph::song_ring`]) が過ぎるまで待つ。待った間の無音は WAV に書かない。

use anyhow::Result;

use crate::export::RenderSink;
use crate::graph::Ring;

/// 曲の後を描く上限。音を出し続けるプラグインがあっても、WAV が際限なく延びない。
pub(crate) const TAIL_MAX_SECONDS: u64 = 30;
/// 長さを答えないプラグインを待つ長さ。
const UNKNOWN_SECONDS: u64 = 5;
/// 音が消えた後、WAV に残す無音の長さ (ミリ秒)。
const KEEP_MS: u64 = 500;
/// 上限で切るときのフェードアウトの長さ (ミリ秒)。
const FADE_MS: u64 = 100;
/// これより小さければ無音とみなす (-60 dB)。
const SILENT: f32 = 0.001;

/// 描いた音を、響きの終わりを見ながら [`RenderSink`] へ渡す。位置はどれも走査の位置 (サンプル)。
pub(crate) struct TailWriter {
    /// ここまでは必ず書く (曲の本体の終わり)。
    body_end: u64,
    /// 走査の上限。
    limit: u64,
    sample_rate: u64,
    /// 本体の後で、最後に音のあった所 (無ければ `body_end`)。
    quiet_from: u64,
    /// `quiet_from` + [`KEEP_MS`] より後の無音。また音が出たら書き、出なければ捨てる。
    pending: [Vec<f32>; 2],
    pub(crate) written: u64,
}

impl TailWriter {
    pub(crate) fn new(body_end: u64, limit: u64, sample_rate: u32) -> Self {
        Self { body_end, limit, sample_rate: sample_rate.into(), quiet_from: body_end, pending: Default::default(), written: 0 }
    }

    /// 位置 `start` からの音を渡す。上限の手前は、ここで音を絞る。
    pub(crate) fn accept(&mut self, start: u64, l: &mut [f32], r: &mut [f32], sink: &mut dyn RenderSink) -> Result<()> {
        self.fade_out(start, l);
        self.fade_out(start, r);
        let audible = l.iter().zip(r.iter()).rposition(|(l, r)| l.abs().max(r.abs()) >= SILENT);
        if let Some(i) = audible {
            self.quiet_from = self.body_end.max(start + i as u64 + 1);
            let [pending_l, pending_r] = &mut self.pending;
            sink.accept(pending_l, pending_r)?;
            self.written += pending_l.len() as u64;
            pending_l.clear();
            pending_r.clear();
        }
        let keep_until = self.quiet_from + self.sample_rate * KEEP_MS / 1000;
        let now = usize::try_from(keep_until.saturating_sub(start)).map_or(l.len(), |n| n.min(l.len()));
        sink.accept(&l[..now], &r[..now])?;
        self.written += now as u64;
        self.pending[0].extend_from_slice(&l[now..]);
        self.pending[1].extend_from_slice(&r[now..]);
        Ok(())
    }

    /// 位置 `at` まで描いた。もう音は出ないか。
    pub(crate) fn finished(&self, at: u64, ring: Ring) -> bool {
        let unknown = if ring.unknown { UNKNOWN_SECONDS * self.sample_rate } else { 0 };
        let wait = ring.frames.saturating_add(unknown).saturating_add(self.sample_rate * KEEP_MS / 1000);
        at >= self.quiet_from.saturating_add(wait)
    }

    fn fade_out(&self, start: u64, x: &mut [f32]) {
        let fade = self.sample_rate * FADE_MS / 1000;
        // 響きを描かないとき (ラウドネスの測定など) は、本体を絞らない。
        if self.limit <= self.body_end + fade || start + x.len() as u64 <= self.limit - fade {
            return;
        }
        for (at, x) in (start..).zip(x) {
            let left = self.limit.saturating_sub(at).min(fade);
            #[allow(clippy::cast_precision_loss)]
            {
                *x *= left as f32 / fade as f32;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::StereoCapture;

    const SR: u32 = 1_000;

    /// `sound` の位置だけで鳴る音を、本体 1 秒 + 響き最長 5 秒の走査で書く。書いた長さと、描いた長さ。
    fn write(ring: Ring, sound: &[u64]) -> (Vec<f32>, u64) {
        let (body, limit) = (1_000, 6_000);
        let mut tail = TailWriter::new(body, limit, SR);
        let mut sink = StereoCapture::default();
        let mut at = 0;
        while at < limit && !tail.finished(at, ring) {
            let mut l: Vec<f32> = (at..at + 64.min(limit - at)).map(|i| if sound.contains(&i) { 0.5 } else { 0.0 }).collect();
            let mut r = vec![0.0; l.len()];
            tail.accept(at, &mut l, &mut r, &mut sink).unwrap();
            at += l.len() as u64;
        }
        assert_eq!(tail.written, sink.l.len() as u64);
        assert_eq!(sink.l.len(), sink.r.len());
        (sink.l, at)
    }

    fn ring(frames: u64) -> Ring {
        Ring { frames, unknown: false }
    }

    /// 繰り返しの合間が 0.5 秒より長くても次を待ち、最後の音の 0.5 秒後で切る。合間の長さは変えない。
    #[test]
    fn a_gap_shorter_than_the_ring_does_not_end_the_file() {
        let (out, _) = write(ring(1_500), &[900, 2_400, 3_800]);
        assert_eq!(out.len(), 3_801 + 500);
        assert_eq!((out[2_400], out[3_800]), (0.5, 0.5));
    }

    /// 響きの無い曲は、本体 + 0.5 秒。長さの分からない物を待った分は、書かない。
    #[test]
    fn silence_that_was_only_waited_for_is_not_written() {
        assert_eq!(write(ring(0), &[10]).0.len(), 1_500);
        let (out, walked) = write(Ring { frames: 0, unknown: true }, &[10]);
        assert_eq!(out.len(), 1_500);
        assert!(walked >= 6_000 - 64, "5 秒待つ: {walked}");
    }

    /// 鳴り続ける音は上限で切り、最後を絞る。
    #[test]
    fn an_endless_sound_fades_out_at_the_limit() {
        let all: Vec<u64> = (0..6_000).collect();
        let (out, _) = write(ring(u64::MAX), &all);
        assert_eq!(out.len(), 6_000);
        assert_eq!(out[5_899], 0.5);
        assert!(out[5_950] < 0.26 && out[5_999] < 0.006, "{} {}", out[5_950], out[5_999]);
    }
}
