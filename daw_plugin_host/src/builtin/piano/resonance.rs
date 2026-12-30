//! 弾いていない弦の共鳴: 弾いた弦が駒を押す力と打鍵の衝撃で、ほかの鍵の弦も揺れる。
//!
//! 鍵ごとに倍音 1 本 = 振動子 1 つ (その鍵の 2〜3 本の弦は、揃って揺らされるのでまとめて持つ)。押さえている鍵と、
//! ダンパーの無い一番上の弦は長く響き、残りはダンパーに触れたまま短くかすかに鳴る。
//!
//! 伝わる強さは [`bridge_loss`] から決まる: 自分の力 `f q` が `q` を毎秒 `shared` だけ減らすのだから、よその力 `F` は
//! `q` を毎秒 `shared F / f` だけ動かす (離れた場所なので [`TRANSFER`] 倍)。自分の鍵の力は、ボイスの側が既に計算しているので除く。
//!
//! 同じ高さの倍音は、元の音とちょうど逆向きに揺れる。実物では鍵ごとに駒の別の場所を押すので、響板の上ではきれいに
//! 打ち消し合わない。ここでは 1/4 周期ずらして (変位ではなく速度の側を) 出し、共鳴が元の音を小さくしないようにする。

use super::keys::{HIGHEST, KeySpec, LOWEST};
use super::string::{BLOCK, Partial, bridge_loss, partial};
use crate::builtin::simd::{F8, LANES, Lane, ZERO, drop_dust};

pub const KEYS: usize = (HIGHEST - LOWEST + 1) as usize;
/// 1 つの鍵の倍音の組の数。
const GROUPS: usize = 2;
/// ここまでの高さの倍音を持つ [Hz]。
const TOP_HZ: f32 = 7_000.0;
/// ダンパーは弦を完全には押さえない: 弾いた音を止めるときの減衰に対する割合。
const LIGHT_TOUCH: f32 = 0.35;
/// 駒を揺らす力が、離れた場所の弦に届く割合 (足元の弦を 1 として)。録音した実物に残る響きの量とも合う値。
const TRANSFER: f32 = 0.65;
/// 駒を押す力がこれを下回ったら無音とみなす [N]。
const SILENT: f32 = 2.5e-5;

/// 倍音 8 本ぶん。
#[derive(Clone, Copy)]
struct Modes {
    re: Lane,
    im: Lane,
    cos: Lane,
    sin: Lane,
    push: Lane,
    force: Lane,
}

const NO_MODES: Modes = Modes { re: ZERO, im: ZERO, cos: ZERO, sin: ZERO, push: ZERO, force: ZERO };

#[derive(Clone, Copy)]
struct KeyModes {
    groups: [Modes; GROUPS],
    /// ダンパーが触れている間、1 サンプルに掛かる倍率 (ダンパーの無い鍵は 1)。
    damped: f32,
    /// 低音側・高音側の駒への分け方。
    to: [f32; 2],
}

/// 1 つの鍵の、いまの様子。
#[derive(Clone, Copy, Default)]
pub struct KeyState<'a> {
    /// その鍵の弦が自分で駒を押している力 (鳴っていなければ `None`)。
    pub own: Option<&'a [f32; BLOCK]>,
    /// 鍵が押さえられている (ダンパーが離れている)。
    pub held: bool,
}

pub struct Resonance {
    keys: Vec<KeyModes>,
    sample_rate: f32,
    /// いまの係数を作った (高さの倍率, 減衰の倍率)。
    made_for: (f32, f32),
    /// 揺れているかもしれない。
    rings: bool,
}

impl Resonance {
    /// `specs` = [`LOWEST`] から [`HIGHEST`] までの鍵。
    pub fn new(specs: &[KeySpec], sample_rate: f32) -> Self {
        let still = |spec: &KeySpec| KeyModes {
            groups: [NO_MODES; GROUPS],
            damped: (-LIGHT_TOUCH * spec.damper / sample_rate).exp(),
            to: spec.to,
        };
        let mut s = Self { keys: specs.iter().map(still).collect(), sample_rate, made_for: (0.0, 0.0), rings: false };
        s.tune(specs, 1.0, 1.0);
        s
    }

