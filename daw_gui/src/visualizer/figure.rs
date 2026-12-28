//! 抽象図形 1 フレームぶんの「描くもの」を音の特徴から組む (`docs/plan_vis_figures.md` §4)。描くのは
//! [`super::gpu`]。
//!
//! - 面で描く種類 (Orb / Ripples / Terrain / Flow): 特徴を uniform に詰め、`shaders/*.wgsl` が画素ごとに描く。
//! - 線で描く種類 (Radial / Particles / Lissajous / Chord): 光る線分 ([`Stroke`]) の列を作り、加算で重ねる。
//!
//! 座標は「短い辺の半分 = 1」、原点は画面の中心、y は下向き。どれも `時刻・音・シード` だけの関数で、前のフレームの
//! 状態を持たない。

use std::f32::consts::{PI, TAU};

use common::video_fx::{VideoFxDef, VisualizerKind, vis_param};

use super::analysis::{Analyzer, BANDS, Features};
use super::hsv_to_rgb;

/// 山並みの列の最大 (shader の配列の大きさ。param の上限と同じ)。
pub const MAX_ROWS: usize = 64;
/// shader へ渡す立ち上がりの最大。
pub const MAX_ONSETS: usize = 16;
/// 帯の手前の float の数。
const HEAD_FLOATS: usize = 28;
/// uniform の float の数 (`shaders/common.wgsl` の `Frame`)。
pub const UNIFORM_FLOATS: usize = HEAD_FLOATS + BANDS + MAX_ONSETS * 4 + MAX_ROWS * BANDS;

/// 「動きの速さ」を曲頭から積分した値 (秒 × 速さ)。過去の時点の値も引けるので、速さが途中で変わっても、もう描いた
/// 過去の並びは変わらない。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Flow {
    /// ここまで積分した曲の時刻 (秒) と、そこでの値。
    head_secs: f64,
    total: f64,
    pub speed_now: f32,
    /// [`Self::STEP`] 刻みの時刻 (`floor(head / STEP) - j`) での値の、`total` との差。
    past: [f32; Self::NODES],
}

impl Flow {
    pub const STEP: f64 = 0.125;
    const NODES: usize = (super::analysis::WINDOW_SECS as f64 / Self::STEP) as usize + 2;

    /// ずっと同じ速さ。
    #[must_use]
    pub fn steady(speed: f32) -> Self {
        Self { head_secs: 0.0, total: 0.0, speed_now: speed, past: [0.0; Self::NODES] }
    }

    /// 曲頭から `head_secs` まで、時刻 → 速さの `speed_at` を積分する。
    #[must_use]
    pub fn integrate(head_secs: f64, speed_at: impl Fn(f64) -> f64) -> Self {
        let now = speed_at(head_secs);
        let mut flow = Self::steady(now as f32);
        if head_secs <= 0.0 {
            return flow;
        }
        let whole = (head_secs / Self::STEP) as usize;
        let mut sums = std::collections::VecDeque::with_capacity(Self::NODES + 1);
        let (mut sum, mut before) = (0.0f64, speed_at(0.0));
        sums.push_front(sum);
        for i in 1..=whole {
            let next = speed_at(i as f64 * Self::STEP);
            sum += (before + next) * 0.5 * Self::STEP;
            before = next;
            sums.push_front(sum);
            sums.truncate(Self::NODES);
        }
        flow.head_secs = head_secs;
        flow.total = sum + (before + now) * 0.5 * (head_secs - whole as f64 * Self::STEP);
        for (j, past) in flow.past.iter_mut().enumerate() {
            // 曲頭より前は 0 のまま。
            *past = (sums.get(j).copied().unwrap_or(0.0) - flow.total) as f32;
        }
        flow
    }

    /// 曲の時刻 `secs` での値。
    #[must_use]
    pub fn at(&self, secs: f64) -> f64 {
        if secs >= self.head_secs {
            return self.total + (secs - self.head_secs) * f64::from(self.speed_now);
        }
        let (cell, head_cell) = ((secs / Self::STEP).floor(), (self.head_secs / Self::STEP).floor());
        let j = ((head_cell - cell) as usize).min(Self::NODES - 1);
        let from = f64::from(self.past[j]);
        // 次の刻み (いまの升なら `head`) まで真っ直ぐ。
        let (to, width) = match j {
            0 => (0.0, (self.head_secs - head_cell * Self::STEP).max(1e-9)),
            _ => (f64::from(self.past[j - 1]), Self::STEP),
        };
        self.total + from + (to - from) * ((secs - cell * Self::STEP) / width).clamp(0.0, 1.0)
    }
}

