//! 内蔵 Auto Filter。係数の作り方は [`common::dsp::auto_filter`] (GUI の曲線と同じ)、ここが持つのは状態と時間の進め方。
//!
//! 係数は [`CONTROL`] サンプルごとに作り、間は直線でつなぐ (LFO が速くても段にならない)。区切りは buffer の境目と
//! 無関係に数えるので、buffer の大きさで音が変わらない。種類か信号の流れ (`Topology`) が変わるときだけ、一瞬音を絞って
//! 切り替える。
//!
//! LFO の位相は再生中は曲の位置から決まり (どこから再生しても、書き出しても同じ)、停止中は自分で進み続ける。

use common::dsp::auto_filter::{Core, Design, FORMANTS, Topology, lfo_value};
use common::dsp::{Biquad, BiquadState, db_to_amp, finite_or_zero, smoothing_coeff};
use common::model::{
    AutoFilterParam, AutoFilterSettings, FilterKind, LfoQuantize, NativeParamId, NativeParams, ScFilterKind,
};

use super::ring::Ring;
use super::{NativeBlock, block_len, sc_sample};

/// 係数を作り直す間隔 (サンプル)。
const CONTROL: usize = 16;
/// 値の動きを均す時定数 (ms)。
const SMOOTH_MS: f32 = 5.0;
/// 滑らかに追う値 (段差がそのまま音の段差になるもの)。
const SMOOTHED: [AutoFilterParam; 12] = [
    AutoFilterParam::Freq,
    AutoFilterParam::DjControl,
    AutoFilterParam::Pitch,
    AutoFilterParam::Res,
    AutoFilterParam::Formant,
    AutoFilterParam::Morph,
    AutoFilterParam::Drive,
    AutoFilterParam::LfoAmt,
    AutoFilterParam::EnvAmt,
    AutoFilterParam::Output,
    AutoFilterParam::Mix,
    AutoFilterParam::ScMix,
];
/// 信号の流れを切り替えるときに、音を絞る (戻す) 時間 (ms)。
const DUCK_MS: f32 = 3.0;
/// 帰還の中の飽和の天井。
const HEADROOM: f32 = 2.0;
/// Hold: アタックが済んだとみなす、頂点に対する割合。
const ATTACK_DONE: f32 = 0.95;

/// 奇関数の飽和 (tanh の有理近似、|x| ≥ 3 で ±1)。
#[inline]
fn saturate(x: f32) -> f32 {
    let x = x.clamp(-3.0, 3.0);
    x * (27.0 + x * x) / (27.0 + 9.0 * x * x)
}

/// 出口の soft clip: ±0.5 までは素通し、そこから ±1 へ漸近する。
#[inline]
fn soft_clip(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.5 { x } else { (0.5 + 0.5 * saturate((a - 0.5) * 2.0)).copysign(x) }
}

/// HQ (2 倍のサンプルレートでの処理) の往復の遅れ (サンプル)。直線位相なので、どの周波数でも同じ — 申告すれば、原音と
/// 混ぜる所 (device の Mix / Parallel / bypass の切り替え) でも打ち消し合わない。
pub const HQ_LATENCY: usize = (2 * HALF_TAPS - 1) / 2;
/// 半帯域 FIR の、中央以外の 0 でない係数の数 (全長は `2·HALF_TAPS − 1`)。
const HALF_TAPS: usize = 32;

/// 半帯域 FIR の係数 (中央の 0.5 を除く 1 つおき)。Kaiser 窓、48 kHz なら 20 kHz まで平坦で、折り返しは約 -80 dB。
fn half_band() -> [f32; HALF_TAPS] {
    const BETA: f64 = 8.0;
    let bessel = |x: f64| (1..32).fold((1.0, 1.0), |(sum, term), k| {
        let term = term * (x / (2.0 * f64::from(k))).powi(2);
        (sum + term, term)
    }).0;
    let center = HALF_TAPS as f64 - 1.0;
    let taps: [f64; HALF_TAPS] = std::array::from_fn(|i| {
        let t = 2.0 * i as f64 - center;
        let window = bessel(BETA * (1.0 - (t / (center + 1.0)).powi(2)).sqrt());
        (std::f64::consts::FRAC_PI_2 * t).sin() / t * window
    });
    // 直流がちょうど 1 になるように (中央が残りの 0.5)。
    let scale = 0.5 / taps.iter().sum::<f64>();
    #[allow(clippy::cast_possible_truncation)]
    taps.map(|v| (v * scale) as f32)
}

