//! 内蔵 Auto Filter の設計: 値 → 係数 ([`Design`]) と、その振幅応答 / LFO の波形。
//!
//! daw_audio は [`Design`] をそのままサンプルごとに回し、daw_gui は同じ [`Design::magnitude`] で曲線を描く
//! (式を 2 か所に持たない)。非線形の回路の曲線は、小さい音での応答。
//!
//! 式の出典:
//! - 状態変数フィルタ (台形則): Andrew Simper, "Solving the continuous SVF equations using trapezoidal integration"
//!   <https://cytomic.com/files/dsp/SvfLinearTrapOptimised2.pdf>
//! - Sallen-Key / ラダー / 帰還の中の飽和: Vadim Zavalishin, *The Art of VA Filter Design* 2.1.0 §5 / §6
//! - 母音: Peterson & Barney (1952), 男声の平均のフォルマント周波数と振幅
//!
//! 台形則の応答は、アナログの応答を `x = tan(πf/fs) / g` で引いたものに厳密に一致する。

use std::f32::consts::{PI, SQRT_2};

use super::{Biquad, below_nyquist, catmull_rom, db_to_amp};
use crate::model::{AutoFilterSettings, FilterCircuit, FilterKind, FilterSlope, LfoWave, ScFilterKind};
use crate::modulators::{lfo_shape_value, random_unit, smoothstep, warp_phase};

/// LFO / エンベロープの量 100% (`motion` = 1) が動かすオクターブ数。
const MOTION_OCTAVES: f32 = 8.0;
/// `motion` = 1 が Vowel の高さを動かす半音数。
const MOTION_SEMITONES: f32 = 36.0;
/// 直列か並列に並ぶ段の最大数。
pub const MAX_STAGES: usize = 5;
/// 平らな特性 (Butterworth) の各段の `1/Q`。山は最後の段だけが作る。
const BUTTERWORTH_2: [f32; 1] = [SQRT_2];
pub const BUTTERWORTH_4: [f32; 2] = [1.847_759, 0.765_367];
const BUTTERWORTH_8: [f32; 4] = [1.961_571, 1.662_939, 1.111_14, 0.390_181];
/// Res 100% の `1/Q`。どの回路も発振の手前で止める (無音なのに鳴り続けることが無い)。
const SHARPEST: f32 = 1.0 / 18.0;
/// ラダーの Res 100% の帰還 (4 で発振)。
const LADDER_MAX_FEEDBACK: f32 = 3.75;
/// ラダーの帰還で痩せる低域を補う割合。
const LADDER_MAKEUP: f32 = 0.5;
/// DFM の帰還の歪みの強さ。
const DAMPING_DISTORTION: f32 = 0.25;
/// Notch + LP の Morph 0% で、ノッチがカットオフより低い所にあるオクターブ数。
const NOTCH_DISTANCE: f32 = 4.0;
/// DJ の中央で原音から切り替わる幅。
const DJ_FADE: f32 = 0.03;
/// Comb の帰還 / 引き算の量 (Res 0% / 100%)。
const COMB_DEPTH: (f32, f32) = (0.5, 0.97);

/// 2 次の状態変数フィルタ 1 段。出力は `hp·HP + bp·(k·BP) + lp·LP` (`k·BP` = 山の高さ 1 の帯域)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stage {
    /// `tan(π fc / fs)`。
    pub g: f32,
    /// `1/Q`。
    pub k: f32,
    pub hp: f32,
    pub bp: f32,
    pub lp: f32,
}

impl Stage {
    const THROUGH: Self = Self { g: 0.1, k: SQRT_2, hp: 1.0, bp: 1.0, lp: 1.0 };

    fn new(g: f32, k: f32, [hp, bp, lp]: [f32; 3]) -> Self {
        Self { g, k, hp, bp, lp }
    }

    fn step_to(&self, to: &Self, by: f32) -> Self {
        let d = |a: f32, b: f32| (b - a) * by;
        Self {
            g: d(self.g, to.g),
            k: d(self.k, to.k),
            hp: d(self.hp, to.hp),
            bp: d(self.bp, to.bp),
            lp: d(self.lp, to.lp),
        }
    }