/// 抽象図形の見た目の param (実値)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FigureStyle {
    pub seed: u32,
    /// 色相 1 → 中間 → 色相 2 (linear RGB)。RGB のまま 2 色を混ぜると間が灰色に濁るので、色相の近い方を回った
    /// 中間の色を挟む。
    pub colors: [[f32; 3]; 3],
    pub brightness: f32,
    pub size: f32,
    pub reaction: f32,
    /// いまの速さ (変調とランチャーのセルを含む)。
    pub speed: f32,
    /// アレンジの速さを曲頭から積分したもの (`video_fx::resolve_track_visualizers` が入れる)。
    pub flow: Flow,
    pub detail: f32,
    pub glow: f32,
    pub bg_opacity: f32,
}

impl FigureStyle {
    /// `def` の並びの実値 `params` から読む。
    #[must_use]
    pub fn from_params(def: &VideoFxDef, params: &[f32]) -> Self {
        let get = |key: &str| def.param_index(key).and_then(|i| params.get(i)).copied().unwrap_or(0.0);
        let color = |hue: f32| hsv_to_rgb(hue, get(vis_param::SATURATION), 1.0).map(srgb_to_linear);
        let hue_a = get(vis_param::HUE);
        let turn = (get(vis_param::HUE_B) - hue_a + 540.0).rem_euclid(360.0) - 180.0;
        Self {
            seed: get(vis_param::SEED) as u32,
            colors: [color(hue_a), color(hue_a + turn * 0.5), color(hue_a + turn)],
            brightness: get(vis_param::BRIGHTNESS),
            size: get(vis_param::SIZE),
            reaction: get(vis_param::REACTION),
            speed: get(vis_param::SPEED),
            flow: Flow::steady(get(vis_param::SPEED)),
            detail: get(vis_param::DETAIL),
            glow: get(vis_param::GLOW),
            bg_opacity: get(vis_param::BG_OPACITY),
        }
    }

    /// 曲の時刻 `secs` までに絵が進んだ量 (速さ 1 なら秒)。変調やランチャーのセルによる今だけのずれは、経過時間に依らない
    /// 小さな揺れとして足す (経過時間を掛けると、曲の後ろほど大きく跳ぶ)。
    #[must_use]
    pub fn travel(&self, secs: f64) -> f64 {
        self.flow.at(secs) + self.shift() * secs.clamp(0.0, 1.0)
    }

    /// `age` 秒前に生まれた Ripples の輪の、広がり具合の年齢。速さ 0 でも少しずつ広がる。
    fn ring_age(&self, secs: f64, age: f32) -> f32 {
        let age = f64::from(age);
        let grown = self.flow.at(secs) - self.flow.at(secs - age) + self.shift() * age;
        (0.35 * age + 0.65 * grown) as f32
    }

    /// いまの速さの、アレンジの線からのずれ。
    fn shift(&self) -> f64 {
        f64::from(self.speed - self.flow.speed_now)
    }
}

fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// 光る線分 1 本 (`a == b` は点)。断面は芯 (`sigma`) とにじみ (`halo`) の 2 つのガウス。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub sigma: f32,
    pub halo: f32,
    /// にじみの強さ (芯 = 1 に対して)。
    pub halo_gain: f32,
    /// 色 (linear RGB × 強さ、加算)。
    pub rgb: [f32; 3],
}

/// 描く 1 フレーム。
#[derive(Debug, Clone, PartialEq)]
pub struct FigureFrame {
    pub kind: VisualizerKind,
    /// [`UNIFORM_FLOATS`] 個。解像度 (先頭の 2 つ) は描く側が入れる。
    pub uniform: Vec<f32>,
    /// 線で描く種類の中身 (面で描く種類は空)。
    pub strokes: Vec<Stroke>,
    /// 反応する音が窓の中に無い (停止中なら描き直さなくてよい)。
    pub silent: bool,
}