/// 直近 [`HALF_TAPS`] サンプル。2 か所に書くので、いつでもひと続きに読める。
#[derive(Clone, Copy)]
struct Recent {
    buf: [f32; 2 * HALF_TAPS],
    at: usize,
}

impl Default for Recent {
    fn default() -> Self {
        Self { buf: [0.0; 2 * HALF_TAPS], at: 0 }
    }
}

impl Recent {
    /// `x` を足し、直近のサンプルを古い順に返す。
    #[inline]
    fn push(&mut self, x: f32) -> &[f32] {
        (self.buf[self.at], self.buf[self.at + HALF_TAPS]) = (x, x);
        self.at = (self.at + 1) % HALF_TAPS;
        &self.buf[self.at..self.at + HALF_TAPS]
    }
}

/// 2 倍のサンプルレートとの行き来。
#[derive(Clone, Copy, Default)]
struct Oversampler {
    up: Recent,
    down: [Recent; 2],
}

impl Oversampler {
    #[inline]
    fn up(&mut self, taps: &[f32; HALF_TAPS], x: f32) -> [f32; 2] {
        let recent = self.up.push(x);
        [2.0 * dot(taps, recent), recent[HALF_TAPS / 2]]
    }

    #[inline]
    fn down(&mut self, taps: &[f32; HALF_TAPS], [first, second]: [f32; 2]) -> f32 {
        dot(taps, self.down[0].push(first)) + 0.5 * self.down[1].push(second)[HALF_TAPS / 2 - 1]
    }

    /// 壊れた値が残っていたら無音に戻す。
    fn settle(&mut self) {
        for recent in [&mut self.up].into_iter().chain(&mut self.down) {
            for v in &mut recent.buf {
                *v = settled(*v);
            }
        }
    }
}