    fn add(&mut self, d: &Self) {
        self.g += d.g;
        self.k += d.k;
        self.hp += d.hp;
        self.bp += d.bp;
        self.lp += d.lp;
    }

    /// 応答 (実部, 虚部)。`t` = `tan(πf/fs)`。
    fn response(&self, t: f32) -> (f32, f32) {
        let x = t / self.g;
        let (num, den) = ((self.lp - self.hp * x * x, self.bp * self.k * x), (1.0 - x * x, self.k * x));
        divide(num, den)
    }
}

/// 直列の最後の段の作り。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Core {
    Linear,
    /// 帯域の帰還に 2 次の歪みを足す (DFM)。
    Damped,
    SallenKey,
    Ladder,
}

/// 信号の流れ。変わったときは状態を引き継げないので、音を絞ってから切り替える。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topology {
    /// `stages` 段の直列。最後の 1 段が `core`。
    Cascade { stages: usize, core: Core },
    /// 並列の和 (Vowel)。
    Bank,
    Comb,
    /// 一定の間隔で値を取り直して保つ (Resampling)。
    Hold,
}

/// 1 チャンネルぶんの係数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Design {
    pub topology: Topology,
    pub stages: [Stage; MAX_STAGES],
    /// ラダーの出力の混ぜ方 (入力側の節点, y1..y4)。
    pub taps: [f32; 5],
    /// ラダーの帰還。
    pub feedback: f32,
    /// DFM の歪み。
    pub distortion: f32,
    /// Comb: 遅延 (サンプル)、帰還、引き算、音量。
    pub delay: f32,
    pub comb_feedback: f32,
    pub comb_subtract: f32,
    pub comb_gain: f32,
    /// Hold: 1 サンプルで進む周期。
    pub hold_rate: f32,
}

/// フィルタを回す速さ。HQ は 2 倍のレートで回す。
#[inline]
#[must_use]
pub fn processing_rate(hi_quality: bool, sample_rate: f32) -> f32 {
    if hi_quality { sample_rate * 2.0 } else { sample_rate }
}

impl Design {
    fn empty(topology: Topology) -> Self {
        Self {
            topology,
            stages: [Stage::THROUGH; MAX_STAGES],
            taps: [0.0; 5],
            feedback: 0.0,
            distortion: 0.0,
            delay: 2.0,
            comb_feedback: 0.0,
            comb_subtract: 0.0,
            comb_gain: 1.0,
            hold_rate: 1.0,
        }
    }

    /// `s` の値を `motion` (LFO + エンベロープ、±1 で全幅) だけ動かしたフィルタ。`sample_rate` は処理する速さ。
    #[must_use]
    pub fn new(s: &AutoFilterSettings, motion: f32, sample_rate: f32) -> Self {
        let warp = |hz: f32| (PI * hz.clamp(5.0, sample_rate * 0.45) / sample_rate).tan();
        let fc = main_hz(s, motion);
        let res = (s.res_pct * 0.01).clamp(0.0, 1.0);
        let morph = (s.morph_pct * 0.01).clamp(0.0, 1.0);
        match s.kind {
            FilterKind::LowPass => circuit(s, warp(fc), res, LOW_PASS),
            FilterKind::HighPass => circuit(s, warp(fc), res, HIGH_PASS),
            FilterKind::BandPass => circuit(s, warp(fc), res, BAND_PASS),
            FilterKind::Notch => circuit(s, warp(fc), res, NOTCH),
            FilterKind::Morph => circuit(s, warp(fc), res, morph_mix(morph)),
            FilterKind::NotchLp => {
                let notch = Stage::new(warp(fc * (-NOTCH_DISTANCE * (1.0 - morph)).exp2()), SQRT_2, NOTCH);
                let mut d = cascade(s.effective_slope(), warp(fc), res, LOW_PASS, Core::Linear);
                if let Topology::Cascade { stages, .. } = &mut d.topology {
                    d.stages.copy_within(0..*stages, 1);
                    d.stages[0] = notch;
                    *stages += 1;
                }
                d
            }
            FilterKind::Dj => {
                let c = dj_position(s, motion);
                let side = if c < 0.0 { LOW_PASS } else { HIGH_PASS };
                let fade = (c.abs() / DJ_FADE).min(1.0);
                let mix = side.map(|v| 1.0 + (v - 1.0) * fade);
                cascade(FilterSlope::Db24, warp(fc), res * c.abs(), mix, Core::Linear)
            }
            FilterKind::Comb => {
                let mut d = Self::empty(Topology::Comb);
                let depth = COMB_DEPTH.0 + (COMB_DEPTH.1 - COMB_DEPTH.0) * res;
                d.delay = (sample_rate / fc).max(2.0);
                d.comb_feedback = depth * (1.0 - morph);
                d.comb_subtract = depth * morph;
                // 山の高さ 1/(1-a) を半分 (dB) に抑える。
                d.comb_gain = (1.0 - d.comb_feedback).sqrt();
                d
            }
            FilterKind::Resampling => {
                let mut d = Self::empty(Topology::Hold);
                d.hold_rate = (fc / sample_rate).min(1.0);
                d
            }
            FilterKind::Vowel => vowel(s, vowel_semitones(s, motion), morph, warp),
        }
    }

