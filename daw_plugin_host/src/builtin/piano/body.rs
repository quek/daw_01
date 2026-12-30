//! 響板: 駒を押す力を、左右の音に変える。
//!
//! 低い方 (〜4 kHz) は響板の揺れ方 (モード) を 1 つずつの共鳴として持つ。実物の響板のモードの間隔 (約 20 Hz ごとに 1 つ)
//! と減衰に合わせてあり、どの駒の位置にどれだけ乗るかと、左右の耳への届き方はモードごとに違う。高い方は揺れ方が細かく
//! 重なって平らになるので、そのまま出す音 ([`Direct`]) が受け持つ。

use crate::builtin::simd::{F8, LANES};
use super::string::BLOCK;

const MODES: usize = 192;
const GROUPS: usize = MODES / LANES;
/// 最も低いモードと、モードの間隔 [Hz]。
const LOWEST_HZ: f32 = 58.0;
const SPACING_HZ: f32 = 20.0;
/// これを下回ったら無音とみなす (-120 dB)。
const SILENT: f32 = 1e-6;

type Lane = [f32; LANES];
const ZERO: Lane = [0.0; LANES];

/// 響板への入力: 低音側の駒・高音側の駒・打鍵の衝撃。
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

/// 響板の共鳴を通らずに出る音: 低い方と、ごく高い方を落とす。
#[derive(Clone, Copy, Default)]
struct Direct {
    low: f32,
    high: f32,
}

impl Direct {
    fn step(&mut self, x: f32, low_k: f32, high_k: f32) -> f32 {
        self.low += low_k * (x - self.low);
        self.high += high_k * (x - self.low - self.high);
        self.high
    }
}

pub struct Body {
    modes: [Modes; GROUPS],
    direct: [Direct; 2],
    low_k: f32,
    high_k: f32,
}

/// 再現できる乱数 (0..1)。響板のむらは起動ごとに変わってはいけない。
struct Dice(u32);

impl Dice {
    fn roll(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / 16_777_216.0
    }
}

impl Body {
    pub fn new(sample_rate: f32) -> Self {
        use std::f32::consts::{PI, TAU};
        let dt = 1.0 / sample_rate;
        let mut dice = Dice(0x5EED_1A2B);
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
            // 打鍵の衝撃は、低い揺れ方だけを動かす。
            g.knock[lane] = size * (TAU * dice.roll()).sin() / (1.0 + (hz / 350.0).powi(2));
            (g.left[lane], g.right[lane]) = (left, right);
        }
        let pole = |hz: f32| 1.0 - (-TAU * hz * dt).exp();
        Self { modes, direct: [Direct::default(); 2], low_k: pole(70.0), high_k: pole(5_500.0) }
    }

    /// `input` を鳴らして左右を上書きする。`body` = 共鳴の割合 (0..=1)、`knock` = 打鍵の衝撃の強さ。
    pub fn render(&mut self, input: &Drive, knock: f32, body: f32, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(BLOCK);
        let (mut l, mut r) = ([F8::splat(0.0); BLOCK], [F8::splat(0.0); BLOCK]);
        for g in &mut self.modes {
            let (mut re, mut im) = (F8::load(&g.re), F8::load(&g.im));
            let (cos, sin) = (F8::load(&g.cos), F8::load(&g.sin));
            let (bass, treble) = (F8::load(&g.bass), F8::load(&g.treble));
            let thump = F8::load(&g.knock).mul(F8::splat(knock));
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
        let dry = 1.0 - 0.7 * body;
        for i in 0..n {
            let direct_l = self.direct[0].step(input.bass[i], self.low_k, self.high_k);
            let direct_r = self.direct[1].step(input.treble[i], self.low_k, self.high_k);
            left[i] = dry * direct_l + body * l[i].sum();
            right[i] = dry * direct_r + body * r[i].sum();
        }
    }

    /// 響きが消えたか。
    pub fn is_silent(&self) -> bool {
        self.direct.iter().all(|d| d.low.abs() < SILENT && d.high.abs() < SILENT)
            && self.modes.iter().flat_map(|g| g.re.iter().chain(&g.im)).all(|v| v.abs() < SILENT)
    }

    pub fn silence(&mut self) {
        for g in &mut self.modes {
            (g.re, g.im) = (ZERO, ZERO);
        }
        self.direct = [Direct::default(); 2];
    }
}
