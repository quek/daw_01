//! 1 つの鍵: 2〜3 本の弦 (倍音ごとの振動子)、その根元の駒、ハンマー。
//!
//! - 弦は倍音 1 本ずつの減衰する回転 (`re` = 変位、`im` = 速度 / ω)。倍音 8 本を 1 命令で進める。
//! - 1 つの鍵の弦は駒でつながっている: 倍音ごとに、弦の動きの和だけが駒を動かして響板へ逃げる。揃って動く成分は
//!   早く消え、互いに打ち消し合う成分は長く残る (二段階の減衰。Weinreich 1977)。
//! - ハンマーは非線形のばね `F = K ξ^p` で、弦と触れている数 ms だけ 1 サンプルずつ解く。強く打つほどばねが硬くなり、
//!   高い倍音が増える。弦から返ってくる波がハンマーを押し返すのもここで起きる。

use super::keys::KeySpec;
use crate::builtin::simd::{F8, LANES, Lane, ZERO, drop_dust};

/// 1 本の弦の倍音数の上限。
const PARTIALS: usize = 128;
const GROUPS: usize = PARTIALS / LANES;
/// 1 つの鍵の弦の数の上限。弦が 1 本の鍵は、2 本目を横揺れ (駒をほとんど動かさず、長く残る) に使う。
const STRINGS: usize = 3;
/// 1 回に描く長さの上限 [frame]。
pub const BLOCK: usize = 32;
/// ここまでの高さの倍音を持つ [Hz]。
const TOP_HZ: f32 = 15_000.0;
/// ハンマーが弦に触れていられる長さの上限 [秒]。
const CONTACT_SECS: f32 = 0.015;
/// フェルトが弦に触れる幅 [m] (これより短い波は打ち消し合う)。
const FELT_WIDTH: f32 = 0.008;
/// 弦ごとの打たれ方の差 (フェルトの面は平らではない)。
const EVENNESS: [f32; STRINGS] = [1.0, 0.82, 0.93];
/// 弦ごとの調律のずれ (`Unison` に掛ける)。和は 0。
const SPREAD: [f32; STRINGS] = [-0.58, 0.14, 0.44];

/// 倍音 8 本ぶん。
#[derive(Clone, Copy)]
struct Partials {
    re: [Lane; STRINGS],
    im: [Lane; STRINGS],
    /// 1 サンプルの回転 (減衰込み)。
    cos: [Lane; STRINGS],
    sin: [Lane; STRINGS],
    /// 1 サンプルに駒へ逃げる割合。
    leak: Lane,
    /// 変位 → 駒を押す力。
    force: Lane,
    /// 打つ場所での形。
    shape: Lane,
    /// ハンマーの力 → 速度 / ω の増え方。
    push: Lane,
}

const NO_PARTIALS: Partials = Partials {
    re: [ZERO; STRINGS],
    im: [ZERO; STRINGS],
    cos: [ZERO; STRINGS],
    sin: [ZERO; STRINGS],
    leak: ZERO,
    force: ZERO,
    shape: ZERO,
    push: ZERO,
};

#[derive(Clone, Copy)]
struct Hammer {
    /// 残りの接触の上限 [frame]。0 = 離れた。
    left: u32,
    position: f32,
    velocity: f32,
    mass: f32,
    k: f32,
    p: f32,
    /// 弦の受けやすさ: 1 サンプルの力が、同じサンプルの終わりに打点を動かす量。
    give: f32,
}

const NO_HAMMER: Hammer = Hammer { left: 0, position: 0.0, velocity: 0.0, mass: 1.0, k: 0.0, p: 2.0, give: 0.0 };

/// 打ち方 (つまみを通した後の値)。
#[derive(Clone, Copy, Debug)]
pub struct Strike {
    /// ハンマーの速さ [m/s]。
    pub speed: f32,
    /// フェルトの硬さの倍率。
    pub hardness: f32,
    /// 減衰の速さの倍率。
    pub damping: f32,
    /// 弦どうしのずれ [cent]。
    pub unison: f32,
    /// 高さの倍率。
    pub tune: f32,
}

pub struct KeyStrings {
    partials: [Partials; GROUPS],
    /// 音の残っている組 (前から)。高い倍音は早く消えるので、後ろから減る。
    active: usize,
    strings: usize,
    /// 駒を動かす割合 (弦ごと。無い弦は 0 で、駒を動かさず、駒からも動かされない)。
    weight: [f32; STRINGS],
    /// ハンマーに打たれる割合 (弦ごと) と、ハンマーが感じる変位への寄与 (和の重み)。
    hit: [f32; STRINGS],
    feel: [f32; STRINGS],
    hammer: Hammer,
    dt: f32,
}