    /// `n` サンプルで `to` に着く、1 サンプルぶんの差 ([`Self::add`] で足していく)。
    #[must_use]
    pub fn step_to(&self, to: &Self, n: usize) -> Self {
        let by = 1.0 / n.max(1) as f32;
        let d = |a: f32, b: f32| (b - a) * by;
        Self {
            topology: to.topology,
            stages: std::array::from_fn(|i| self.stages[i].step_to(&to.stages[i], by)),
            taps: std::array::from_fn(|i| d(self.taps[i], to.taps[i])),
            feedback: d(self.feedback, to.feedback),
            distortion: d(self.distortion, to.distortion),
            delay: d(self.delay, to.delay),
            comb_feedback: d(self.comb_feedback, to.comb_feedback),
            comb_subtract: d(self.comb_subtract, to.comb_subtract),
            comb_gain: d(self.comb_gain, to.comb_gain),
            hold_rate: d(self.hold_rate, to.hold_rate),
        }
    }

    #[inline]
    pub fn add(&mut self, d: &Self) {
        match self.topology {
            Topology::Cascade { stages, core } => {
                for (s, d) in self.stages[..stages].iter_mut().zip(&d.stages) {
                    s.add(d);
                }
                if core == Core::Ladder {
                    for (t, d) in self.taps.iter_mut().zip(&d.taps) {
                        *t += d;
                    }
                    self.feedback += d.feedback;
                }
            }
            Topology::Bank => {
                for (s, d) in self.stages[..FORMANTS].iter_mut().zip(&d.stages) {
                    s.add(d);
                }
            }
            Topology::Comb => {
                self.delay += d.delay;
                self.comb_feedback += d.comb_feedback;
                self.comb_subtract += d.comb_subtract;
                self.comb_gain += d.comb_gain;
            }
            Topology::Hold => self.hold_rate += d.hold_rate,
        }
    }

    /// `hz` での振幅の倍率 (小さい音のとき)。
    #[must_use]
    pub fn magnitude(&self, hz: f32, sample_rate: f32) -> f32 {
        let hz = below_nyquist(hz, sample_rate);
        let warped = || (PI * hz / sample_rate).tan();
        let product = |stages: &[Stage], t: f32| stages.iter().map(|s| length(s.response(t))).product::<f32>();
        match self.topology {
            Topology::Cascade { stages, core: Core::Ladder } => {
                let t = warped();
                product(&self.stages[..stages - 1], t) * self.ladder_magnitude(t / self.stages[stages - 1].g)
            }
            Topology::Cascade { stages, .. } => product(&self.stages[..stages], warped()),
            Topology::Bank => {
                let t = warped();
                let sum = self.stages[..FORMANTS].iter().map(|s| s.response(t)).fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
                length(sum)
            }
            Topology::Comb => {
                // 遅れた音は、音と同じ 4 点の補間で読む (半端な遅延では、高い所ほど痩せる)。
                let whole = self.delay.floor();
                let [a, b, c, d] =
                    [-1.0, 0.0, 1.0, 2.0].map(|i| (std::f32::consts::TAU * hz / sample_rate * (whole + i)).sin_cos());
                let t = self.delay - whole;
                let (sin, cos) = (catmull_rom(a.0, b.0, c.0, d.0, t), catmull_rom(a.1, b.1, c.1, d.1, t));
                let one_minus = |k: f32| (1.0 - k * cos).hypot(k * sin);
                self.comb_gain * one_minus(self.comb_subtract) / one_minus(self.comb_feedback)
            }
            Topology::Hold => {
                let x = PI * hz / (self.hold_rate * sample_rate);
                if x.abs() < 1e-3 { 1.0 } else { (x.sin() / x).abs() }
            }
        }
    }

