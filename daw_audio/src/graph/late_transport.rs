//! 再生の状態 (曲の位置・テンポ・再生中か・ループ・行) を、device に届く音と同じだけ遅らせて読む器。
//!
//! 遅れのある所の device に届く音は、そこまでの遅れのぶん前の位置のもの。拍に合わせて動くもの (LFO など) は、いまの位置
//! ではなく、届いている音の位置で動かないと、音とずれる。いまの位置から引き算で求めると、ループの折り返し・seek・テンポの
//! 変化・止めた直後を別々に扱うことになるので、描いたブロックの状態を覚えておいて引く (つまみの値の線 [`super::late_values`]
//! と同じ考え方)。
//!
//! 記録は、program が音を描いたブロックにだけ付く (描かない count-in には付かない)。描き終えた後で捨てた描き溜めの分は、
//! 音の遅延線にも残っていて同じように届くので、ここにも同じだけ残る。
//!
//! RT 規約: 進める・読む・引き継ぐのどれも、確保・ロック・I/O なし (長さは off-RT で決まる)。

use std::collections::VecDeque;

use common::mod_plane::Wrapped;
use common::model::LoopRegion;

use crate::launcher::RowTimeSource;

/// 1 ブロックの頭の再生の状態。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moment {
    pub playing: bool,
    /// 曲の頭からのサンプル数 (曲の頭より前は負)。
    pub first_sample: i64,
    pub beat: f64,
    /// ここまでの折返しで戻った量。
    pub wrapped: Wrapped,
    pub bpm: f32,
    pub loop_region: LoopRegion,
    /// トラックの行の供給元。
    pub row: RowTimeSource,
    pub sample_rate: u32,
}

impl Moment {
    /// 頭から `frame` サンプル目の曲の位置。
    #[must_use]
    pub fn sample_at(&self, frame: i64) -> i64 {
        if self.playing { self.first_sample + frame } else { self.first_sample }
    }

    /// 頭から `frame` サンプル目の曲の拍 (ブロックの中のテンポは一定)。
    #[must_use]
    pub fn beat_at(&self, frame: i64) -> f64 {
        if self.playing { self.beat + self.beats(frame) } else { self.beat }
    }

    /// `frames` サンプルぶんの拍。
    fn beats(&self, frames: i64) -> f64 {
        frames as f64 * f64::from(self.bpm) / (60.0 * f64::from(self.sample_rate.max(1)))
    }

    /// `next` が、`frames` サンプル先の続きか。
    fn runs_into(&self, frames: i64, next: &Self) -> bool {
        self.playing == next.playing
            && self.bpm.to_bits() == next.bpm.to_bits()
            && self.sample_at(frames) == next.first_sample
            && (self.beat_at(frames) - next.beat).abs() < 1e-6
    }
}

/// ある所の再生の状態。
#[derive(Debug, Clone, Copy)]
pub struct Here {
    pub moment: Moment,
    /// `moment` の頭からのサンプル数 (覚えているより前では負)。
    pub offset: i64,
}

impl Here {
    #[must_use]
    pub fn sample(&self) -> i64 {
        self.moment.sample_at(self.offset)
    }

    #[must_use]
    pub fn beat(&self) -> f64 {
        self.moment.beat_at(self.offset)
    }

    /// ノートの起点と経過を測る時刻 (拍, 秒)。止まっていても、ブロックの中では進む。折返しでは戻らない ([`Wrapped`])。
    #[must_use]
    pub fn note_time(&self) -> (f64, f64) {
        let (m, frames, sr) = (&self.moment, self.offset as f64, f64::from(self.moment.sample_rate.max(1)));
        (m.beat + m.wrapped.beats + frames * (f64::from(m.bpm) / (60.0 * sr)), (m.first_sample + m.wrapped.samples) as f64 / sr + frames / sr)
    }

    /// 曲の頭からの秒。
    #[must_use]
    pub fn secs(&self) -> f64 {
        let at = |samples| samples as f64 / f64::from(self.moment.sample_rate.max(1));
        if self.moment.playing { at(self.moment.first_sample) + at(self.offset) } else { at(self.moment.first_sample) }
    }
}

/// 覚えておくブロックの、短い方の長さの目安。これより短いブロックが続くと、古い方から忘れる (そこは、覚えている一番古い
/// 状態が続いていたものとして読む)。
const SHORT_BLOCK: u32 = 16;