/// 鍵と倍音から決まる、-1..1 の決まったばらつき (実物の駒と響板のむら)。
fn wobble(key: u8, n: usize) -> f32 {
    let mut h = u32::from(key).wrapping_mul(0x9E37_79B9) ^ (n as u32).wrapping_mul(0x85EB_CA6B);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 13;
    (h & 0xFFFF) as f32 / 32_768.0 - 1.0
}

/// 弦 1 本の、1 つの倍音。
pub struct Partial {
    /// 高さ [Hz] (弦の硬さで、高い倍音ほど上へずれる)。
    pub hz: f32,
    /// 弦そのものの減衰 [1/s] ([`bridge_loss`] を除く)。
    pub loss: f32,
    /// 変位 → 駒を押す力。
    pub force: f32,
}

/// `n` 番目 (1 から) の倍音。`tune` / `damping` = 高さと、減衰の速さの倍率。
pub fn partial(spec: &KeySpec, n: usize, tune: f32, damping: f32) -> Partial {
    let x = n as f32;
    let k = x * std::f32::consts::PI / spec.length;
    Partial {
        hz: spec.hz * x * ((1.0 + spec.inharmonicity * x * x) / (1.0 + spec.inharmonicity)).sqrt() * tune,
        loss: (0.35 * spec.sigma0 + spec.sigma1 * k * k) * damping,
        force: spec.tension * k * if n % 2 == 1 { 1.0 } else { -1.0 },
    }
}

/// 弦 1 本の振動が、駒を通って逃げる速さ [1/s]。揃って動く弦では本数倍になる。
pub fn bridge_loss(spec: &KeySpec, damping: f32) -> f32 {
    2.4 * spec.sigma0 * damping / spec.strings as f32
}

impl KeyStrings {
    pub fn new() -> Self {
        let none = [0.0; STRINGS];
        Self { partials: [NO_PARTIALS; GROUPS], active: 0, strings: 0, weight: none, hit: none, feel: none, hammer: NO_HAMMER, dt: 1.0 }
    }

    /// 弦を止める。
    pub fn silence(&mut self) {
        for g in &mut self.partials {
            (g.re, g.im) = ([ZERO; STRINGS], [ZERO; STRINGS]);
        }
        self.active = 0;
        self.hammer = NO_HAMMER;
    }

    /// 打つ。弦がまだ動いていれば、その動きの上から打つ。
    pub fn strike(&mut self, key: u8, spec: &KeySpec, s: &Strike, sample_rate: f32) {
        use std::f32::consts::{PI, TAU};
        let dt = 1.0 / sample_rate;
        self.dt = dt;
        let single = spec.strings == 1;
        let [a, b, c] = EVENNESS;
        (self.strings, self.weight, self.hit) = match spec.strings {
            1 => (2, [1.0, 0.25, 0.0], [1.0, 0.35, 0.0]),
            2 => (2, [1.0, 1.0, 0.0], [a, b, 0.0]),
            _ => (3, [1.0; STRINGS], [a, b, c]),
        };
        let total: f32 = self.hit.iter().map(|h| h * h).sum();
        self.feel = self.hit.map(|h| h / total);
        let top = TOP_HZ.min(sample_rate * 0.45);
        let shared = bridge_loss(spec, s.damping);
        let mut give = 0.0;
        let mut used = 0;
        for i in 0..PARTIALS {
            let Partial { hz, loss, force } = partial(spec, i + 1, s.tune, s.damping);
            if hz >= top {
                break;
            }
            let (g, lane) = (&mut self.partials[i / LANES], i % LANES);
            if lane == 0 {
                // 揺れだけを残して作り直す (使わない席は回転が 0 なので、残った揺れも次のサンプルで消える)。
                *g = Partials { re: g.re, im: g.im, ..NO_PARTIALS };
                used += 1;
            }
            let n = (i + 1) as f32;
            let magnitude = (-loss * dt).exp();
            let mut last_sin = 0.0;
            for j in 0..self.strings {
                let cents = if single { 0.4 * j as f32 } else { SPREAD[j] * s.unison };
                let angle = TAU * hz * (cents / 1200.0).exp2() * dt;
                let (sin, cos) = angle.sin_cos();
                (g.cos[j][lane], g.sin[j][lane]) = (cos * magnitude, sin * magnitude);
                last_sin = sin;
            }
            let half_width = n * PI * FELT_WIDTH / (2.0 * spec.length);
            let shape = (n * PI * spec.strike).sin() * half_width.sin() / half_width;
            let push = dt * shape / (0.5 * spec.mass * TAU * hz);
            g.leak[lane] = shared * dt * (1.0 + 0.45 * wobble(key, i));
            (g.force[lane], g.shape[lane], g.push[lane]) = (force, shape, push);
            give += shape * push * last_sin;
        }
        self.active = used;
        for g in &mut self.partials[used..] {
            *g = NO_PARTIALS;
        }
        self.hammer = Hammer {
            left: (CONTACT_SECS * sample_rate) as u32,
            position: self.struck_point(),
            velocity: s.speed,
            mass: spec.hammer_mass,
            k: spec.felt_k * s.hardness,
            p: spec.felt_p,
            give: give + dt * dt / spec.hammer_mass,
        };
    }