    /// 応答の山と谷の先がある高さ (Hz)。`None` = 高い所まで数え切れないほど並ぶ。
    #[must_use]
    pub fn tips(&self, sample_rate: f32) -> Option<impl Iterator<Item = f32> + '_> {
        let (stages, ladder) = match self.topology {
            Topology::Cascade { stages, core } => (stages, (core == Core::Ladder).then(|| stages - 1)),
            Topology::Bank => (FORMANTS, None),
            Topology::Comb | Topology::Hold => return None,
        };
        // ラダーの山は、帰還が強いほどカットオフに近づく: `(1+s)^4 = -K` の根の虚部。谷 (12 dB の Notch) はカットオフにある。
        let peak = move |i: usize| if ladder == Some(i) { self.feedback.sqrt().sqrt() / SQRT_2 } else { 1.0 };
        let peaks = self.stages[..stages].iter().enumerate().map(move |(i, s)| s.g * peak(i));
        Some(peaks.chain(ladder.map(|i| self.stages[i].g)).map(move |g| g.atan() * sample_rate / PI))
    }

    fn ladder_magnitude(&self, x: f32) -> f32 {
        // 分子 Σ tap_n (1+jx)^(4-n)、分母 (1+jx)^4 + K。
        let (mut num, mut power) = ((0.0, 0.0), (1.0, 0.0));
        for (i, tap) in self.taps.iter().enumerate().rev() {
            num = (num.0 + tap * power.0, num.1 + tap * power.1);
            if i > 0 {
                power = (power.0 - power.1 * x, power.1 + power.0 * x);
            }
        }
        self.ladder_input_gain() * length(num) / length((power.0 + self.feedback, power.1))
    }

    /// ラダーの入力の倍率。
    #[inline]
    #[must_use]
    pub fn ladder_input_gain(&self) -> f32 {
        1.0 + LADDER_MAKEUP * self.feedback
    }
}

fn length((re, im): (f32, f32)) -> f32 {
    re.hypot(im)
}

fn divide(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    let n = (b.0 * b.0 + b.1 * b.1).max(1e-18);
    ((a.0 * b.0 + a.1 * b.1) / n, (a.1 * b.0 - a.0 * b.1) / n)
}

/// `[HP, BP, LP]` の混ぜ方。
const LOW_PASS: [f32; 3] = [0.0, 0.0, 1.0];
const HIGH_PASS: [f32; 3] = [1.0, 0.0, 0.0];
const BAND_PASS: [f32; 3] = [0.0, 1.0, 0.0];
const NOTCH: [f32; 3] = [1.0, 0.0, 1.0];

/// Morph: 0 = LP、0.5 = BP、1 = HP。
fn morph_mix(t: f32) -> [f32; 3] {
    let bp = 1.0 - (2.0 * t - 1.0).abs();
    [(2.0 * t - 1.0).max(0.0), bp, (1.0 - 2.0 * t).max(0.0)]
}

fn sharpen(flat: f32, res: f32) -> f32 {
    flat * (SHARPEST / flat).powf(res)
}

/// 直列の設計。山は最後の段だけが作る。
fn cascade(slope: FilterSlope, g: f32, res: f32, mix: [f32; 3], core: Core) -> Design {
    let (flat, mix): (&[f32], _) = match slope {
        // 同じ高さの極 2 つ (k = 2) のうち 1 つを BP の半分で打ち消すと、1 次の LP / HP になる。
        FilterSlope::Db6 => (&[2.0], [mix[0], mix[1] + 0.5 * (mix[0] + mix[2]), mix[2]]),
        FilterSlope::Db12 => (&BUTTERWORTH_2, mix),
        FilterSlope::Db24 => (&BUTTERWORTH_4, mix),
        FilterSlope::Db48 => (&BUTTERWORTH_8, mix),
    };
    let mut d = Design::empty(Topology::Cascade { stages: flat.len(), core });
    let last = flat.len() - 1;
    for (i, (stage, k)) in d.stages.iter_mut().zip(flat).enumerate() {
        *stage = Stage::new(g, if i == last { sharpen(*k, res) } else { *k }, mix);
    }
    d
}