/// いまの 1 フレームの材料。
struct Scene<'a> {
    st: &'a FigureStyle,
    f: &'a Features,
    an: &'a Analyzer,
    /// 絵が進んだ量 ([`FigureStyle::travel`])。
    travel: f32,
    /// 画面の右端 / 下端の座標 (短い方が 1)。
    half: (f32, f32),
    out: Vec<Stroke>,
}

/// `kind` の 1 フレームを組む。`time` は曲の時刻 (秒)。
#[must_use]
pub fn build(
    kind: VisualizerKind,
    st: &FigureStyle,
    an: &Analyzer,
    time: f64,
    canvas: (u32, u32),
) -> FigureFrame {
    let f = an.features();
    let short = canvas.0.min(canvas.1).max(1) as f32;
    let half = (canvas.0 as f32 / short, canvas.1 as f32 / short);
    // f32 で刻みが粗くならない範囲に畳む (動きは何重もの周期の重ね合わせなので、1 時間に 1 度の継ぎ目だけ)。
    let travel = st.travel(time).rem_euclid(3_600.0) as f32;
    let mut s = Scene { st, f: &f, an, travel, half, out: Vec::new() };
    match kind {
        VisualizerKind::Radial => radial(&mut s),
        VisualizerKind::Particles => particles(&mut s),
        VisualizerKind::Lissajous => lissajous(&mut s),
        VisualizerKind::Chord => chord(&mut s),
        _ => {}
    }
    let strokes = s.out;
    FigureFrame { kind, uniform: uniform(kind, st, an, &f, time, travel), strokes, silent: an.is_silent() }
}

/// `shaders/common.wgsl` の `Frame` と同じ並び。
fn uniform(kind: VisualizerKind, st: &FigureStyle, an: &Analyzer, f: &Features, time: f64, travel: f32) -> Vec<f32> {
    let mut u = Vec::with_capacity(UNIFORM_FLOATS);
    let n_onsets = f.onsets.len().min(MAX_ONSETS);
    let (rows, row_frac, row_id) = if kind == VisualizerKind::Terrain {
        // 動きの速さ = 山が奥へ流れる速さ (0 でも 1 行 0.18 秒では進む)。
        let n = (st.detail as usize).clamp(2, MAX_ROWS);
        // 全部の行が窓に収まる速さより遅くはしない。
        let slowest = (1.0 / 0.18f64).max((n + 1) as f64 / f64::from(super::analysis::WINDOW_SECS));
        an.rows(n, |secs| secs * slowest + 1.7 / 0.18 * st.flow.at(secs))
    } else {
        (Vec::new(), 0.0, 0.0)
    };
    u.extend([0.0, 0.0, travel, st.seed as f32]);
    // 明るさは色に畳み込む。
    for (color, w) in st.colors.iter().zip([st.size.max(0.01), st.reaction, row_id]) {
        u.extend(color.map(|v| v * st.brightness));
        u.push(w);
    }
    u.extend([0.0, st.detail, st.glow, st.bg_opacity]);
    u.extend([f.loud, f.low, f.mid, f.high]);
    u.extend([f.swell, f.tone, n_onsets as f32, row_frac]);
    u.extend(&f.bands);
    // 数を超えて押し出される前に薄れさせる (次に押し出される物から順に、間隔ぶんの時間をかけて消える)。
    let pushed_out = f.onsets.get(MAX_ONSETS).map(|o| o.age);
    for o in f.onsets.iter().take(n_onsets) {
        let keep = pushed_out.map_or(1.0, |age| ((age - o.age) / 0.5).clamp(0.0, 1.0));
        let age = if kind == VisualizerKind::Ripples { st.ring_age(time, o.age) } else { o.age };
        u.extend([age, o.strength, o.tone, keep]);
    }
    u.resize(HEAD_FLOATS + BANDS + MAX_ONSETS * 4, 0.0);
    u.extend(rows.iter().flatten());
    u.resize(UNIFORM_FLOATS, 0.0);
    u
}

/// 番号 → 0..1 の乱数。
fn hash(n: u32, salt: u32) -> f32 {
    let mut x = n.wrapping_mul(0x9E37_79B9) ^ salt.wrapping_mul(0x85EB_CA6B);
    x = (x ^ (x >> 15)).wrapping_mul(0x2C1B_3C6D);
    x = (x ^ (x >> 12)).wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x >> 8) as f32 / 16_777_216.0
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn rotate(p: [f32; 2], angle: f32) -> [f32; 2] {
    let (s, c) = angle.sin_cos();
    [p[0] * c - p[1] * s, p[0] * s + p[1] * c]
}