/// program 1 つの記録。遅れの無い program では何も覚えない。
pub struct LateTransport {
    /// 一番遅い device の遅れ。
    reach: u32,
    /// 古い順。最後がいまのブロック。
    blocks: VecDeque<(Moment, u32)>,
    /// `blocks` の長さの合計 (サンプル)。
    held: u64,
}

impl Default for LateTransport {
    fn default() -> Self {
        Self::NONE
    }
}

impl LateTransport {
    /// 何も覚えない記録。
    pub const NONE: Self = Self { reach: 0, blocks: VecDeque::new(), held: 0 };

    /// `reach` サンプル前まで読める記録 (off-RT)。
    #[must_use]
    pub fn new(reach: u32) -> Self {
        let blocks = if reach > 0 { (reach / SHORT_BLOCK) as usize + 3 } else { 0 };
        Self { reach, blocks: VecDeque::with_capacity(blocks), held: 0 }
    }

    /// 1 ブロックぶん進める。
    pub fn advance(&mut self, frames: u32, now: impl FnOnce() -> Moment) {
        if self.reach == 0 {
            return;
        }
        // もう届かない古いブロックを忘れる。
        while let Some(&(_, first)) = self.blocks.front()
            && (self.held >= u64::from(self.reach) + u64::from(first) || self.blocks.len() == self.blocks.capacity())
        {
            self.blocks.pop_front();
            self.held -= u64::from(first);
        }
        self.blocks.push_back((now(), frames));
        self.held += u64::from(frames);
    }

    /// いまのブロックの `frame` サンプル目に、`lag` サンプル遅れて届く音の所 (何番目のブロックの何サンプル目か)。
    fn find(&self, lag: u32, frame: u32) -> Option<(usize, i64)> {
        let (mut i, mut offset) = (self.blocks.len().checked_sub(1)?, i64::from(frame) - i64::from(lag));
        while offset < 0 && i > 0 {
            i -= 1;
            offset += i64::from(self.blocks[i].1);
        }
        Some((i, offset))
    }

    /// いまのブロックの `frame` サンプル目に、`lag` サンプル遅れて届く音の所。まだ進めていなければ `None`。
    #[must_use]
    pub fn at(&self, lag: u32, frame: u32) -> Option<Here> {
        let (i, offset) = self.find(lag, frame)?;
        Some(Here { moment: self.blocks[i].0, offset })
    }

    /// [`Self::at`] の所から、位置が飛ばず、テンポも変わらずに続くサンプル数 (`most` まで数える)。
    #[must_use]
    pub fn steady(&self, lag: u32, frame: u32, most: u32) -> u32 {
        let Some((i, offset)) = self.find(lag, frame) else { return most };
        let mut steady = i64::from(self.blocks[i].1) - offset;
        for (from, to) in self.blocks.range(i..).zip(self.blocks.range(i + 1..)) {
            if steady >= i64::from(most) || !from.0.runs_into(i64::from(from.1), &to.0) {
                break;
            }
            steady += i64::from(to.1);
        }
        u32::try_from(steady).map_or(most, |n| n.min(most))
    }

    /// いまのブロックの頭に `lag` サンプル遅れて届く音の所を、plugin へ渡す形で。
    ///
    /// まだ止まっている所で、遅れの中に再生の始まりが見えているなら、そこへ向かって走っている所にする (曲の頭から
    /// 始めるなら、負の位置)。plugin は再生中かを 1 回に 1 つしか受け取れないので、ブロックの途中で始まる音の頭が
    /// 「停止中」に入らないようにする。
    #[must_use]
    pub fn at_plugin(&self, lag: u32) -> Option<Here> {
        let (i, offset) = self.find(lag, 0)?;
        // 届いている所から、見ているブロックの頭まで。
        let mut ahead = -offset;
        for &(moment, frames) in self.blocks.range(i..) {
            if moment.playing {
                return Some(Here { moment, offset: -ahead });
            }
            ahead += i64::from(frames);
        }
        Some(Here { moment: self.blocks[i].0, offset })
    }