    /// 打点の変位 (主に打たれる弦の平均)。
    fn struck_point(&self) -> f32 {
        let mut y = F8::splat(0.0);
        for g in &self.partials[..self.active] {
            let shape = F8::load(&g.shape);
            for (re, feel) in g.re.iter().zip(self.feel).take(self.strings) {
                y = F8::load(re).mul_add(shape.mul(F8::splat(feel)), y);
            }
        }
        y.sum()
    }

    /// 以後の減衰に `extra` [1/s] を足す (ダンパー・奪うときの消音)。
    pub fn damp(&mut self, extra: f32) {
        let k = F8::splat((-extra * self.dt).exp());
        for g in &mut self.partials[..self.active] {
            for v in g.cos.iter_mut().chain(&mut g.sin) {
                F8::load(v).mul(k).store(v);
            }
        }
    }

    /// 駒を押す力を `out` に足す。
    pub fn render(&mut self, out: &mut [f32]) {
        let mut from = 0;
        while from < out.len() && self.hammer.left > 0 {
            out[from] += self.contact_step();
            from += 1;
        }
        let rest = &mut out[from..];
        if !rest.is_empty() {
            match self.strings {
                2 => self.ring::<2>(rest),
                _ => self.ring::<3>(rest),
            }
        }
    }

    /// 倍音 8 本を 1 サンプル進め、駒の動き (弦の重みつきの和) を返す。
    #[inline(always)]
    fn advance<const S: usize>(re: &mut [F8; S], im: &mut [F8; S], cos: &[F8; S], sin: &[F8; S], leak: &[F8; S], w: &[F8; S]) -> F8 {
        let (mut sum_re, mut sum_im) = (F8::splat(0.0), F8::splat(0.0));
        for j in 0..S {
            let (r, i) = (re[j], im[j]);
            re[j] = r.mul_add(cos[j], i.mul(sin[j]));
            im[j] = i.mul(cos[j]).sub(r.mul(sin[j]));
            sum_re = re[j].mul_add(w[j], sum_re);
            sum_im = im[j].mul_add(w[j], sum_im);
        }
        for j in 0..S {
            re[j] = re[j].sub(leak[j].mul(sum_re));
            im[j] = im[j].sub(leak[j].mul(sum_im));
        }
        sum_re
    }

    /// ハンマーが離れた後。
    fn ring<const S: usize>(&mut self, out: &mut [f32]) {
        let mut acc = [F8::splat(0.0); BLOCK];
        let n = out.len().min(BLOCK);
        let w: [F8; S] = std::array::from_fn(|j| F8::splat(self.weight[j]));
        for g in &mut self.partials[..self.active] {
            let mut re: [F8; S] = std::array::from_fn(|j| F8::load(&g.re[j]));
            let mut im: [F8; S] = std::array::from_fn(|j| F8::load(&g.im[j]));
            let cos: [F8; S] = std::array::from_fn(|j| F8::load(&g.cos[j]));
            let sin: [F8; S] = std::array::from_fn(|j| F8::load(&g.sin[j]));
            let leak: [F8; S] = std::array::from_fn(|j| F8::load(&g.leak).mul(w[j]));
            let force = F8::load(&g.force);
            for a in &mut acc[..n] {
                let bridge = Self::advance(&mut re, &mut im, &cos, &sin, &leak, &w);
                *a = bridge.mul_add(force, *a);
            }
            for j in 0..S {
                re[j].store(&mut g.re[j]);
                im[j].store(&mut g.im[j]);
            }
        }
        for (o, a) in out.iter_mut().zip(acc) {
            *o += a.sum();
        }
    }