fn polar(r: f32, angle: f32) -> [f32; 2] {
    [r * angle.sin(), -r * angle.cos()]
}

impl Scene<'_> {
    /// 2 色の間の色 (`t`: 0 = 色相 1) を強さ `k` で。
    fn color(&self, t: f32, k: f32) -> [f32; 3] {
        let [a, mid, b] = self.st.colors;
        let c = if t < 0.5 { mix3(a, mid, t * 2.0) } else { mix3(mid, b, t * 2.0 - 1.0) };
        c.map(|v| v * k * self.st.brightness)
    }

    fn line(&mut self, a: [f32; 2], b: [f32; 2], sigma: f32, rgb: [f32; 3]) {
        self.glow_line(a, b, sigma, sigma * 7.0, 0.10, rgb);
    }

    fn glow_line(&mut self, a: [f32; 2], b: [f32; 2], sigma: f32, halo: f32, halo_gain: f32, rgb: [f32; 3]) {
        if rgb.iter().all(|v| *v < 0.002) {
            return; // 見えない線は GPU へ送らない。
        }
        let k = self.st.size;
        self.out.push(Stroke {
            a: a.map(|v| v * k),
            b: b.map(|v| v * k),
            sigma,
            halo,
            halo_gain: halo_gain * self.st.glow,
            rgb,
        });
    }

    fn seeded(&self, salt: u32) -> f32 {
        hash(self.st.seed, salt)
    }

    /// シードで決まる `lo..hi` の値。
    fn vary(&self, salt: u32, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.seeded(salt)
    }

    /// シードで `xs` から 1 つ選ぶ。
    fn pick<T: Copy, const N: usize>(&self, salt: u32, xs: [T; N]) -> T {
        xs[((self.seeded(salt) * N as f32) as usize).min(N - 1)]
    }
}

/// 帯の強さを `x` (0..1) で滑らかに引く。
fn band_at(bands: &[f32], x: f32) -> f32 {
    let p = x.clamp(0.0, 1.0) * (BANDS - 1) as f32;
    let i = (p as usize).min(BANDS - 2);
    let t = p - i as f32;
    let t = t * t * (3.0 - 2.0 * t);
    bands[i] + (bands[i + 1] - bands[i]) * t
}

