//! ボイスごとのフィルター (8 ボイス同時)。
//!
//! 2 次の状態変数フィルター (台形積分、A. Simper "Solving the continuous SVF equations using trapezoidal integration")
//! を 1 段 (12 dB/oct) か 2 段 (24 dB/oct) 重ねる。係数を毎サンプル動かしても暴れない形なので、Cutoff をエンベロープや
//! 変調で速く動かせる。

use common::fm4::{CUTOFF_MIN_HZ, CUTOFF_OCTAVES};

use super::simd::{F8, LANES, approach, exp2, sin_turns};

/// 種類と傾き (全ボイス共通)。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Mode {
    /// [`common::fm4::FILTER_TYPES`] の添字。
    pub kind: usize,
    pub steep: bool,
}

impl Mode {
    pub fn is_on(self) -> bool {
        self.kind != 0
    }

    /// `入力 / 帯域 / 低域` をどう混ぜるか。
    fn mix(self) -> [f32; 3] {
        [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, -1.0, -1.0], [0.0, 1.0, 0.0], [1.0, -1.0, 0.0]][self.kind]
    }

    /// Resonance (0..=100) → 減衰の強さ `1/Q`。0 は山の無い特性 (Butterworth)、100 は Q = 12 (12 dB/oct で約 +22 dB)。
    pub fn damping(self, reso: f32) -> f32 {
        const SHARPEST: f32 = 1.0 / 12.0;
        let flat = if self.steep { FLAT_24[1] } else { std::f32::consts::SQRT_2 };
        flat * (SHARPEST / flat).powf(reso * 0.01)
    }
}

/// 24 dB/oct を平らにする 2 段の `1/Q` (1 段目は固定、2 段目を Resonance が鋭くする)。
const FLAT_24: [f32; 2] = [1.847_759, 0.765_367];

/// 刻みの間は直線で `end` へ動く値。
#[derive(Clone, Copy, Default)]
struct Ramp {
    now: [f32; LANES],
    inc: [f32; LANES],
    end: [f32; LANES],
}

impl Ramp {
    fn head_for(&mut self, to: F8, step: F8) {
        let from = F8::load(&self.end);
        from.store(&mut self.now);
        to.store(&mut self.end);
        to.sub(from).mul(step).store(&mut self.inc);
    }

    fn jump(&mut self, lane: usize, to: f32) {
        (self.now[lane], self.inc[lane], self.end[lane]) = (to, 0.0, to);
    }
}

/// レーンごとの目標。`cutoff` / `depth` は Cutoff の目盛 (0..=100)。
#[derive(Clone, Copy, Default)]
pub struct Target {
    pub cutoff: [f32; LANES],
    /// エンベロープが 1 のときに足す量。
    pub depth: [f32; LANES],
    pub damping: [f32; LANES],
}

#[derive(Clone, Copy, Default)]
pub struct Filter {
    pub target: Target,
    /// `target` を追う平滑化した値。
    cutoff: [f32; LANES],
    depth: [f32; LANES],
    /// 折れ点の高さ `tan(π f / rate)`。
    g: Ramp,
    k: Ramp,
    /// 段ごとの 2 つの積分器。
    state: [[[f32; LANES]; 2]; 2],
}

impl Filter {
    pub fn clear(&mut self, lane: usize) {
        for a in [
            &mut self.target.cutoff,
            &mut self.target.depth,
            &mut self.target.damping,
            &mut self.cutoff,
            &mut self.depth,
        ] {
            a[lane] = 0.0;
        }
        self.g.jump(lane, 0.0);
        self.k.jump(lane, 0.0);
        self.silence(lane);
    }

    /// 残響だけを捨てる。
    pub fn silence(&mut self, lane: usize) {
        for a in self.state.iter_mut().flatten() {
            a[lane] = 0.0;
        }
    }

    /// 残っている響きの大きさ。
    pub fn ringing(&self, lane: usize) -> f32 {
        self.state.iter().flatten().map(|a| a[lane].abs()).fold(0.0, f32::max)
    }