#[inline]
fn dot(a: &[f32; HALF_TAPS], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// 小さすぎる値と壊れた値を 0 に。
fn settled(v: f32) -> f32 {
    if v.is_finite() && v.abs() >= 1e-18 { v } else { 0.0 }
}

/// フィルタ 1 チャンネルの状態 (Comb の遅延だけは [`Ring`])。
#[derive(Clone, Copy, Default)]
struct Channel {
    z: [[f32; 2]; common::dsp::auto_filter::MAX_STAGES],
    ladder: [f32; 4],
    phase: f32,
    held: f32,
    previous: f32,
}

/// 状態変数フィルタ 1 段 (台形則)。`damping` > 0 なら、帯域が大きいほど減衰を増やす。
#[inline]
fn svf(z: &mut [f32; 2], s: &common::dsp::auto_filter::Stage, damping: f32, x: f32) -> f32 {
    let a = 1.0 + s.g * (s.g + s.k);
    let r = z[0] + s.g * (x - z[1]);
    let v1 = if damping > 0.0 {
        // a·v + g·c·v|v| = r を解く。
        2.0 * r / (a + (a * a + 4.0 * s.g * damping * r.abs()).sqrt())
    } else {
        r / a
    };
    let v2 = z[1] + s.g * v1;
    *z = [2.0 * v1 - z[0], 2.0 * v2 - z[1]];
    let hp = x - (s.k + damping * v1.abs()) * v1 - v2;
    s.hp * hp + s.bp * s.k * v1 + s.lp * v2
}

/// 1 次の LP (台形則)。
#[inline]
fn one_pole(z: &mut f32, g: f32, x: f32) -> f32 {
    let v = (x - *z) * g;
    let y = v + *z;
    *z = y + v;
    y
}

/// 転置 Sallen-Key。山を作る帰還の和が飽和する。
#[inline]
fn sallen_key(z: &mut [f32; 2], s: &common::dsp::auto_filter::Stage, x: f32) -> f32 {
    let feedback = 2.0 - s.k;
    let i = 1.0 / (1.0 + s.g);
    let g = s.g * i;
    let u = (x + feedback * (z[0] * i - z[1]) * i) / (1.0 - feedback * g * i);
    let u = HEADROOM * saturate(u / HEADROOM);
    let y1 = one_pole(&mut z[0], g, u);
    let lp = one_pole(&mut z[1], g, y1);
    let bp = y1 - lp;
    s.hp * (u - y1 - bp) + s.bp * s.k * bp + s.lp * lp
}

impl Channel {
    #[inline]
    fn tick(&mut self, d: &Design, ring: &mut Ring, x: f32) -> f32 {
        match d.topology {
            Topology::Cascade { stages, core } => {
                let last = stages - 1;
                let mut x = x;
                for (z, s) in self.z.iter_mut().zip(&d.stages[..last]) {
                    x = svf(z, s, 0.0, x);
                }
                let (z, s) = (&mut self.z[last], &d.stages[last]);
                match core {
                    Core::Linear => svf(z, s, 0.0, x),
                    Core::Damped => svf(z, s, d.distortion, x),
                    Core::SallenKey => sallen_key(z, s, x),
                    Core::Ladder => self.ladder(d, s.g, x),
                }
            }
            Topology::Bank => {
                self.z.iter_mut().zip(&d.stages[..FORMANTS]).map(|(z, s)| svf(z, s, 0.0, x)).sum()
            }
            Topology::Comb => {
                let delayed = ring.peek_frac(d.delay);
                let v = x + d.comb_feedback * delayed;
                ring.push(v);
                (v - d.comb_subtract * delayed) * d.comb_gain
            }
            Topology::Hold => {
                self.phase += d.hold_rate;
                if self.phase >= 1.0 {
                    self.phase = (self.phase - 1.0).min(1.0);
                    // 取り直す瞬間はサンプルの間にある。
                    let late = (self.phase / d.hold_rate).min(1.0);
                    self.held = x + (self.previous - x) * late;
                }
                self.previous = x;
                self.held
            }
        }
    }

    /// 4 段のラダー。
    #[inline]
    fn ladder(&mut self, d: &Design, g: f32, x: f32) -> f32 {
        let i = 1.0 / (1.0 + g);
        let g = g * i;
        let z = &mut self.ladder;
        let g2 = g * g;
        let s = i * (g2 * g * z[0] + g2 * z[1] + g * z[2] + z[3]);
        let u = (x * d.ladder_input_gain() - d.feedback * s) / (1.0 + d.feedback * g2 * g2);
        let u = HEADROOM * saturate(u / HEADROOM);
        let mut y = u;
        let mut out = d.taps[0] * u;
        for (z, tap) in z.iter_mut().zip(&d.taps[1..]) {
            y = one_pole(z, g, y);
            out += tap * y;
        }
        out
    }

    /// 小さすぎる値と壊れた値を捨てる。
    fn settle(&mut self) {
        let states = self.z.iter_mut().flatten().chain(&mut self.ladder).chain([&mut self.held, &mut self.previous, &mut self.phase]);
        for v in states {
            *v = settled(*v);
        }
    }
}

/// サンプルごとに直線で動かす音量。
#[derive(Clone, Copy, Default)]
struct Levels {
    /// 歪みの前と後ろの倍率、歪みを効かせる割合。
    drive: f32,
    undrive: f32,
    driven: f32,
    output: f32,
    mix: f32,
    /// Clip の割合 (0 / 1 の間を滑る)。
    clip: f32,
}

impl Levels {
    fn of(s: &AutoFilterSettings) -> Self {
        let p = s.drive_pct * 0.01;
        let drive = (5.0 * p).exp2();
        Self {
            drive,
            undrive: drive.sqrt().recip(),
            // Drive 0 は完全に線形。
            driven: (p * 10.0).min(1.0),
            output: db_to_amp(s.output_db),
            mix: s.mix_pct * 0.01,
            clip: if s.clip { 1.0 } else { 0.0 },
        }
    }

    fn map2(&self, o: &Self, f: impl Fn(f32, f32) -> f32) -> Self {
        Self {
            drive: f(self.drive, o.drive),
            undrive: f(self.undrive, o.undrive),
            driven: f(self.driven, o.driven),
            output: f(self.output, o.output),
            mix: f(self.mix, o.mix),
            clip: f(self.clip, o.clip),
        }
    }
}

/// 検出 (エンベロープ) の 1 チャンネル。
#[derive(Clone, Copy, Default)]
struct Follower {
    filter: BiquadState,
    level: f32,
    /// Hold: アタックが追いつくまで目標にする頂点。
    peak: f32,
    /// S&H で保っている値。
    held: f32,
}

impl Follower {
    #[inline]
    fn tick(&mut self, x: f32, attack: f32, release: f32, hold: bool) {
        let x = finite_or_zero(x).min(1.0);
        let target = if !hold {
            x
        } else if x >= self.peak {
            self.peak = x;
            x
        } else if self.level < self.peak * ATTACK_DONE {
            self.peak
        } else {
            self.peak = 0.0;
            x
        };
        let c = if target > self.level { attack } else { release };
        self.level = target + (self.level - target) * c;
        if self.level < 1e-7 {
            self.level = 0.0;
        }
    }
}

/// 曲の中の位置 (停止中は自分で進める)。
#[derive(Clone, Copy, Default)]
struct Clock {
    /// 左右の LFO が何周したか。
    cycles: [f64; 2],
    beat: f64,
    playing: bool,
    /// 次の buffer が続きなら、その頭の位置。
    next_sample: u64,
}

pub struct AutoFilterState {
    rings: [Ring; 2],
    channels: [Channel; 2],
    oversamplers: [Oversampler; 2],
    /// 値を一度でも受け取ったか (最初の値へは滑らせずに飛ぶ)。
    primed: bool,
    /// 均した値 (0..=1、[`SMOOTHED`] の並び)。
    smoothed: [f32; SMOOTHED.len()],
    /// 次に係数を作り直すまでのサンプル数。
    left: usize,
    /// 2 倍のサンプルレートで処理するか。遅れが変わるので、作るときに決まる ([`HQ_LATENCY`])。
    hi_quality: bool,
    half_band: [f32; HALF_TAPS],
    /// 均した SC Mix (0..=1)。
    sc_mix: f32,
    design: [Design; 2],
    target: [Design; 2],
    step: [Design; 2],
    levels: Levels,
    levels_target: Levels,
    levels_step: Levels,
    /// 切り替えで絞っている音量と、その向き。
    duck: f32,
    ducking: bool,
    clock: Clock,
    motion: [f32; 2],
    followers: [Follower; 2],
    /// S&H の格子の、いまの升。
    env_step: i64,
    /// 検出フィルタの係数と、それを作った値。
    sc_filter: Option<((ScFilterKind, [u32; 4]), Biquad)>,
    /// いま鳴っている種類。
    kind: FilterKind,
    /// 最後に係数を作った値 (設定、動き、速さ)。
    built: Option<(AutoFilterSettings, [f32; 2], f32)>,
    /// 係数がもう動いていない。
    settled: bool,
}

/// 1 buffer で変わらない、検出の係数。
struct Detector<'a> {
    sidechain: Option<(&'a [f32], &'a [f32])>,
    gain: f32,
    filter: Option<Biquad>,
    mono: bool,
    hold: bool,
    attack: f32,
    release: f32,
}