/// Radial: 低音から高音までを左右対称に並べ、放射状に伸ばす (回転しながら)。シードで、並びを 1 周に繰り返す数・輪の
/// 大きさと花びら・線の傾き (渦)・内と外のどちらへ伸びるかが変わる。
fn radial(s: &mut Scene) {
    let n = (s.st.detail.round() as usize).max(8);
    let re = s.st.reaction;
    let (low, swell) = (s.f.low, s.f.swell);
    let dir = if s.seeded(1) < 0.5 { -1.0 } else { 1.0 };
    let petals = s.pick(2, [2u32, 3, 4, 5, 6, 8]);
    let petal_depth = s.vary(3, 0.02, 0.15);
    let folds = s.pick(4, [1.0f32, 2.0, 3.0, 4.0, 5.0]);
    // 線の先が根元から回り込む角度。
    let slant = s.pick(5, [0.0f32, 0.0, 1.5, 3.0]) * if s.seeded(6) < 0.5 { -1.0 } else { 1.0 };
    let radius = s.vary(7, 0.24, 0.50);
    // 伸びる長さの、外と内への分け方。内は中心に届かない長さまで。
    let outward = s.vary(8, 0.45, 1.0);
    let inward = (1.25 - outward).min(radius * 1.5);
    let spin = dir * s.travel * 0.09;
    let base = radius + 0.08 * low * re;
    let ring = |a: f32, time: f32| base * (1.0 + petal_depth * (petals as f32 * a + time * 0.7).sin());
    let speed_time = s.travel;
    for i in 0..n {
        let u = (i as f32 + 0.5) / n as f32;
        let a = u * TAU;
        // 角 0 = 上。1 周に 1 回なら、上が高音 (1)、下が低音 (0)。
        let x = (2.0 * (u * folds).fract() - 1.0).abs();
        let level = band_at(&s.f.bands, x).powf(1.6) * re;
        let hold = band_at(&s.f.hold, x).powf(1.6) * re;
        let r0 = ring(a, speed_time);
        // 音が無くても、輪の上をゆっくりした波が回る。
        let swell_wave = (0.5 + 0.5 * (a * petals as f32 - speed_time * 1.3).sin()) * (0.5 + 0.5 * (a * 3.0 + speed_time * 0.8).sin());
        let len = 0.02 + 0.10 * swell_wave * (1.0 - level.min(1.0)) + 0.46 * level;
        let angle = a + spin;
        let sigma = (0.0042 * (120.0 / n as f32).sqrt()).clamp(0.0018, 0.008);
        let rgb = s.color(x * 0.75 + 0.25 * level, 0.30 + 0.35 * swell_wave + 1.5 * level);
        s.line(polar(r0, angle), polar(r0 + len * outward, angle + slant * len), sigma, rgb);
        // 内側へ短く映り込む。
        let inner = s.color(x, 0.10 + 0.35 * level);
        // 反応を上げても中心は突き抜けない。
        let inner_len = (len * inward).min((r0 - 0.018) * 0.85);
        s.line(polar(r0 - 0.018, angle), polar(r0 - 0.018 - inner_len, angle - slant * len * 0.5), sigma * 0.8, inner);
        // 少し遅れて落ちる頂点の印。
        let top = (0.02 + 0.46 * hold).max(len);
        let tip = polar(r0 + top * outward + 0.022, angle + slant * top);
        let dot = s.color(1.0 - x, 0.9 * hold.min(1.0));
        s.glow_line(tip, tip, sigma * 1.1, sigma * 5.0, 0.06, dot);
    }
    // 中心の輪。
    let seg = 180;
    let k = 0.22 + 0.5 * low * re;
    for i in 0..seg {
        let (a0, a1) = (i as f32 / seg as f32 * TAU, (i + 1) as f32 / seg as f32 * TAU);
        let rgb = s.color(0.5 + 0.5 * (a0 + spin).cos(), k);
        let (p, q) = (polar(ring(a0, speed_time) - 0.008, a0 + spin), polar(ring(a1, speed_time) - 0.008, a1 + spin));
        s.glow_line(p, q, 0.0022, 0.05, 0.05 + 0.10 * swell, rgb);
    }
}

