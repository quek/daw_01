//! 1 buffer の中の、拍とサンプルの対応。
//!
//! 曲のテンポは刻み ([`MOD_TICK_FRAMES`]) ごとに変わる。頭のテンポだけで写すと、次の buffer の頭の拍とつながらず、平均の
//! テンポで写すと、段差の拍から始まる音の鳴り始めがずれる。どちらも合わせるため、刻みごとのテンポで写す。

use common::mod_graph::MOD_TICK_FRAMES;

use crate::mod_tick::MAX_TICKS_PER_BUFFER;

/// テンポが変わらない区間。
#[derive(Debug, Clone, Copy, Default)]
struct Piece {
    /// 頭の frame と、buffer の頭からの拍。
    frame: f64,
    beats: f64,
    bpm: f64,
}

/// buffer の中のテンポ。`f32` からは、テンポが変わらない buffer になる。
#[derive(Debug, Clone, Copy)]
pub struct BufferTempo {
    /// 頭のテンポ。
    bpm: f32,
    /// 途中でテンポが変わる buffer だけが持つ (`..len`)。
    pieces: [Piece; MAX_TICKS_PER_BUFFER],
    len: usize,
    /// 数え始める frame ([`Self::starting_at`])。
    from: f64,
}

impl From<f32> for BufferTempo {
    fn from(bpm: f32) -> Self {
        Self { bpm, pieces: [Piece::default(); MAX_TICKS_PER_BUFFER], len: 0, from: 0.0 }
    }
}

/// 1 拍のサンプル数。
fn samples_per_beat(sample_rate: u32, bpm: f64) -> f64 {
    f64::from(sample_rate) * 60.0 / bpm
}

impl BufferTempo {
    /// 頭のテンポ `bpm` の、サンプル `first` から `frames` の buffer。`bpm_at` = サンプル位置の刻みのテンポ (分からなければ、変わらない
    /// とみなす)。
    pub fn of_ticks(bpm: f32, first: u64, frames: u32, sample_rate: u32, bpm_at: impl Fn(u64) -> Option<f64>) -> Self {
        let mut tempo = Self::from(bpm);
        let tick = u64::from(MOD_TICK_FRAMES);
        let end = first.saturating_add(u64::from(frames));
        let (mut at, mut beats, mut varies) = (first, 0.0, false);
        while at < end && tempo.len < MAX_TICKS_PER_BUFFER {
            let Some(now) = bpm_at(at).filter(|b| *b > 0.0) else { return Self::from(bpm) };
            tempo.pieces[tempo.len] = Piece { frame: (at - first) as f64, beats, bpm: now };
            varies |= now != tempo.pieces[0].bpm;
            tempo.len += 1;
            let next = ((at / tick + 1) * tick).min(end);
            beats += (next - at) as f64 / samples_per_beat(sample_rate, now);
            at = next;
        }
        if varies { tempo } else { Self::from(bpm) }
    }

    /// 頭のテンポ。
    pub fn head_bpm(&self) -> f32 {
        self.bpm
    }

    /// frame `from` を頭とみなしたもの。
    pub fn starting_at(self, from: u32) -> Self {
        Self { from: self.from + f64::from(from), ..self }
    }

    /// buffer の頭から数えた frame / 拍 (`key` で選ぶ) が `at` の所を含む区間。
    fn piece(&self, at: f64, key: impl Fn(&Piece) -> f64) -> &Piece {
        let pieces = &self.pieces[..self.len];
        &pieces[pieces.partition_point(|p| key(p) <= at).saturating_sub(1)]
    }

    fn beats_from_head(&self, frame: f64, sample_rate: u32) -> f64 {
        let p = self.piece(frame, |p| p.frame);
        p.beats + (frame - p.frame) / samples_per_beat(sample_rate, p.bpm)
    }

    /// 頭から `frame` までの拍。
    pub fn beats(&self, frame: f64, sample_rate: u32) -> f64 {
        if self.len == 0 {
            return frame / samples_per_beat(sample_rate, f64::from(self.bpm));
        }
        self.beats_from_head(self.from + frame, sample_rate) - self.beats_from_head(self.from, sample_rate)
    }

    /// 頭から `beats` 拍の所にある境界の frame (`common::timing::boundary_frame` と同じ丸め)。
    pub fn boundary(&self, beats: f64, sample_rate: u32) -> f64 {
        if self.len == 0 {
            return common::timing::boundary_frame(beats, samples_per_beat(sample_rate, f64::from(self.bpm)));
        }
        let beats = beats + self.beats_from_head(self.from, sample_rate);
        let p = self.piece(beats, |p| p.beats);
        let frame = p.frame + (beats - p.beats) * samples_per_beat(sample_rate, p.bpm);
        common::timing::snap_up(frame - self.from)
    }

    /// `[from, to)` の平均の bpm。
    pub fn bpm(&self, from: usize, to: usize, sample_rate: u32) -> f64 {
        if self.len == 0 { f64::from(self.bpm) } else { f64::from(sample_rate) * 60.0 / self.samples_per_beat(from, to, sample_rate) }
    }

    /// `frame` の所の bpm。
    pub fn bpm_at(&self, frame: f64) -> f64 {
        if self.len == 0 { f64::from(self.bpm) } else { self.piece(self.from + frame, |p| p.frame).bpm }
    }

    /// 拍 `beat` を平均のテンポ `samples_per_beat` で写した sample 数 (切り捨て)。テンポが変わらない buffer では、境界の frame から数えた
    /// `whole` と同じになるので、それを使う (丸めを足さない)。
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn elapsed(&self, beat: f64, whole: i64, samples_per_beat: f64) -> u64 {
        if self.len == 0 { whole.max(0) as u64 } else { (beat * samples_per_beat + 1e-6).max(0.0) as u64 }
    }

    /// `[from, to)` の平均の、1 拍のサンプル数。
    pub fn samples_per_beat(&self, from: usize, to: usize, sample_rate: u32) -> f64 {
        if self.len == 0 {
            return samples_per_beat(sample_rate, f64::from(self.bpm));
        }
        (to - from) as f64 / (self.beats(to as f64, sample_rate) - self.beats(from as f64, sample_rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    /// 512 frame 目で 60 → 120 BPM になる buffer。
    fn step() -> BufferTempo {
        BufferTempo::of_ticks(60.0, 1024, 1024, SR, |at| Some(if at < 1536 { 60.0 } else { 120.0 }))
    }

    #[test]
    fn 段差の拍は段差の_frame_に写る() {
        let t = step();
        let at_step = 512.0 / 48_000.0;
        assert_eq!(t.boundary(at_step, SR), 512.0);
        assert!((t.beats(1024.0, SR) - (at_step + 512.0 / 24_000.0)).abs() < 1e-12);
        assert_eq!(t.boundary(t.beats(700.0, SR), SR), 700.0);
        assert_eq!(t.boundary(-1.0, SR), -48_000.0, "頭より前は、頭のテンポ");
        let tail = t.starting_at(600);
        assert!((tail.samples_per_beat(0, 424, SR) - 24_000.0).abs() < 1e-6);
        assert_eq!(tail.boundary(tail.beats(100.0, SR), SR), 100.0);
    }
}