    fn coefficient(&self, env: &[f32; LANES], hz_per_rate: f32) -> F8 {
        let at = F8::load(env).mul_add(F8::load(&self.depth), F8::load(&self.cutoff));
        let at = at.max(F8::splat(0.0)).min(F8::splat(100.0));
        let octaves = at.mul(F8::splat(CUTOFF_OCTAVES * 0.01));
        // 半周期を 1 とした位相の半分。tan = sin / cos。
        let half = exp2(octaves).mul(F8::splat(CUTOFF_MIN_HZ * hz_per_rate)).min(F8::splat(0.45)).mul(F8::splat(0.5));
        let one = F8::splat(1.0);
        sin_turns(half, one).div(sin_turns(half.add(F8::splat(0.25)), one))
    }

    /// 平滑化を飛ばして目標の値にする (聞こえない間に限る)。
    pub fn snap(&mut self, lane: usize, env: &[f32; LANES], hz_per_rate: f32) {
        self.cutoff[lane] = self.target.cutoff[lane];
        self.depth[lane] = self.target.depth[lane];
        let mut g = [0.0; LANES];
        self.coefficient(env, hz_per_rate).store(&mut g);
        self.g.jump(lane, g[lane]);
        self.k.jump(lane, self.target.damping[lane]);
    }

    /// 1 刻み進める。`step` = 1 / 刻みの内部サンプル数、`hz_per_rate` = 1 / 内部の sample rate。
    pub fn advance(&mut self, env: &[f32; LANES], smooth: f32, step: f32, hz_per_rate: f32) {
        let (smooth, step) = (F8::splat(smooth), F8::splat(step));
        let approach = |from: &[f32; LANES], to: &[f32; LANES]| approach(F8::load(from), F8::load(to), smooth);
        approach(&self.cutoff, &self.target.cutoff).store(&mut self.cutoff);
        approach(&self.depth, &self.target.depth).store(&mut self.depth);
        let g = self.coefficient(env, hz_per_rate);
        self.g.head_for(g, step);
        let k = approach(&self.k.end, &self.target.damping);
        self.k.head_for(k, step);
    }

    /// `input` に掛けて `acc` に足す。
    pub fn render(&mut self, mode: Mode, input: &[F8], acc: &mut [F8]) {
        if mode.steep { self.run::<true>(mode, input, acc) } else { self.run::<false>(mode, input, acc) }
    }

    #[inline(never)]
    fn run<const STEEP: bool>(&mut self, mode: Mode, input: &[F8], acc: &mut [F8]) {
        let mix = mode.mix().map(F8::splat);
        let one = F8::splat(1.0);
        let mut g = F8::load(&self.g.now);
        let mut k = F8::load(&self.k.now);
        let (g_inc, k_inc) = (F8::load(&self.g.inc), F8::load(&self.k.inc));
        let [mut first, mut second] = self.state.map(|s| s.map(|a| F8::load(&a)));
        for (x, o) in input.iter().zip(acc) {
            g = g.add(g_inc);
            k = k.add(k_inc);
            let stage = |x: F8, k: F8, s: &mut [F8; 2]| {
                let a1 = one.div(g.mul_add(g.add(k), one));
                let a2 = g.mul(a1);
                let v3 = x.sub(s[1]);
                let band = a1.mul_add(s[0], a2.mul(v3));
                let low = g.mul_add(band, s[1]);
                *s = [band.add(band).sub(s[0]), low.add(low).sub(s[1])];
                x.mul_add(mix[0], band.mul(k).mul_add(mix[1], low.mul(mix[2])))
            };
            let x = if STEEP { stage(*x, F8::splat(FLAT_24[0]), &mut first) } else { *x };
            *o = o.add(stage(x, k, &mut second));
        }
        g.store(&mut self.g.now);
        k.store(&mut self.k.now);
        for (z, a) in first.into_iter().chain(second).zip(self.state.iter_mut().flatten()) {
            // 非正規化数は 1 演算が桁違いに遅い。
            z.replace_where_small(z, 1e-20, F8::splat(0.0)).store(a);
        }
    }
}