/// Particles: 渦に乗って漂う粒と、立ち上がりごとに中心から弾ける粒。シードで腕の数・巻きの強さ・腕の締まり・見る角度
/// (真上〜真横)・中心への集まり方が変わる。
fn particles(s: &mut Scene) {
    let n = s.st.detail.round().max(0.0) as u32;
    let re = s.st.reaction;
    let t = s.travel;
    let (low, high, swell) = (s.f.low * re, s.f.high * re, s.f.swell * re);
    let seed = s.st.seed.wrapping_mul(7_919);
    let arms = s.pick(1, [1.0f32, 2.0, 3.0, 4.0, 6.0]);
    let twist = s.vary(2, 0.5, 4.6) * if s.seeded(3) < 0.5 { -1.0 } else { 1.0 };
    let tilt = s.vary(4, 0.22, 1.0);
    // 腕からの散らばり (小さいほど腕がくっきり)。
    let loose = s.pick(6, [0.22f32, 0.40, 0.65, 1.0]);
    let gather = s.vary(7, 0.55, 1.15);
    let lean = s.seeded(5) * PI;
    let reach = s.half.0.max(s.half.1);
    for i in 0..n {
        let h = |k: u32| hash(i.wrapping_add(seed), k);
        // 奥行きのある渦: 半径ごとに回る速さが違い、腕に寄る。
        let r = h(1).powf(gather) * reach * 0.98;
        let arm = (h(2) * arms).floor() / arms * TAU;
        let scatter = (h(3) + h(12) + h(13) - 1.5) * (0.80 - 0.30 * (r / reach)) * loose;
        let angle = arm + scatter + twist * (r / reach) * PI + t * 0.13 / (0.25 + r);
        // 低音で外へ押し出し、ゆっくり呼吸させる。
        let push = 1.0 + 0.16 * low * (1.0 - 0.6 * r / reach) + 0.04 * (t * 0.5 + h(4) * TAU).sin();
        let z = (h(5) - 0.5) * 0.5 + 0.10 * (t * 0.7 + h(6) * TAU).sin();
        let flat = [r * push * angle.cos(), r * push * angle.sin() * tilt + z * (1.0 - tilt)];
        let p = rotate(flat, lean);
        let near = 0.40 + 1.1 * h(7).powi(4);
        // きらめき: 粒ごとに違う周期で、高音が強いほど光る。
        let wink = (0.5 + 0.5 * (t * (1.5 + 4.0 * h(8)) + h(9) * TAU).sin()).powi(6);
        let k = near * (0.28 + 0.40 * swell + wink * (0.25 + 1.6 * high));
        let rgb = s.color(r / reach + 0.35 * (h(10) - 0.5), k);
        let sigma = 0.0020 + 0.0030 * near * h(11);
        s.glow_line(p, p, sigma, sigma * 5.0, 0.09, rgb);
    }
    // 弾ける粒。
    const LIFE: f32 = 2.4;
    let onsets: Vec<_> = s.f.onsets.iter().copied().filter(|o| o.age < LIFE).take(MAX_ONSETS).collect();
    for o in onsets {
        let count = (n as f32 * (0.03 + 0.09 * o.strength)) as u32;
        let fade = (1.0 - o.age / LIFE).powi(2) * (0.35 + 0.65 * o.strength);
        for j in 0..count {
            let h = |k: u32| hash(o.id.wrapping_mul(1_009).wrapping_add(j), k.wrapping_add(seed));
            // 黄金角で散らす (偏らない)。速さは粒ごとに違い、空気の抵抗で止まる。
            let dir = j as f32 * 2.399_963 + h(20) * 0.6;
            let v = (0.25 + 0.95 * h(21).powf(0.7)) * (0.5 + 0.7 * o.strength) * (0.55 + 0.45 * re);
            let at = |age: f32| {
                let d = v * (1.0 - (-age * 2.6).exp());
                let a = dir + twist * 0.18 * age;
                let p = [d * a.cos(), d * a.sin() * (0.45 + 0.55 * tilt)];
                let p = rotate(p, lean);
                [p[0], p[1] + 0.05 * age * age]
            };
            let (head, tail) = (at(o.age), at((o.age - 0.045).max(0.0)));
            let rgb = s.color(o.tone * 1.3 + 0.3 * h(22), fade * (0.7 + 0.9 * h(23)));
            s.glow_line(tail, head, 0.0030, 0.024, 0.14, rgb);
        }
    }
}

/// Lissajous: 縦と横に違う速さで揺れながら減衰する振り子の軌跡 (ハーモノグラフ)。音の波形をそのまま描くと 30 fps では
/// 毎コマ別の形になって目に忙しいので、音域ごとの強さで軌跡を変形させる: 低域 = 大きさ、中域 = 倍の揺れ (花びら)、
/// 高域 = 細かいさざ波。シードで縦横の比が変わる。
fn lissajous(s: &mut Scene) {
    const RATIOS: [(f32, f32); 6] = [(1.0, 2.0), (2.0, 3.0), (1.0, 3.0), (3.0, 4.0), (2.0, 5.0), (3.0, 5.0)];
    let turns = s.st.detail.clamp(1.0, 60.0);
    let (m, n) = RATIOS[(s.seeded(1) * RATIOS.len() as f32) as usize % RATIOS.len()];
    let t = s.travel;
    let re = s.st.reaction;
    let (low, mid, high) = (s.f.low * re, s.f.mid * re, s.f.high * re);
    // 縦横の比をわずかに外すと、1 周ごとに少しずつずれて糸の面になる。
    let detune = 0.010 + 0.010 * s.seeded(2) + 0.006 * (t * 0.21).sin();
    let (p1, p2, p3) = (t * 0.33 + s.seeded(3) * TAU, t * 0.21 + s.seeded(4) * TAU, t * 0.57);
    let decay = 0.75 + 0.45 * (1.0 - low.min(1.0));
    let grow = 0.62 + 0.20 * low + 0.05 * (t * 0.4).sin();
    let petal = (0.10 + 0.42 * mid) * (4.0 / (m + n)).min(1.0);
    // 一番速い揺れでも角が見えない分割。
    let points = ((turns * (m + n) * 22.0) as usize).min(5_000);
    let at = |j: usize| -> [f32; 2] {
        let q = j as f32 / points as f32;
        let u = q * turns * TAU;
        let r = grow * (-decay * q).exp() * (1.0 + 0.055 * high * (u * 9.0 + t * 3.0).sin());
        let x = (m * u + p1).sin() + petal * ((m + n) * u + p3).sin();
        let y = ((n + detune) * u + p2).sin() + petal * ((m + n) * u + p3 + 1.3).cos();
        let k = r / (1.0 + 0.6 * petal);
        // 縦横に振れきった所が画面の外へ出ないように、外側ほど縮める。
        let fit = k / (1.0 + 0.35 * k * k * (x * x + y * y)).sqrt();
        [x * fit, y * fit]
    };
    let spin = t * 0.07 + s.seeded(5) * TAU;
    let mut prev = rotate(at(0), spin);
    for j in 1..=points {
        let q = j as f32 / points as f32;
        let p = rotate(at(j), spin);
        // ゆっくり動く所ほど明るい (ブラウン管の電子線)。
        let len = ((p[0] - prev[0]).powi(2) + (p[1] - prev[1]).powi(2)).sqrt();
        let dwell = (0.032 / (len + 0.010)).clamp(0.45, 2.2);
        // 光の塊が糸の上を流れる。
        let flow = (0.5 + 0.5 * ((q * 3.0 - t * 0.25) * TAU).sin()).powi(3);
        let k = (0.16 + 0.22 * s.f.swell + flow * (0.10 + 0.55 * s.f.loud)) * dwell;
        let rgb = s.color(q * 1.05, k);
        s.glow_line(prev, p, 0.0019, 0.020, 0.10, rgb);
        prev = p;
    }
}

