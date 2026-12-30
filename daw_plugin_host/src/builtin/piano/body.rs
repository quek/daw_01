//! 響板: 駒を押す力を、左右の音に変える。
//!
//! 低い方 (〜4 kHz) は響板の揺れ方 (モード) を 1 つずつの共鳴として持つ。実物の響板のモードの間隔 (約 20 Hz ごとに 1 つ)
//! と減衰に合わせてあり、どの駒の位置にどれだけ乗るかと、左右の耳への届き方はモードごとに違う。高い方は揺れ方が細かく
//! 重なって平らになるので、そのまま出す音 ([`Direct`]) が受け持つ。

use common::dsp::one_pole_coeff;

use super::string::BLOCK;
use crate::builtin::simd::{F8, LANES, Lane, ZERO, drop_dust};

const MODES: usize = 192;
const GROUPS: usize = MODES / LANES;
/// 最も低いモードと、モードの間隔 [Hz]。
const LOWEST_HZ: f32 = 58.0;
const SPACING_HZ: f32 = 20.0;
/// これを下回ったら無音とみなす (-120 dB)。
const SILENT: f32 = 1e-6;

/// 響板への入力: 低音側の駒・高音側の駒・弾いた・離した瞬間の雑音 (鍵盤の底と枠から響板へ直接伝わる)。
#[derive(Clone, Copy)]
pub struct Drive {
    pub bass: [f32; BLOCK],
    pub treble: [f32; BLOCK],
    pub knock: [f32; BLOCK],
}

impl Drive {
    pub const SILENT: Self = Self { bass: [0.0; BLOCK], treble: [0.0; BLOCK], knock: [0.0; BLOCK] };
}

#[derive(Clone, Copy)]
struct Modes {
    re: Lane,
    im: Lane,
    cos: Lane,
    sin: Lane,
    bass: Lane,
    treble: Lane,
    knock: Lane,
    left: Lane,
    right: Lane,
}

const NO_MODES: Modes =
    Modes { re: ZERO, im: ZERO, cos: ZERO, sin: ZERO, bass: ZERO, treble: ZERO, knock: ZERO, left: ZERO, right: ZERO };

/// 響板の広い面から出た音は、左右の耳 (マイク) に別々の時間差で届く。全域通過を重ねて、どの高さの大きさも変えずに
/// 時間だけを散らす [秒]。左右で長さを変えるので、左右の波形が別物になる (同じ波形だと、真ん中に固まって聞こえる)。
const SPREAD_SECS: [[f32; 3]; 2] = [[0.000_61, 0.001_37, 0.002_93], [0.000_83, 0.001_79, 0.002_41]];
const SPREAD_GAIN: f32 = 0.55;
/// 時間差の置き場 [frame] (192 kHz まで足りる)。
const LINE: usize = 1024;

/// 減衰しきった値を 0 にする (非正規化数は 1 演算が桁違いに遅い)。
fn without_dust(v: f32) -> f32 {
    if v.abs() < 1e-20 { 0.0 } else { v }
}

#[derive(Clone, Copy)]
struct AllPass {
    line: [f32; LINE],
    delay: usize,
}

impl AllPass {
    /// `at` = 通しの時刻 (置き場の添字は `LINE` で折り返す)。
    fn step(&mut self, x: f32, at: usize) -> f32 {
        let old = self.line[at.wrapping_sub(self.delay) % LINE];
        let into = without_dust(x + SPREAD_GAIN * old);
        self.line[at % LINE] = into;
        old - SPREAD_GAIN * into
    }
}

/// 響板の共鳴を通らずに出る音 (片耳ぶん): 低い方と、ごく高い方を落とし、時間を散らす。
struct Direct {
    low: f32,
    high: f32,
    spread: [AllPass; 3],
    at: usize,
}

impl Direct {
    fn new(sample_rate: f32, secs: [f32; 3]) -> Self {
        let line = |s: f32| AllPass { line: [0.0; LINE], delay: ((s * sample_rate) as usize).clamp(1, LINE - 1) };
        Self { low: 0.0, high: 0.0, spread: secs.map(line), at: 0 }
    }

    fn step(&mut self, x: f32, low_k: f32, high_k: f32) -> f32 {
        self.low = without_dust(self.low + low_k * (x - self.low));
        self.high = without_dust(self.high + high_k * (x - self.low - self.high));
        self.at = self.at.wrapping_add(1);
        self.spread.iter_mut().fold(self.high, |x, a| a.step(x, self.at))
    }

    fn is_silent(&self) -> bool {
        let quiet = |v: &f32| v.abs() < SILENT;
        quiet(&self.low) && quiet(&self.high) && self.spread.iter().all(|a| a.line.iter().all(quiet))
    }

    fn silence(&mut self) {
        (self.low, self.high) = (0.0, 0.0);
        for a in &mut self.spread {
            a.line.fill(0.0);
        }
    }
}

