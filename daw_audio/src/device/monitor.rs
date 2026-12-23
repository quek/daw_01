//! 入力デバイスのコールバックから出力デバイスのコールバックへ入力を渡す ring (wait-free の SPSC = rtrb)。OS 標準で
//! 入力と出力が別デバイスのときに使う。時計が別で番号では合わせられないので、**溜まり具合で合わせる**
//! ([`MonitorInput::take_unsynced`])。
//!
//! 捨てた / 無音で埋めたフレーム数は metrics に数える。RT: 確保・ロックをしない (作業場は作るときに確保)。

use common::audio_device::ChannelRange;
use common::metrics_bridge::MetricsBridgeHandle;
use common::process_data::MAX_FRAMES;

use super::input::InputBlock;

/// 書く側。
pub struct MonitorFeed {
    tx: rtrb::Producer<f32>,
    channels: ChannelRange,
}

/// 読む側。
pub struct MonitorInput {
    rx: rtrb::Consumer<f32>,
    channels: ChannelRange,
    /// planar の作業場 (`channels.count × MAX_FRAMES`)。
    scratch: Vec<f32>,
}

/// `channels` の入力を `capacity_frames` フレームまで溜められる対を作る。
pub fn monitor_pair(channels: ChannelRange, capacity_frames: usize) -> (MonitorFeed, MonitorInput) {
    let count = usize::from(channels.count);
    let (tx, rx) = rtrb::RingBuffer::new((capacity_frames * count).max(1));
    (MonitorFeed { tx, channels }, MonitorInput { rx, channels, scratch: vec![0.0; count * MAX_FRAMES] })
}

impl MonitorFeed {
    /// このフィードが運ぶ入力 ch。
    pub fn channels(&self) -> ChannelRange {
        self.channels
    }

    /// `block` を積む (frame ごとに interleave)。満杯 (読む側が止まっている) なら捨てる。
    pub fn push(&mut self, block: &InputBlock<'_>) {
        let count = usize::from(self.channels.count);
        if count == 0 {
            return;
        }
        let frames = block.frames();
        let Ok(mut chunk) = self.tx.write_chunk(frames * count) else {
            return;
        };
        let (a, b) = chunk.as_mut_slices();
        let split = a.len();
        for k in 0..count {
            // ブロックに無い ch は `write_chunk` が入れた既定値 (0.0 = 無音) のまま。
            let Some(src) = block.channel(self.channels.first + k as u16) else { continue };
            for (f, &s) in src.iter().enumerate() {
                let i = f * count + k;
                if i < split {
                    a[i] = s;
                } else {
                    b[i - split] = s;
                }
            }
        }
        chunk.commit_all();
    }
}

impl MonitorInput {
    /// 時計が別の入力から `frames` フレームぶん (`MAX_FRAMES` 以下) を取り出し、planar の作業場
    /// ([`Self::planar`]) に置く。
    ///
    /// 足りなければ在る分の後ろを無音にする (無音を挟んだ分だけ、以後の入力は遅れて出る = 次に足りなくなり
    /// にくくなる)。読んだ後に `2 × slack` フレームを超えて残るなら、`slack` フレームまで古い方から捨てる
    /// (時計のずれで溜まり続けるのを戻す。毎回少しずつ捨てるより、たまにまとめて捨てる方が継ぎ目が少ない)。
    pub fn take_unsynced(&mut self, frames: usize, slack: usize, metrics: Option<&MetricsBridgeHandle>) {
        let frames = frames.min(MAX_FRAMES);
        if self.channels.count == 0 {
            return;
        }
        let mut available = self.available();
        if available > frames + 2 * slack {
            let n = available - frames - slack;
            self.discard(n);
            available -= n;
            if let Some(m) = metrics {
                m.add_input_dropped(n as u64);
            }
        }
        let got = available.min(frames);
        self.fill(got, frames);
        if got < frames
            && let Some(m) = metrics
        {
            m.add_input_filled((frames - got) as u64);
        }
    }

    /// 作業場 (planar、ch ごとに `MAX_FRAMES` 個ずつ) と、その刻み。
    pub fn planar(&self) -> (&[f32], usize) {
        (&self.scratch, MAX_FRAMES)
    }

    fn available(&self) -> usize {
        self.rx.slots() / usize::from(self.channels.count)
    }

    /// ring の先頭から `frames` フレーム捨てる (在る分より多くは呼ばない)。
    fn discard(&mut self, frames: usize) {
        if frames > 0
            && let Ok(chunk) = self.rx.read_chunk(frames * usize::from(self.channels.count))
        {
            chunk.commit_all();
        }
    }

    /// 作業場を「ring から `got` フレーム → 残りを `frames` まで無音」にする。
    fn fill(&mut self, got: usize, frames: usize) {
        let count = usize::from(self.channels.count);
        if got > 0
            && let Ok(chunk) = self.rx.read_chunk(got * count)
        {
            let (a, b) = chunk.as_slices();
            for (i, &s) in a.iter().chain(b).enumerate() {
                self.scratch[(i % count) * MAX_FRAMES + i / count] = s;
            }
            chunk.commit_all();
        }
        for k in 0..count {
            let ch = &mut self.scratch[k * MAX_FRAMES..k * MAX_FRAMES + frames];
            ch[got..].fill(0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics(tag: &str) -> MetricsBridgeHandle {
        MetricsBridgeHandle::create(&format!("daw01_test_monitor_{tag}_{}", std::process::id())).unwrap()
    }

    /// ch の k 本目の、通し番号 `i` のフレーム = `k * 1000 + i`。
    fn push(feed: &mut MonitorFeed, start: u64, frames: usize) {
        let ch = feed.channels();
        let count = usize::from(ch.count);
        let mut data = vec![0.0; count * frames];
        for k in 0..count {
            for f in 0..frames {
                data[k * frames + f] = (k * 1000) as f32 + (start as usize + f) as f32;
            }
        }
        feed.push(&InputBlock::new(&data, frames, frames, ch, start));
    }

    #[test]
    fn unsynced_take_pads_short_input_and_trims_backlog() {
        let m = metrics("unsynced");
        let (mut feed, mut input) = monitor_pair(ChannelRange { first: 0, count: 1 }, 64);
        // 足りない: 2 フレームしか無いのに 4 フレーム取る → 後ろ 2 フレームが無音。
        push(&mut feed, 0, 2);
        input.take_unsynced(4, 2, Some(&m));
        assert_eq!(input.planar().0[..4], [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(m.input_filled(), 2);
        // 溜まり過ぎ: 12 フレームあって 4 フレーム取る (slack 2 → 4 + 2×2 を超える) → 残りが 2 になるまで捨てる。
        push(&mut feed, 2, 12);
        input.take_unsynced(4, 2, Some(&m));
        assert_eq!(input.planar().0[..4], [8.0, 9.0, 10.0, 11.0]);
        assert_eq!(m.input_dropped(), 6);
        // 範囲内 (残り 2 + 新しい 4 = 6 ≤ 4 + 4) なら捨てない。
        push(&mut feed, 14, 4);
        input.take_unsynced(4, 2, Some(&m));
        assert_eq!(input.planar().0[..4], [12.0, 13.0, 14.0, 15.0]);
        assert_eq!(m.input_dropped(), 6);
    }
}