/// Chord: 円周に並べた 12 音のうち、鳴っている音どうしを弧で結ぶ。少し前の和音が残像になって奥へ沈む。シードで
/// 12 音の並べ方 (半音順 / 5 度圏など)・輪の形 (円 / 三つ葉 / 四つ葉 / 星)・弧の曲がり方・残像のねじれ・下地の星形が変わる。
fn chord(s: &mut Scene) {
    const RADIUS: f32 = 0.70;
    /// 弧 1 本の線分の数。
    const SEGS: usize = 20;
    /// 弧 1 組の糸の数。
    const THREADS: usize = 5;
    // 12 と互いに素な刻みなら、12 音が 1 周で全部並ぶ。
    let step = [1u32, 7, 5, 11][(s.seeded(1) * 4.0) as usize % 4];
    // 負なら外へふくらみ、1 なら中心を通る。
    let bend = s.vary(2, -0.30, 1.0);
    // 輪のくぼみの数 (12 の約数なので、12 音がくぼみと出っ張りに揃って並ぶ) と深さ。
    let lobes = s.pick(5, [0.0f32, 2.0, 3.0, 4.0, 6.0]);
    let dent = s.vary(6, 0.22, 0.46);
    let (shrink, coil) = (s.vary(7, 0.66, 0.88), s.vary(8, -0.45, 0.45));
    let turn = if s.seeded(3) < 0.5 { -1.0 } else { 1.0 };
    let t = s.travel;
    let re = s.st.reaction;
    let ghosts = s.st.detail.round().max(0.0) as usize;
    let low = s.f.low * re;
    let outline = |a: f32| RADIUS * (1.0 + 0.05 * low) * (1.0 - dent * (0.5 - 0.5 * (a * lobes).cos()));
    let place = |pc: usize, depth: f32| -> [f32; 2] {
        let slot = (pc as u32 * step) % 12;
        let a = slot as f32 / 12.0 * TAU;
        polar(outline(a) * shrink.powf(depth), a + turn * t * 0.05 + coil * depth)
    };
    let ages: Vec<f32> = (0..=ghosts).map(|g| g as f32 * 0.42).collect();
    let levels = s.an.chroma_at(&ages, 0.22);
    for (g, level) in levels.iter().enumerate().rev() {
        let depth = g as f32;
        let fade = if g == 0 { 1.0 } else { 0.62 * 0.68f32.powi(g as i32) };
        for i in 0..12 {
            for j in i + 1..12 {
                let k = level[i].min(level[j]) * (0.55 + 0.45 * re);
                if k < 0.03 {
                    continue;
                }
                let (p, q) = (place(i, depth), place(j, depth));
                let hue = 0.5 * (i + j) as f32 / 11.0;
                let phase = hash((i * 12 + j) as u32, s.st.seed);
                // 残像は 1 本の線、いまの和音は、ふくらみが少しずつ違う糸の束 (ゆっくり開いたり閉じたりする)。
                let threads = if g == 0 { THREADS } else { 1 };
                for thread in 0..threads {
                    let spread = thread as f32 - (threads - 1) as f32 * 0.5;
                    let open = 0.16 + 0.10 * (t * 0.6 + phase * TAU).sin() + 0.12 * low;
                    let pull = 1.0 - bend - spread * open;
                    let mid = [(p[0] + q[0]) * 0.5 * pull, (p[1] + q[1]) * 0.5 * pull];
                    // 向かい合う 2 音は中点が中心に重なるので、横へも広げる。
                    let side = [-(q[1] - p[1]) * spread * open * 0.35, (q[0] - p[0]) * spread * open * 0.35];
                    let bezier = |u: f32| -> [f32; 2] {
                        let v = 1.0 - u;
                        std::array::from_fn(|c| v * v * p[c] + 2.0 * u * v * (mid[c] + side[c]) + u * u * q[c])
                    };
                    let mut prev = p;
                    for n in 1..=SEGS {
                        let u = n as f32 / SEGS as f32;
                        let at = bezier(u);
                        // 糸の上を光が流れる。
                        let d = (u - (t * 0.35 + phase + thread as f32 * 0.09).fract()).abs();
                        let pulse = if g == 0 { (-(d.min(1.0 - d) * 7.0).powi(2)).exp() } else { 0.0 };
                        let rgb = s.color(hue + 0.30 * (u - 0.5) + 0.06 * spread, fade * k * (0.60 + 1.6 * pulse));
                        s.glow_line(prev, at, 0.0024, 0.024, 0.10, rgb);
                        prev = at;
                    }
                }
            }
        }
        if g > 0 {
            continue;
        }
        for (i, k) in level.iter().enumerate() {
            let p = place(i, 0.0);
            let rgb = s.color(i as f32 / 11.0, 0.22 + 1.5 * k);
            s.glow_line(p, p, 0.006 + 0.014 * k, 0.03 + 0.05 * k, 0.12 + 0.10 * k, rgb);
        }
    }
    // 音が無くても見える、12 音を飛び飛びに結ぶ薄い星形。
    let hop = s.pick(4, [2usize, 3, 4, 5]);
    let k = 0.11 + 0.04 * (t * 0.9).sin();
    for i in 0..12 {
        let slot = |n: usize| {
            let a = (n % 12) as f32 / 12.0 * TAU;
            polar(outline(a), a + turn * t * 0.05)
        };
        let rgb = s.color(0.5 + 0.5 * (i as f32 / 12.0 * TAU + t * 0.3).sin(), k);
        s.line(slot(i), slot(i + hop), 0.0016, rgb);
    }
    // 外周の輪。
    let seg = 144;
    for i in 0..seg {
        let a = |n: usize| n as f32 / seg as f32 * TAU;
        // 輪は 12 音の並びと一緒に回る。
        let rim = |n: usize| polar(outline(a(n)) + 0.07, a(n) + turn * t * 0.05);
        let k = 0.10 + 0.22 * s.f.swell + 0.35 * low * (0.5 + 0.5 * (a(i) * 3.0 - t * 0.8).sin()).powi(3);
        let rgb = s.color(0.5 + 0.5 * (a(i) - t * 0.2).sin(), k);
        s.line(rim(i), rim(i + 1), 0.0018, rgb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 4 秒目に速さを 0 → 3 へ切り替えても、もう過ぎた時点の値は変わらず、いまの値も跳ばない。
    #[test]
    fn changing_the_speed_does_not_move_the_past() {
        let speed = |secs: f64| if secs < 4.0 { 0.5 } else { 3.0 };
        let (a, b) = (Flow::integrate(5.0, speed), Flow::integrate(9.3, speed));
        for secs in [1.6, 3.0, 4.4, 4.9] {
            assert!((a.at(secs) - b.at(secs)).abs() < 1e-3, "{secs}: {} {}", a.at(secs), b.at(secs));
        }
        assert!((b.at(9.3) - (2.0 + 5.3 * 3.0)).abs() < 0.2, "{}", b.at(9.3));
        assert_eq!(Flow::steady(2.0).at(7.0), 14.0);
    }
}