    /// 高さと減衰の倍率を、これから弾く弦に合わせる (変わったときだけ作り直す。揺れは続く)。
    pub fn tune(&mut self, specs: &[KeySpec], tune: f32, damping: f32) {
        if self.made_for == (tune, damping) {
            return;
        }
        self.made_for = (tune, damping);
        let dt = 1.0 / self.sample_rate;
        let top = TOP_HZ.min(self.sample_rate * 0.45);
        for (key, spec) in self.keys.iter_mut().zip(specs) {
            let shared = bridge_loss(spec, damping);
            // よその力の届き方は減衰のつまみで変えない (掛けると、音を短くするほど共鳴が大きくなる)。
            let taken = TRANSFER * bridge_loss(spec, 1.0) * dt;
            let strings = spec.strings as f32;
            for (i, g) in key.groups.iter_mut().enumerate() {
                // 使わない席は回転が 0 なので、残った揺れも次のサンプルで消える。
                *g = Modes { re: g.re, im: g.im, ..NO_MODES };
                for lane in 0..LANES {
                    let Partial { hz, loss, force } = partial(spec, i * LANES + lane + 1, tune, damping);
                    if hz >= top {
                        break;
                    }
                    let magnitude = (-(loss + strings * shared) * dt).exp();
                    let (sin, cos) = (std::f32::consts::TAU * hz * dt).sin_cos();
                    (g.cos[lane], g.sin[lane]) = (cos * magnitude, sin * magnitude);
                    g.push[lane] = -taken / force;
                    g.force[lane] = force * strings;
                }
            }
        }
    }

    /// 駒に掛かる力の合計 `total` で全部の弦を揺らし、弦が駒を押し返す力を `bass` / `treble` に足す (`gain` 倍)。
    pub fn render(&mut self, total: &[f32], keys: &[KeyState<'_>; KEYS], gain: &[f32; BLOCK], bass: &mut [f32], treble: &mut [f32]) {
        use std::array::from_fn;
        let n = total.len().min(BLOCK);
        let (mut to_bass, mut to_treble) = ([F8::splat(0.0); BLOCK], [F8::splat(0.0); BLOCK]);
        self.rings = true;
        for (key, state) in self.keys.iter_mut().zip(keys) {
            let mut drive = [0.0; BLOCK];
            drive[..n].copy_from_slice(&total[..n]);
            if let Some(own) = state.own {
                drive.iter_mut().zip(own).for_each(|(d, o)| *d -= o);
            }
            let touch = F8::splat(if state.held { 1.0 } else { key.damped });
            // 倍音の組を並べて進める (1 組ずつだと、前のサンプルを待つ間、演算器が空く)。
            let g = &mut key.groups;
            let (mut re, mut im): ([F8; GROUPS], [F8; GROUPS]) = (from_fn(|j| F8::load(&g[j].re)), from_fn(|j| F8::load(&g[j].im)));
            let cos: [F8; GROUPS] = from_fn(|j| F8::load(&g[j].cos).mul(touch));
            let sin: [F8; GROUPS] = from_fn(|j| F8::load(&g[j].sin).mul(touch));
            let push: [F8; GROUPS] = from_fn(|j| F8::load(&g[j].push));
            let force: [F8; GROUPS] = from_fn(|j| F8::load(&g[j].force));
            let to = key.to.map(F8::splat);
            for i in 0..n {
                let x = F8::splat(drive[i]);
                let mut out = F8::splat(0.0);
                for j in 0..GROUPS {
                    let turned = re[j].mul_add(cos[j], im[j].mul(sin[j]));
                    im[j] = im[j].mul(cos[j]).sub(re[j].mul(sin[j]));
                    re[j] = push[j].mul_add(x, turned);
                    out = im[j].mul_add(force[j], out);
                }
                to_bass[i] = out.mul_add(to[0], to_bass[i]);
                to_treble[i] = out.mul_add(to[1], to_treble[i]);
            }
            for j in 0..GROUPS {
                re[j].store(&mut g[j].re);
                im[j].store(&mut g[j].im);
            }
        }
        for i in 0..n {
            bass[i] += gain[i] * to_bass[i].sum();
            treble[i] += gain[i] * to_treble[i].sum();
        }
    }

    /// 消えかけの揺れを片付ける (刻みごとに呼ぶ)。
    pub fn tidy(&mut self) {
        if self.rings {
            for g in self.keys.iter_mut().flat_map(|k| &mut k.groups) {
                drop_dust(&mut g.re);
                drop_dust(&mut g.im);
            }
        }
    }

    pub fn is_silent(&self) -> bool {
        let quiet = |g: &Modes| (0..LANES).all(|i| (g.re[i] * g.force[i]).abs() < SILENT && (g.im[i] * g.force[i]).abs() < SILENT);
        !self.rings || self.keys.iter().flat_map(|k| &k.groups).all(quiet)
    }

    pub fn silence(&mut self) {
        if std::mem::take(&mut self.rings) {
            for g in self.keys.iter_mut().flat_map(|k| &mut k.groups) {
                (g.re, g.im) = (ZERO, ZERO);
            }
        }
    }
}
