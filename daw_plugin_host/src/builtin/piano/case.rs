//! 打鍵の衝撃: 鍵とアクションが鍵盤の底と枠を叩く「コッ」という音。弦の音が短く細い高音ほど目立ち、音の硬さになる。
//!
//! 鍵盤の底と枠を、響板とは別の揺れ方 (モード) の集まりとして持ち、打鍵の瞬間にまとめて揺らす。どの揺れ方がどれだけ
//! 動くかは叩く場所で決まるので、隣の鍵とは少し、離れた鍵とは大きく違う音になる (録音した実物では、3 つ隣の鍵との
//! 波形の一致が 0.5〜0.8)。同じ鍵はほぼ同じ音で、打つたびに少しだけ違う (実物で 0.85〜0.99)。
//!
//! 高さの分布と消える速さは、スタインウェイとヤマハ C5 の録音 (C6 から上) に合わせてある。

use super::body::Dice;
use super::string::BLOCK;
use crate::builtin::simd::{F8, LANES, Lane, ZERO, drop_dust};

const MODES: usize = 96;
const GROUPS: usize = MODES / LANES;
/// モードの高さの範囲 [Hz]。
const LOWEST_HZ: f32 = 60.0;
const HIGHEST_HZ: f32 = 3_600.0;
/// ハンマーの速さ 1 m/s で叩いたとき、揺れが急に小さくなり始める高さ [Hz]。実物では 2 kHz から上がほとんど無く、残すと
/// メトロノームのような、硬い「カチッ」という音になる。
const CORNER_HZ: f32 = 900.0;
/// 鍵 1 つ分の場所の違いで、揺れ方の向きが回る角度の上限 [rad]。
const PLACE_TURN: f32 = 0.45;
/// 打つたびのばらつきの角度の上限 [rad]。
const STRIKE_TURN: f32 = 0.6;
/// これを下回ったら無音とみなす (-120 dB)。
const SILENT: f32 = 1e-6;

#[derive(Clone, Copy)]
struct Modes {
    re: Lane,
    im: Lane,
    cos: Lane,
    sin: Lane,
    left: Lane,
    right: Lane,
}

const NO_MODES: Modes = Modes { re: ZERO, im: ZERO, cos: ZERO, sin: ZERO, left: ZERO, right: ZERO };

/// 1 つのモードの、叩かれ方。
#[derive(Clone, Copy)]
struct Touch {
    hz: f32,
    /// 鍵 0 での向きと、鍵 1 つごとの回り方 [rad]。
    start: f32,
    turn: f32,
    size: f32,
}

pub struct Case {
    modes: [Modes; GROUPS],
    touches: [Touch; MODES],
    rings: bool,
}

impl Case {
    pub fn new(sample_rate: f32) -> Self {
        use std::f32::consts::TAU;
        let dt = 1.0 / sample_rate;
        let mut dice = Dice::new(0x0C0C_0A5E);
        let mut modes = [NO_MODES; GROUPS];
        let touches = std::array::from_fn(|i| {
            let at = (i as f32 + dice.roll()) / MODES as f32;
            let hz = LOWEST_HZ * (HIGHEST_HZ / LOWEST_HZ).powf(at);
            let decay = (-(9.0 + 0.5 * hz.sqrt()) * dt).exp();
            let (sin, cos) = if hz < 0.45 * sample_rate { (TAU * hz * dt).sin_cos() } else { (0.0, 0.0) };
            let (left, right) = (TAU * dice.roll()).sin_cos();
            let (g, lane) = (&mut modes[i / LANES], i % LANES);
            (g.cos[lane], g.sin[lane], g.left[lane], g.right[lane]) = (cos * decay, sin * decay, left, right);
            Touch { hz, start: TAU * dice.roll(), turn: PLACE_TURN * (2.0 * dice.roll() - 1.0), size: (hz / 1_500.0).powf(0.9) }
        });
        Self { modes, touches, rings: false }
    }

    /// `key` の場所を叩く。`size` = 大きさ、`speed` = ハンマーの速さ [m/s] (速いほど高い成分が増える)。`seed` が同じなら
    /// 同じ音。
    pub fn strike(&mut self, key: u8, size: f32, speed: f32, seed: u32) {
        if size <= 0.0 {
            return;
        }
        let mut dice = Dice::new((seed ^ 0x51ED_270B).wrapping_mul(0x2C1B_3C6D) | 1);
        let corner = CORNER_HZ * speed.max(0.0).sqrt();
        for (i, t) in self.touches.iter().enumerate() {
            let place = t.start + t.turn * f32::from(key) + STRIKE_TURN * (2.0 * dice.roll() - 1.0);
            // 速度の側を動かすので、音は 0 から始まる。
            self.modes[i / LANES].im[i % LANES] += size * t.size * place.sin() / (1.0 + (t.hz / corner).powi(6));
        }
        self.rings = true;
    }

    /// 左右に足す。
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        if !self.rings {
            return;
        }
        let n = left.len().min(BLOCK);
        let (mut l, mut r) = ([F8::splat(0.0); BLOCK], [F8::splat(0.0); BLOCK]);
        for g in &mut self.modes {
            let (mut re, mut im) = (F8::load(&g.re), F8::load(&g.im));
            let (cos, sin) = (F8::load(&g.cos), F8::load(&g.sin));
            let (to_l, to_r) = (F8::load(&g.left), F8::load(&g.right));
            for i in 0..n {
                let turned = re.mul_add(cos, im.mul(sin));
                im = im.mul(cos).sub(re.mul(sin));
                re = turned;
                l[i] = re.mul_add(to_l, l[i]);
                r[i] = re.mul_add(to_r, r[i]);
            }
            re.store(&mut g.re);
            im.store(&mut g.im);
        }
        for i in 0..n {
            left[i] += l[i].sum();
            right[i] += r[i].sum();
        }
    }

    /// 刻みごとの片付け。鳴り終えたら計算を止める。
    pub fn tidy(&mut self) {
        if !self.rings {
            return;
        }
        for v in self.modes.iter_mut().flat_map(|g| [&mut g.re, &mut g.im]) {
            drop_dust(v);
        }
        if self.modes.iter().flat_map(|g| g.re.iter().chain(&g.im)).all(|v| v.abs() < SILENT) {
            self.silence();
        }
    }

    pub fn is_silent(&self) -> bool {
        !self.rings
    }

    pub fn silence(&mut self) {
        for g in &mut self.modes {
            (g.re, g.im) = (ZERO, ZERO);
        }
        self.rings = false;
    }
}