pub struct Body {
    modes: [Modes; GROUPS],
    direct: [Direct; 2],
    low_k: f32,
    high_k: f32,
}

/// 再現できる乱数 (xorshift)。響板のむらも打鍵の雑音も、起動ごとに変わってはいけない。
#[derive(Clone, Copy)]
pub struct Dice(u32);

impl Dice {
    /// `seed` は 0 以外。
    pub const fn new(seed: u32) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    /// 0..1。
    pub fn roll(&mut self) -> f32 {
        (self.next() >> 8) as f32 / 16_777_216.0
    }
}

impl Body {
    pub fn new(sample_rate: f32) -> Self {
        use std::f32::consts::{PI, TAU};
        let dt = 1.0 / sample_rate;
        let mut dice = Dice::new(0x5EED_1A2B);
        let mut modes = [NO_MODES; GROUPS];
        for i in 0..MODES {
            let (g, lane) = (&mut modes[i / LANES], i % LANES);
            let hz = LOWEST_HZ + SPACING_HZ * (i as f32 + 0.8 * (dice.roll() - 0.5));
            let sigma = 12.0 + 0.085 * hz;
            // 平らな入力に対して、全体として 1 倍になる大きさ。
            let size = 2.0 * (sigma * TAU * SPACING_HZ / PI).sqrt() * dt;
            let decay = (-sigma * dt).exp();
            let (sin, cos) = (TAU * hz * dt).sin_cos();
            (g.cos[lane], g.sin[lane]) = (cos * decay, sin * decay);
            let (bass, treble) = (TAU * dice.roll()).sin_cos();
            let (left, right) = (TAU * dice.roll()).sin_cos();
            (g.bass[lane], g.treble[lane]) = (size * bass, size * treble);
            // 雑音は木を伝わる音: ごく高い揺れ方はあまり動かさない。
            g.knock[lane] = size * (TAU * dice.roll()).sin() / (1.0 + (hz / 3_500.0).powi(2));
            (g.left[lane], g.right[lane]) = (left, right);
        }
        Self {
            modes,
            direct: SPREAD_SECS.map(|secs| Direct::new(sample_rate, secs)),
            low_k: one_pole_coeff(70.0, sample_rate),
            high_k: one_pole_coeff(5_500.0, sample_rate),
        }
    }

    /// `input` を鳴らして左右を上書きする。`body` = 1 サンプルごとの、共鳴の割合 (0..=1)。
    pub fn render(&mut self, input: &Drive, body: &[f32; BLOCK], left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(BLOCK);
        let (mut l, mut r) = ([F8::splat(0.0); BLOCK], [F8::splat(0.0); BLOCK]);
        for g in &mut self.modes {
            let (mut re, mut im) = (F8::load(&g.re), F8::load(&g.im));
            let (cos, sin) = (F8::load(&g.cos), F8::load(&g.sin));
            let (bass, treble) = (F8::load(&g.bass), F8::load(&g.treble));
            let thump = F8::load(&g.knock);
            let (to_l, to_r) = (F8::load(&g.left), F8::load(&g.right));
            for i in 0..n {
                let turned = re.mul(cos).sub(im.mul(sin));
                im = re.mul(sin).add(im.mul(cos));
                let x = bass.mul(F8::splat(input.bass[i]));
                let x = treble.mul_add(F8::splat(input.treble[i]), x);
                re = thump.mul_add(F8::splat(input.knock[i]), x).add(turned);
                l[i] = re.mul_add(to_l, l[i]);
                r[i] = re.mul_add(to_r, r[i]);
            }
            re.store(&mut g.re);
            im.store(&mut g.im);
        }
        for i in 0..n {
            let dry = 1.0 - 0.7 * body[i];
            let direct_l = self.direct[0].step(input.bass[i], self.low_k, self.high_k);
            let direct_r = self.direct[1].step(input.treble[i], self.low_k, self.high_k);
            left[i] = dry * direct_l + body[i] * l[i].sum();
            right[i] = dry * direct_r + body[i] * r[i].sum();
        }
    }

    /// 消えかけの揺れを片付ける (刻みごとに呼ぶ)。
    pub fn tidy(&mut self) {
        for g in &mut self.modes {
            drop_dust(&mut g.re);
            drop_dust(&mut g.im);
        }
    }

    /// 響きが消えたか。
    pub fn is_silent(&self) -> bool {
        self.direct.iter().all(Direct::is_silent)
            && self.modes.iter().flat_map(|g| g.re.iter().chain(&g.im)).all(|v| v.abs() < SILENT)
    }

    pub fn silence(&mut self) {
        for g in &mut self.modes {
            (g.re, g.im) = (ZERO, ZERO);
        }
        self.direct.iter_mut().for_each(Direct::silence);
    }
}