/// 回路の選択が効く種類。
fn circuit(s: &AutoFilterSettings, g: f32, res: f32, mix: [f32; 3]) -> Design {
    let slope = s.effective_slope();
    match s.circuit {
        FilterCircuit::Svf => cascade(slope, g, res, mix, Core::Linear),
        FilterCircuit::Dfm => {
            let mut d = cascade(slope, g, res, mix, Core::Damped);
            d.distortion = DAMPING_DISTORTION;
            d
        }
        FilterCircuit::Ms2 => cascade(slope, g, res, mix, Core::SallenKey),
        FilterCircuit::Prd => ladder(slope, g, res, mix),
    }
}

/// ラダー。48 dB は前に 24 dB の直列を置く。
fn ladder(slope: FilterSlope, g: f32, res: f32, [hp, bp, lp]: [f32; 3]) -> Design {
    let pre: &[f32] = if slope == FilterSlope::Db48 { &BUTTERWORTH_4 } else { &[] };
    let mut d = Design::empty(Topology::Cascade { stages: pre.len() + 1, core: Core::Ladder });
    for (stage, k) in d.stages.iter_mut().zip(pre) {
        *stage = Stage::new(g, *k, [hp, bp, lp]);
    }
    d.stages[pre.len()] = Stage::new(g, 2.0, [hp, bp, lp]);
    // 極が全部同じ高さなので、節点の差で HP / BP / ノッチが作れる。
    type Taps = [f32; 5];
    let (h, b, l, notch): (Taps, Taps, Taps, Taps) = match slope {
        FilterSlope::Db6 => {
            ([1.0, -1.0, 0.0, 0.0, 0.0], [0.0, 2.0, -2.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0, 0.0])
        }
        FilterSlope::Db12 => {
            ([1.0, -2.0, 1.0, 0.0, 0.0], [0.0, 2.0, -2.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0, 0.0], [1.0, -2.0, 2.0, 0.0, 0.0])
        }
        FilterSlope::Db24 | FilterSlope::Db48 => {
            ([1.0, -4.0, 6.0, -4.0, 1.0], [0.0, 0.0, 4.0, -8.0, 4.0], [0.0, 0.0, 0.0, 0.0, 1.0], [1.0, -4.0, 8.0, -8.0, 4.0])
        }
    };
    d.taps = if hp > 0.0 && lp > 0.0 { notch } else { std::array::from_fn(|i| hp * h[i] + bp * b[i] + lp * l[i]) };
    d.feedback = LADDER_MAX_FEEDBACK * res;
    d
}

/// 母音の山の数。
pub const FORMANTS: usize = 3;
/// 母音 1 つの山 (Hz, dB)。
type Formants = [(f32, f32); FORMANTS];
/// a → e → i → o → u (Peterson & Barney 1952 の /ɑ ɛ i ɔ u/)。
const VOWELS: [Formants; 5] = [
    [(730.0, -1.0), (1090.0, -5.0), (2440.0, -28.0)],
    [(530.0, -2.0), (1840.0, -17.0), (2480.0, -24.0)],
    [(270.0, -4.0), (2290.0, -24.0), (3010.0, -28.0)],
    [(570.0, 0.0), (840.0, -7.0), (2410.0, -34.0)],
    [(300.0, -3.0), (870.0, -19.0), (2240.0, -43.0)],
];
/// 山の幅 (Hz)。
const FORMANT_WIDTH: [f32; FORMANTS] = [90.0, 110.0, 170.0];