    /// ハンマーが触れている 1 サンプルの、駒を押す力。
    fn contact_step(&mut self) -> f32 {
        let w: [F8; STRINGS] = self.weight.map(F8::splat);
        let mut bridge = F8::splat(0.0);
        for g in &mut self.partials[..self.active] {
            let mut re: [F8; STRINGS] = std::array::from_fn(|j| F8::load(&g.re[j]));
            let mut im: [F8; STRINGS] = std::array::from_fn(|j| F8::load(&g.im[j]));
            let cos: [F8; STRINGS] = std::array::from_fn(|j| F8::load(&g.cos[j]));
            let sin: [F8; STRINGS] = std::array::from_fn(|j| F8::load(&g.sin[j]));
            let leak: [F8; STRINGS] = std::array::from_fn(|j| F8::load(&g.leak).mul(w[j]));
            let sum = Self::advance(&mut re, &mut im, &cos, &sin, &leak, &w);
            bridge = sum.mul_add(F8::load(&g.force), bridge);
            for j in 0..STRINGS {
                re[j].store(&mut g.re[j]);
                im[j].store(&mut g.im[j]);
            }
        }
        let string = self.struck_point();
        let h = &mut self.hammer;
        let reach = h.position + h.velocity * self.dt;
        let force = felt_force(reach - string, h);
        h.velocity -= force * self.dt / h.mass;
        h.position += h.velocity * self.dt;
        h.left -= 1;
        // 戻り始めて、弦から十分離れた。
        if h.velocity < 0.0 && string - h.position > 5e-4 {
            h.left = 0;
        }
        if force > 0.0 {
            for g in &mut self.partials[..self.active] {
                let push = F8::load(&g.push).mul(F8::splat(force));
                for j in 0..self.strings {
                    let p = push.mul(F8::splat(self.hit[j]));
                    p.mul_add(F8::load(&g.sin[j]), F8::load(&g.re[j])).store(&mut g.re[j]);
                    p.mul_add(F8::load(&g.cos[j]), F8::load(&g.im[j])).store(&mut g.im[j]);
                }
            }
        }
        bridge.sum()
    }

    /// 消えた倍音の組を外し、残りの大きさ (駒を押す力の上限) を返す。`floor` より小さい組は消えたものとみなす。
    pub fn settle(&mut self, floor: f32) -> f32 {
        if self.hammer.left > 0 {
            return f32::MAX;
        }
        for v in self.partials[..self.active].iter_mut().flat_map(|g| g.re.iter_mut().chain(&mut g.im)) {
            drop_dust(v);
        }
        let mut total = 0.0;
        for i in (0..self.active).rev() {
            let size = self.size_of(i);
            if size < floor && i + 1 == self.active {
                self.active = i;
                (self.partials[i].re, self.partials[i].im) = ([ZERO; STRINGS], [ZERO; STRINGS]);
            }
            total += size;
        }
        total
    }

    fn size_of(&self, i: usize) -> f32 {
        let g = &self.partials[i];
        let mut sum = F8::splat(0.0);
        for j in 0..self.strings {
            sum = sum.add(F8::load(&g.re[j]).abs()).add(F8::load(&g.im[j]).abs());
        }
        sum.mul(F8::load(&g.force).abs()).sum()
    }
}

/// フェルトの力 [N]。`free` = 力が無いときの縮み。力は同じサンプルの縮みを `give` だけ減らすので、釣り合う縮みを
/// Newton 法で求める (`ξ + give K ξ^p = free` は単調で、上から始めれば必ず下りて収束する)。
fn felt_force(free: f32, h: &Hammer) -> f32 {
    if free <= 0.0 {
        return 0.0;
    }
    let stiff = h.give * h.k;
    let mut x = free.min((free / stiff).powf(1.0 / h.p));
    for _ in 0..8 {
        let pow = x.powf(h.p - 1.0);
        let error = x + stiff * pow * x - free;
        let next = x - error / (1.0 + stiff * h.p * pow);
        let done = (x - next).abs() <= 1e-5 * x;
        x = next.max(0.0);
        if done {
            break;
        }
    }
    h.k * x.powf(h.p)
}