impl AutoFilterState {
    /// **off-RT 専用** — ここでだけ確保する。
    #[must_use]
    pub fn new(sample_rate: f32, hi_quality: bool) -> Self {
        // Comb の一番低い 20 Hz の周期を、2 倍の速さで。
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let capacity = (sample_rate.max(1.0) * 2.0 / 20.0) as usize + 8;
        let design = Design::new(&AutoFilterSettings::default(), 0.0, sample_rate.max(1.0));
        Self {
            rings: [Ring::new(capacity), Ring::new(capacity)],
            channels: Default::default(),
            oversamplers: Default::default(),
            primed: false,
            smoothed: [0.0; SMOOTHED.len()],
            left: 0,
            hi_quality,
            half_band: half_band(),
            sc_mix: 0.0,
            design: [design; 2],
            target: [design; 2],
            step: [design; 2],
            levels: Levels::default(),
            levels_target: Levels::default(),
            levels_step: Levels::default(),
            duck: 1.0,
            ducking: false,
            clock: Clock::default(),
            motion: [0.0; 2],
            followers: Default::default(),
            env_step: i64::MIN,
            sc_filter: None,
            kind: FilterKind::LowPass,
            built: None,
            settled: false,
        }
    }

    /// 状態を引き継げる相手か (= サンプルレートと処理の速さが同じ)。
    #[must_use]
    pub fn capacity_key(&self) -> (usize, bool) {
        (self.rings[0].capacity(), self.hi_quality)
    }