fn vowel(s: &AutoFilterSettings, semitones: f32, even: f32, warp: impl Fn(f32) -> f32) -> Design {
    let at = (s.formant_pct * 0.01).clamp(0.0, 1.0) * (VOWELS.len() - 1) as f32;
    let i = (at as usize).min(VOWELS.len() - 2);
    let t = at - i as f32;
    let shift = (semitones / 12.0).exp2();
    let mut d = Design::empty(Topology::Bank);
    for (n, stage) in d.stages.iter_mut().take(FORMANTS).enumerate() {
        let ((f0, a0), (f1, a1)) = (VOWELS[i][n], VOWELS[i + 1][n]);
        let hz = f0 * (f1 / f0).powf(t);
        let gain = db_to_amp((a0 + (a1 - a0) * t) * (1.0 - even));
        *stage = Stage::new(warp(hz * shift), FORMANT_WIDTH[n] / hz, [0.0, gain, 0.0]);
    }
    d
}

/// DJ の左右の位置 (-1..=1)。
fn dj_position(s: &AutoFilterSettings, motion: f32) -> f32 {
    (s.dj_pct * 0.01 + motion).clamp(-1.0, 1.0)
}

/// Vowel の高さ (半音)。
fn vowel_semitones(s: &AutoFilterSettings, motion: f32) -> f32 {
    s.pitch_st + motion * MOTION_SEMITONES
}

/// `motion` だけ動かした後のカットオフ (Hz)。
fn main_hz(s: &AutoFilterSettings, motion: f32) -> f32 {
    let hz = match s.kind {
        FilterKind::Dj => match dj_position(s, motion) {
            c if c < 0.0 => 20_000.0 * (60.0_f32 / 20_000.0).powf(-c),
            c => 20.0 * (10_000.0_f32 / 20.0).powf(c),
        },
        _ => s.freq_hz * (motion * MOTION_OCTAVES).exp2(),
    };
    hz.clamp(20.0, 20_000.0)
}

/// 検出信号のフィルタ。
#[must_use]
pub fn sidechain_filter(s: &AutoFilterSettings, sample_rate: f32) -> Biquad {
    let (hz, q, gain) = (s.sc_freq_hz, s.sc_q, s.sc_filter_gain_db);
    match s.sc_kind {
        ScFilterKind::HighPass => Biquad::high_pass(sample_rate, hz, q),
        ScFilterKind::LowShelf => Biquad::low_shelf(sample_rate, hz, q, gain),
        ScFilterKind::Peak => Biquad::peaking(sample_rate, hz, q, gain),
        ScFilterKind::HighShelf => Biquad::high_shelf(sample_rate, hz, q, gain),
        ScFilterKind::LowPass => Biquad::low_pass(sample_rate, hz, q),
        ScFilterKind::BandPass => Biquad::band_pass(sample_rate, hz, q),
    }
}