    /// 再 compile を跨いで引き継ぐ (RT 上)。長さが変わったら、新しい方から入るだけを写す。
    pub fn adopt(&mut self, old: &mut Self) {
        if self.reach == old.reach {
            std::mem::swap(self, old);
        } else {
            let fits = old.blocks.len().min(self.blocks.capacity());
            self.blocks.clear();
            self.blocks.extend(old.blocks.range(old.blocks.len() - fits..));
            self.held = self.blocks.iter().map(|b| u64::from(b.1)).sum();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn moment(playing: bool, first_sample: i64) -> Moment {
        let beat = first_sample as f64 / 24_000.0;
        let (loop_region, row) = (LoopRegion::default(), RowTimeSource::default());
        Moment { playing, first_sample, beat, wrapped: Wrapped::default(), bpm: 120.0, loop_region, row, sample_rate: SR }
    }

    /// 止まっている → 頭から再生 → 飛ぶ → 止める、を 300 サンプル遅れて読む。どの所も、300 サンプル前の状態そのもの。
    #[test]
    fn 飛んでも止めても音と同じだけ遅れて届く() {
        const LAG: u32 = 300;
        let blocks = [
            (moment(false, 0), 256),
            (moment(false, 0), 256),
            (moment(true, 0), 256),
            (moment(true, 256), 100),
            (moment(true, 9_000), 256),
            (moment(true, 9_256), 256),
            (moment(false, 9_512), 256),
            (moment(false, 9_512), 256),
        ];
        let now: Vec<(bool, i64)> =
            blocks.iter().flat_map(|(m, n)| (0..i64::from(*n)).map(|f| (m.playing, m.sample_at(f)))).collect();
        let mut late = LateTransport::new(LAG);
        let mut drawn = 0;
        for (m, frames) in blocks {
            late.advance(frames, || m);
            let mut frame = 0;
            while frame < frames {
                let here = late.at(LAG, frame).expect("進めてある");
                let steady = late.steady(LAG, frame, frames - frame);
                assert!(steady > 0);
                let end = frame + steady;
                for f in frame..end {
                    let at = here.moment.sample_at(here.offset + i64::from(f - frame));
                    // 覚えているより前は、一番古い状態が続いていたもの。
                    let want = (drawn + f as usize).checked_sub(LAG as usize).map_or(now[0], |i| now[i]);
                    assert_eq!((here.moment.playing, at), want, "{} サンプル目", drawn + f as usize);
                }
                frame = end;
            }
            drawn += frames as usize;
        }
    }

    /// plugin へは、音が届き始めるブロックより前から「そこへ向かって走っている」と渡る (曲の頭なら負の位置)。止めた後は、
    /// 残りの音が届き終わるまで再生中のまま。
    #[test]
    fn plugin_には始まりへ向かう位置が渡る() {
        const LAG: u32 = 300;
        let mut late = LateTransport::new(LAG);
        let mut seen = Vec::new();
        for (m, frames) in [
            (moment(false, 0), 200),
            (moment(false, 0), 200),
            (moment(true, 0), 200),
            (moment(true, 200), 200),
            (moment(false, 400), 200),
            (moment(false, 400), 200),
            (moment(true, 9_000), 200),
            (moment(true, 9_200), 200),
            (moment(true, 9_400), 200),
        ] {
            late.advance(frames, || m);
            let here = late.at_plugin(LAG).expect("進めてある");
            let beat = here.beat() * 24_000.0;
            assert!((beat - here.sample() as f64).abs() < 1e-6, "拍も同じ所");
            seen.push((here.moment.playing, here.sample()));
        }
        let want = [
            (false, 0),
            (false, 0),
            (true, -300),
            (true, -100),
            (true, 100),
            (true, 300),
            (true, 8_700),
            (true, 8_900),
            (true, 9_100),
        ];
        assert_eq!(seen, want);
    }

    /// 短いブロックが続いても長さは増えず、再 compile で長さが変わっても、手元の分は続きから読める。
    #[test]
    fn 記録の長さは増えず引き継いでも続く() {
        let mut late = LateTransport::new(100);
        let room = late.blocks.capacity();
        for k in 0..1_000 {
            late.advance(1, || moment(true, k));
            assert_eq!(late.blocks.capacity(), room);
        }
        for reach in [40, 100, 400] {
            let mut next = LateTransport::new(reach);
            let room = next.blocks.capacity();
            next.adopt(&mut late);
            assert_eq!(next.blocks.capacity(), room, "確保し直さない");
            assert_eq!(next.at(reach, 0).expect("続き").sample(), 999 - i64::from(reach));
            late = next;
        }
    }
}