    /// 無音に戻す (確保しない。RT で呼ばれる)。
    pub fn reset(&mut self) {
        self.clear_filter();
        self.primed = false;
        self.built = None;
        self.settled = false;
        self.left = 0;
        self.duck = 1.0;
        self.ducking = false;
        self.clock = Clock::default();
        self.motion = [0.0; 2];
        self.followers = Default::default();
        self.env_step = i64::MIN;
    }

    fn clear_filter(&mut self) {
        self.rings.iter_mut().for_each(Ring::reset);
        self.channels = Default::default();
        self.oversamplers = Default::default();
    }

    /// 1 buffer を処理し、左右のカットオフの動き (±1 で全幅) を返す。
    pub(super) fn process(&mut self, s: &AutoFilterSettings, b: NativeBlock<'_>) -> [f32; 2] {
        let NativeBlock { l, r, n, sample_rate, bpm, sidechain, mut listen_out, at } = b;
        let n = block_len(l, r, n);
        if n == 0 || sample_rate <= 0.0 {
            return self.motion;
        }
        let bpm = f64::from(bpm.max(1.0));
        self.locate(s, &at, sample_rate, bpm);
        let detector = self.detector(s, sidechain, sample_rate);
        let duck_step = 1.0 / (DUCK_MS * 0.001 * sample_rate);
        let mut i = 0;
        while i < n {
            if self.left == 0 {
                let main = at.main.and_then(|m| m.get(i)).copied();
                self.control(s, main, sample_rate, bpm, at.seed);
                self.left = CONTROL;
            }
            let end = (i + self.left).min(n);
            self.left -= end - i;
            for i in i..end {
                let x = [finite_or_zero(l[i]), finite_or_zero(r[i])];
                let heard = self.detect(&detector, x, i);
                if let Some((ll, lr)) = listen_out.as_mut()
                    && i < ll.len().min(lr.len())
                {
                    (ll[i], lr[i]) = (heard[0], heard[1]);
                }
                self.duck = (self.duck + if self.ducking { -duck_step } else { duck_step }).clamp(0.0, 1.0);
                let y = if self.hi_quality { self.tick_doubled(x) } else { self.tick(x) };
                (l[i], r[i]) = (y[0], y[1]);
            }
            i = end;
        }
        self.channels.iter_mut().for_each(Channel::settle);
        if self.hi_quality {
            self.oversamplers.iter_mut().for_each(Oversampler::settle);
        }
        self.clock.next_sample = at.first_sample + n as u64;
        self.motion
    }

    #[inline]
    fn tick(&mut self, x: [f32; 2]) -> [f32; 2] {
        if !self.settled {
            self.levels = self.levels.map2(&self.levels_step, |a, d| a + d);
            for (design, step) in self.design.iter_mut().zip(&self.step) {
                design.add(step);
            }
        }
        let v = self.levels;
        std::array::from_fn(|c| {
            let x = x[c];
            let pushed = x * v.drive;
            let (design, ring) = (&self.design[c], &mut self.rings[c]);
            // 帰還の中で歪む回路へは押し込んだまま入れ、出口で戻す。
            let y = if matches!(design.topology, Topology::Cascade { core: Core::SallenKey | Core::Ladder, .. }) {
                self.channels[c].tick(design, ring, pushed) * v.undrive
            } else {
                self.channels[c].tick(design, ring, x + (saturate(pushed) * v.undrive - x) * v.driven)
            };
            let y = if v.clip > 0.0 { y + (soft_clip(y) - y) * v.clip } else { y };
            // 切り替えで絞るのは、混ぜる前のフィルタの音だけ。
            let y = y * v.output * self.duck;
            x + (y - x) * v.mix
        })
    }

    #[inline]
    fn tick_doubled(&mut self, x: [f32; 2]) -> [f32; 2] {
        let up: [[f32; 2]; 2] = std::array::from_fn(|c| self.oversamplers[c].up(&self.half_band, x[c]));
        let first = self.tick([up[0][0], up[1][0]]);
        let second = self.tick([up[0][1], up[1][1]]);
        std::array::from_fn(|c| self.oversamplers[c].down(&self.half_band, [first[c], second[c]]))
    }