/// 1 チャンネルの LFO の値 (-1..=1)。`cycle` = 何周目か (小数)、`seed` = 乱数の波形の種。時刻の純関数なので、
/// 再生と書き出しで同じ動きになる。
#[must_use]
pub fn lfo_value(s: &AutoFilterSettings, cycle: f64, seed: u64) -> f32 {
    use crate::model::LfoShape as Shape;
    let morph = (s.lfo_morph_pct * 0.01).clamp(-1.0, 1.0);
    let skewed = |shape: Shape, phase: f64| {
        2.0 * lfo_shape_value(shape, warp_phase(shape, phase.rem_euclid(1.0), 0.5 + 0.5 * morph)) - 1.0
    };
    // 勾配を指数で曲げる。
    let bent = |phase: f64| (phase.rem_euclid(1.0) as f32).powf((2.5 * morph).exp2());
    let step = cycle.floor();
    let frac = (cycle - step) as f32;
    let random = |n: i64| 2.0 * random_unit(seed, step as i64 + n) - 1.0;
    match s.lfo_wave {
        LfoWave::Sine => skewed(Shape::Sine, cycle),
        // 0 から上がり始める (Sine と揃える)。
        LfoWave::Triangle => skewed(Shape::Triangle, cycle + 0.25),
        LfoWave::Saw => skewed(Shape::SawUp, cycle + 0.5),
        LfoWave::Square => skewed(Shape::Square, cycle),
        LfoWave::RampUp => 2.0 * bent(cycle) - 1.0,
        LfoWave::RampDown => 1.0 - 2.0 * bent(cycle),
        LfoWave::Wander => {
            let (a, b) = (random(0), random(1));
            a + (b - a) * smoothstep(frac)
        }
        LfoWave::SampleHold => {
            let smooth = (s.lfo_smooth_pct * 0.01).clamp(0.0, 1.0);
            let glide = if smooth <= 0.0 { 1.0 } else { smoothstep((frac / smooth).min(1.0)) };
            let (a, b) = (random(-1), random(0));
            a + (b - a) * glide
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LfoDiv, LfoTimeMode};

    const SR: f32 = 48_000.0;

    fn db(s: &AutoFilterSettings, hz: f32) -> f32 {
        20.0 * Design::new(s, 0.0, SR).magnitude(hz, SR).max(1e-15).log10()
    }

    fn set(kind: FilterKind) -> AutoFilterSettings {
        AutoFilterSettings { kind, freq_hz: 1_000.0, ..AutoFilterSettings::default() }
    }

    #[test]
    fn each_type_passes_and_cuts_the_right_side() {
        for &circuit in FilterCircuit::ALL {
            for slope in [FilterSlope::Db12, FilterSlope::Db24] {
                let s = |kind| AutoFilterSettings { circuit, slope, ..set(kind) };
                let what = format!("{circuit:?} {slope:?}");
                assert!(db(&s(FilterKind::LowPass), 50.0).abs() < 0.5, "{what}");
                assert!(db(&s(FilterKind::LowPass), 8_000.0) < -30.0, "{what}");
                assert!(db(&s(FilterKind::HighPass), 15_000.0).abs() < 1.5, "{what}");
                assert!(db(&s(FilterKind::HighPass), 100.0) < -30.0, "{what}");
                assert!(db(&s(FilterKind::BandPass), 1_000.0).abs() < 0.5, "{what}");
                assert!(db(&s(FilterKind::BandPass), 50.0) < -15.0, "{what}");
                assert!(db(&s(FilterKind::Notch), 1_000.0) < -40.0, "{what}");
                assert!(db(&s(FilterKind::Notch), 30.0).abs() < 0.5, "{what}");
            }
        }
    }

    /// Morph の両端と中央は LP / BP / HP と同じ特性で、傾きは 1 オクターブごとの落ち方に出る。
    #[test]
    fn morph_moves_from_low_pass_through_band_pass_to_high_pass() {
        for (morph_pct, kind) in [(0.0, FilterKind::LowPass), (50.0, FilterKind::BandPass), (100.0, FilterKind::HighPass)] {
            for hz in [100.0, 900.0, 5_000.0] {
                let got = db(&AutoFilterSettings { morph_pct, ..set(FilterKind::Morph) }, hz);
                assert!((got - db(&set(kind), hz)).abs() < 0.01, "{kind:?} {hz}");
            }
        }
        for &circuit in FilterCircuit::ALL {
            for (slope, per_octave) in
                [(FilterSlope::Db6, 6.0), (FilterSlope::Db12, 12.0), (FilterSlope::Db24, 24.0), (FilterSlope::Db48, 48.0)]
            {
                let s = AutoFilterSettings { slope, circuit, morph_pct: 100.0, ..set(FilterKind::Morph) };
                let fall = db(&s, 200.0) - db(&s, 100.0);
                assert!((fall - per_octave).abs() < 1.0, "{circuit:?} {slope:?}: {fall}");
            }
        }
    }

    /// 山は Res とともに高くなり、どの回路も発振しない (曲線が有限)。
    #[test]
    fn resonance_raises_a_finite_peak() {
        for &circuit in FilterCircuit::ALL {
            let peak = |res_pct| db(&AutoFilterSettings { circuit, res_pct, ..set(FilterKind::LowPass) }, 1_000.0);
            assert!(peak(0.0) < peak(50.0) && peak(50.0) < peak(100.0), "{circuit:?}");
            assert!((15.0..30.0).contains(&peak(100.0)), "{circuit:?}: {}", peak(100.0));
        }
    }

    #[test]
    fn special_types_have_their_landmarks() {
        // DJ: 中央は素通し、左は高域、右は低域を削る。
        let dj = |dj_pct| AutoFilterSettings { dj_pct, ..set(FilterKind::Dj) };
        for hz in [30.0, 1_000.0, 15_000.0] {
            assert!(db(&dj(0.0), hz).abs() < 1e-3);
        }
        assert!(db(&dj(-60.0), 12_000.0) < -40.0 && db(&dj(-60.0), 60.0).abs() < 0.5);
        assert!(db(&dj(60.0), 60.0) < -40.0 && db(&dj(60.0), 12_000.0).abs() < 0.5);
        // Comb: Morph の低い側は fc の倍数が山、高い側は谷。
        let comb = |morph_pct| AutoFilterSettings { morph_pct, res_pct: 80.0, ..set(FilterKind::Comb) };
        for n in [1.0, 2.0, 3.0] {
            assert!(db(&comb(0.0), 1_000.0 * n) > db(&comb(0.0), 1_000.0 * n + 500.0) + 10.0);
            assert!(db(&comb(100.0), 1_000.0 * n) < db(&comb(100.0), 1_000.0 * n + 500.0) - 10.0);
        }
        // Notch + LP: Morph 100% でノッチがカットオフに重なる。
        assert!(db(&AutoFilterSettings { morph_pct: 100.0, ..set(FilterKind::NotchLp) }, 1_000.0) < -40.0);
        assert!(db(&AutoFilterSettings { morph_pct: 50.0, ..set(FilterKind::NotchLp) }, 250.0) < -40.0);
        // Vowel: a の 1 つ目の山。1 オクターブ上げると山も上がる。
        let a = |pitch_st, hz| db(&AutoFilterSettings { pitch_st, ..set(FilterKind::Vowel) }, hz);
        assert!(a(0.0, 730.0) > a(0.0, 300.0) + 10.0);
        assert!((a(12.0, 1_460.0) - a(0.0, 730.0)).abs() < 0.3);
    }

    /// 動きの向き: 正の量はカットオフを上げ、100% で 8 オクターブ。
    #[test]
    fn motion_shifts_the_cutoff_in_octaves() {
        let s = AutoFilterSettings { freq_hz: 100.0, ..AutoFilterSettings::default() };
        assert!((main_hz(&s, 0.25) - 400.0).abs() < 0.1);
        assert!((main_hz(&s, -0.125) - 50.0).abs() < 0.1);
        assert_eq!(main_hz(&s, 5.0), 20_000.0);
    }

    #[test]
    fn lfo_stays_in_range_and_repeats() {
        for &lfo_wave in LfoWave::ALL {
            for lfo_morph_pct in [-100.0, 0.0, 100.0] {
                let s = AutoFilterSettings { lfo_wave, lfo_morph_pct, lfo_smooth_pct: 50.0, ..AutoFilterSettings::default() };
                for i in -40..80 {
                    let c = f64::from(i) * 0.05 + 0.013;
                    let v = lfo_value(&s, c, 7);
                    assert!((-1.0..=1.0).contains(&v), "{lfo_wave:?} {c}: {v}");
                    if !lfo_wave.is_random() {
                        assert!((v - lfo_value(&s, c + 1.0, 7)).abs() < 1e-4);
                    }
                }
            }
        }
        // 波形は種類ごとに違い、Sine / Triangle / Saw は 0 から上がり始める。
        for lfo_wave in [LfoWave::Sine, LfoWave::Triangle, LfoWave::Saw] {
            let s = AutoFilterSettings { lfo_wave, ..AutoFilterSettings::default() };
            assert!(lfo_value(&s, 0.0, 0).abs() < 1e-5 && lfo_value(&s, 0.1, 0) > 0.1, "{lfo_wave:?}");
        }
    }

    #[test]
    fn lfo_period_follows_the_time_mode() {
        let beats = |lfo_mode| AutoFilterSettings { lfo_mode, lfo_div: LfoDiv::D4, lfo_sixteenths: 3.0, ..Default::default() }.lfo_beats();
        assert_eq!(beats(LfoTimeMode::Rate), None);
        assert_eq!(beats(LfoTimeMode::Synced), Some(1.0));
        assert_eq!(beats(LfoTimeMode::Dotted), Some(1.5));
        assert!((beats(LfoTimeMode::Triplet).unwrap() - 2.0 / 3.0).abs() < 1e-12);
        assert_eq!(beats(LfoTimeMode::Sixteenth), Some(0.75));
        assert_eq!(LfoDiv::B8.beats(crate::note_value::NoteKind::Straight), 32.0);
    }
}