    /// 曲の位置を buffer の頭に合わせる。
    fn locate(&mut self, s: &AutoFilterSettings, at: &super::BlockAt<'_>, sample_rate: f32, bpm: f64) {
        let jumped = at.playing && (!self.clock.playing || at.first_sample != self.clock.next_sample);
        self.clock.playing = at.playing;
        if !at.playing {
            return;
        }
        // 次に係数を作る所の位置。
        let ahead = self.left as f64 / f64::from(sample_rate);
        self.clock.beat = at.beat + ahead * bpm / 60.0;
        if jumped {
            self.env_step = i64::MIN;
            // 拍に合わせない速さは、動かしても位相が飛ばないように足していく。起点だけを曲の位置で決める。
            let cycle = (at.secs + ahead) * s.lfo_free_hz();
            self.clock.cycles = [cycle, cycle * spin(s)];
        }
    }

    fn detector<'a>(&mut self, s: &AutoFilterSettings, sidechain: Option<(&'a [f32], &'a [f32])>, sample_rate: f32) -> Detector<'a> {
        let filter = s.sc_filter.then(|| {
            let key = (s.sc_kind, [s.sc_freq_hz, s.sc_q, s.sc_filter_gain_db, sample_rate].map(f32::to_bits));
            match self.sc_filter {
                Some((built, filter)) if built == key => filter,
                _ => self.sc_filter.insert((key, common::dsp::auto_filter::sidechain_filter(s, sample_rate))).1,
            }
        });
        Detector {
            sidechain,
            gain: db_to_amp(s.sc_gain_db),
            filter,
            mono: s.sc_mono,
            hold: s.env_hold,
            attack: smoothing_coeff(s.env_attack_ms, sample_rate),
            release: smoothing_coeff(s.env_release_ms, sample_rate),
        }
    }

    /// エンベロープを 1 サンプル進め、検出に使った音を返す。
    #[inline]
    fn detect(&mut self, d: &Detector<'_>, own: [f32; 2], i: usize) -> [f32; 2] {
        let mut x = own;
        if let Some(sc) = d.sidechain {
            let sc = sc_sample(sc, i);
            for (x, sc) in x.iter_mut().zip([sc.0, sc.1]) {
                *x += (finite_or_zero(sc) * d.gain - *x) * self.sc_mix;
            }
        }
        if let Some(c) = &d.filter {
            for (x, f) in x.iter_mut().zip(&mut self.followers) {
                *x = f.filter.process(c, *x);
            }
        }
        let mut level = x.map(f32::abs);
        if d.mono {
            level = [level[0].max(level[1]); 2];
        }
        for (f, level) in self.followers.iter_mut().zip(level) {
            f.tick(level, d.attack, d.release, d.hold);
        }
        x
    }

    /// [`CONTROL`] サンプルごとに: 値を均し、LFO とエンベロープを進め、次の区切りまでの係数の傾きを決める。
    fn control(&mut self, s: &AutoFilterSettings, main: Option<f32>, sample_rate: f32, bpm: f64, seed: u64) {
        let mut wanted = NativeParams::AutoFilter(*s);
        if let Some(v) = main {
            wanted.set(NativeParamId::AutoFilter(s.kind.main_param()), v);
        }
        let s = self.smooth(&wanted, sample_rate);
        self.sc_mix = s.sc_mix_pct * 0.01;
        self.motion = self.advance_motion(&s, sample_rate, bpm, seed);

        let rate = if self.hi_quality { sample_rate * 2.0 } else { sample_rate };
        // 値が前の区切りと同じなら、係数はもう着いている。
        let key = (s, self.motion, rate);
        if self.built == Some(key) && !self.ducking {
            (self.design, self.levels) = (self.target, self.levels_target);
            self.settled = true;
            return;
        }
        (self.built, self.settled) = (Some(key), false);
        let next: [Design; 2] = self.motion.map(|m| Design::new(&s, m, rate));
        let levels = Levels::of(&s);
        let same_path = next[0].topology == self.target[0].topology && s.kind == self.kind;
        let switch = !self.primed || (!same_path && self.duck <= 0.0);
        self.ducking = !same_path && !switch;
        if switch {
            self.primed = true;
            self.kind = s.kind;
            self.clear_filter();
            (self.target, self.levels_target) = (next, levels);
        }
        // 着いているはずの値から始める (足し算の誤差を溜めない)。
        (self.design, self.levels) = (self.target, self.levels_target);
        if !self.ducking {
            (self.target, self.levels_target) = (next, levels);
        }
        let ticks = if self.hi_quality { 2 * CONTROL } else { CONTROL };
        self.step = std::array::from_fn(|c| self.design[c].step_to(&self.target[c], ticks));
        let by = 1.0 / ticks as f32;
        self.levels_step = self.levels.map2(&self.levels_target, |a, b| (b - a) * by);
    }

    /// 均した値で置き換えた設定。
    fn smooth(&mut self, wanted: &NativeParams, sample_rate: f32) -> AutoFilterSettings {
        let keep = smoothing_coeff(SMOOTH_MS, sample_rate).powi(CONTROL as i32);
        let mut out = *wanted;
        for (value, p) in self.smoothed.iter_mut().zip(SMOOTHED) {
            let id = NativeParamId::AutoFilter(p);
            let plain = wanted.get(id).unwrap_or(0.0);
            #[allow(clippy::cast_possible_truncation)]
            let to = p.range().to_norm(f64::from(plain)) as f32;
            let next = to + (*value - to) * keep;
            if !self.primed || (next - to).abs() < 1e-5 {
                *value = to;
                continue;
            }
            *value = next;
            #[allow(clippy::cast_possible_truncation)]
            out.set(id, p.range().from_norm(f64::from(next)) as f32);
        }
        match out {
            NativeParams::AutoFilter(s) => s,
            _ => AutoFilterSettings::default(),
        }
    }

    /// LFO とエンベロープを 1 区切り進め、左右のカットオフの動きを返す。
    fn advance_motion(&mut self, s: &AutoFilterSettings, sample_rate: f32, bpm: f64, seed: u64) -> [f32; 2] {
        let secs = CONTROL as f64 / f64::from(sample_rate);
        let beats_per_sec = bpm / 60.0;
        let synced = s.lfo_beats();
        let hz = synced.map_or_else(|| s.lfo_free_hz(), |beats| beats_per_sec / beats);
        let clock = &mut self.clock;
        if let Some(beats) = synced.filter(|_| clock.playing) {
            clock.cycles = [clock.beat / beats, clock.beat / beats * spin(s)];
        }
        let lfo = lfo_pair(s, clock, hz / beats_per_sec, synced.is_some(), seed);
        let beat = clock.beat;
        clock.cycles[0] += hz * secs;
        clock.cycles[1] += hz * secs * spin(s);
        clock.beat += beats_per_sec * secs;

        let grid = (beat / s.env_sh_rate.beats()).floor() as i64;
        let latch = !s.env_sh || grid != self.env_step;
        self.env_step = grid;
        let (lfo_amt, env_amt) = (s.lfo_amt_pct * 0.01, s.env_amt_pct * 0.01);
        std::array::from_fn(|c| {
            let f = &mut self.followers[c];
            if latch {
                f.held = f.level;
            }
            lfo[c] * lfo_amt + f.held * env_amt
        })
    }
}

/// 右の LFO の速さの倍率。
fn spin(s: &AutoFilterSettings) -> f64 {
    if s.lfo_spins() { 1.0 + f64::from(s.lfo_spin_pct) * 0.01 } else { 1.0 }
}

/// 左右の LFO の値。`cycles_per_beat` = 1 拍で進む周の数。
fn lfo_pair(s: &AutoFilterSettings, clock: &Clock, cycles_per_beat: f64, synced: bool, seed: u64) -> [f32; 2] {
    let turn = |deg: f32| f64::from(deg) / 360.0;
    let offset = if synced { turn(s.lfo_offset_deg) } else { 0.0 };
    let apart = if s.lfo_spins() { 0.0 } else { turn(s.lfo_phase_deg) };
    let rates = [1.0, spin(s)];
    std::array::from_fn(|c| {
        let cycle = clock.cycles[c] + offset + if c == 1 { apart } else { 0.0 };
        let cycle = match s.lfo_quantize {
            LfoQuantize::None => cycle,
            // 段の真ん中の値 (頭で取ると、2 段の Sine が両方 0 になる)。
            LfoQuantize::Steps => {
                let steps = f64::from(s.lfo_steps.round().max(2.0));
                ((cycle * steps).floor() + 0.5) / steps
            }
            // 拍の格子の頭にいたときの位相。
            LfoQuantize::SampleHold => {
                let since = clock.beat.rem_euclid(s.lfo_sh_rate.beats());
                cycle - since * cycles_per_beat * rates[c]
            }
        };
        lfo_value(s, cycle, seed)
    })
}

#[cfg(test)]
mod tests;
