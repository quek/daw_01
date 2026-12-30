//! 弾いていない弦の共鳴: 弾いた弦が駒を押す力と打鍵の衝撃で、ほかの鍵の弦も揺れる。
//!
//! 鍵ごとに倍音 1 本 = 振動子 1 つ (その鍵の 2〜3 本の弦は、揃って揺らされるのでまとめて持つ)。押さえている鍵と、
//! ダンパーの無い一番上の弦は長く響き、残りはダンパーに触れたまま短くかすかに鳴る。
//!
//! 伝わる強さは [`losses`] から決まる: 自分の力 `f q` が `q` を毎秒 `shared` だけ減らすのだから、よその力 `F` は
//! `q` を毎秒 `shared F / f` だけ動かす (離れた場所なので [`TRANSFER`] 倍)。自分の鍵の力は、ボイスの側が既に計算しているので除く。
//!
//! 同じ高さの倍音は、元の音とちょうど逆向きに揺れる。実物では鍵ごとに駒の別の場所を押すので、響板の上ではきれいに
//! 打ち消し合わない。ここでは 1/4 周期ずらして (変位ではなく速度の側を) 出し、共鳴が元の音を小さくしないようにする。

use super::keys::{HIGHEST, KeySpec, LOWEST};
use super::string::{BLOCK, losses, partial_hz};
use crate::builtin::simd::{F8, LANES};

pub const KEYS: usize = (HIGHEST - LOWEST + 1) as usize;
const GROUPS: usize = 2;
/// ここまでの高さの倍音を持つ [Hz]。
const TOP_HZ: f32 = 7_000.0;
/// ダンパーは弦を完全には押さえない: 弾いた音を止めるときの減衰に対する割合。
const LIGHT_TOUCH: f32 = 0.35;
/// 駒を揺らす力が、離れた場所の弦に届く割合 (足元の弦を 1 として)。録音した実物に残る響きの量とも合う値。
const TRANSFER: f32 = 0.65;
/// 駒を押す力がこれを下回ったら無音とみなす [N]。
const SILENT: f32 = 2.5e-5;

type Lane = [f32; LANES];
const ZERO: Lane = [0.0; LANES];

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
    used: usize,
    /// ダンパーが触れている間、1 サンプルに掛かる倍率。
    damped: f32,
}

/// 1 つの鍵の、いまの様子。
#[derive(Clone, Copy)]
pub struct KeyState<'a> {
    /// その鍵の弦が自分で駒を押している力 (鳴っていなければ `None`)。
    pub own: Option<&'a [f32; BLOCK]>,
    /// 鍵が押さえられている (ダンパーが離れている)。
    pub open: bool,
    /// 低音側・高音側の駒への分け方。
    pub to: [f32; 2],
}

pub struct Resonance {
    keys: Vec<KeyModes>,
    sample_rate: f32,
    /// いまの係数を作った (高さの倍率, 減衰の倍率)。
    made_for: (f32, f32),
}

impl Resonance {
    pub fn new(specs: &[KeySpec; KEYS], sample_rate: f32) -> Self {
        let empty = KeyModes { groups: [NO_MODES; GROUPS], used: 0, damped: 1.0 };
        let mut s = Self { keys: vec![empty; KEYS], sample_rate, made_for: (0.0, 0.0) };
        s.tune(specs, 1.0, 1.0);
        s
    }

    /// 高さと減衰の倍率を、弾く弦に合わせる (変わったときだけ作り直す。揺れは続く)。
    pub fn tune(&mut self, specs: &[KeySpec; KEYS], tune: f32, damping: f32) {
        if self.made_for == (tune, damping) {
            return;
        }
        self.made_for = (tune, damping);
        let dt = 1.0 / self.sample_rate;
        let top = TOP_HZ.min(self.sample_rate * 0.45);
        for (key, spec) in self.keys.iter_mut().zip(specs) {
            let (own, shared) = losses(spec, damping);
            let strings = spec.strings as f32;
            key.damped = (-LIGHT_TOUCH * spec.damper * dt).exp();
            key.used = 0;
            for i in 0..GROUPS * LANES {
                let (g, lane) = (&mut key.groups[i / LANES], i % LANES);
                let n = (i + 1) as f32;
                let hz = partial_hz(spec, n) * tune;
                if hz >= top {
                    (g.re[lane], g.im[lane], g.cos[lane], g.sin[lane], g.push[lane], g.force[lane]) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
                    continue;
                }
                key.used = i / LANES + 1;
                let k = n * std::f32::consts::PI / spec.length;
                let magnitude = (-(own + strings * shared + spec.sigma1 * k * k * damping) * dt).exp();
                let (sin, cos) = (std::f32::consts::TAU * hz * dt).sin_cos();
                (g.cos[lane], g.sin[lane]) = (cos * magnitude, sin * magnitude);
                let force = spec.tension * k * if i % 2 == 0 { 1.0 } else { -1.0 };
                g.push[lane] = -TRANSFER * shared * dt / force;
                g.force[lane] = force * strings;
            }
        }
    }

    /// 駒に掛かる力の合計 `total` で全部の弦を揺らし、弦が駒を押し返す力を `bass` / `treble` に足す (`gain` 倍)。
    pub fn render(&mut self, total: &[f32], keys: &[KeyState<'_>; KEYS], gain: f32, bass: &mut [f32], treble: &mut [f32]) {
        let n = total.len().min(BLOCK);
        let (mut to_bass, mut to_treble) = ([F8::splat(0.0); BLOCK], [F8::splat(0.0); BLOCK]);
        for (key, state) in self.keys.iter_mut().zip(keys) {
            let mut drive = [0.0; BLOCK];
            drive[..n].copy_from_slice(&total[..n]);
            if let Some(own) = state.own {
                drive.iter_mut().zip(own).for_each(|(d, o)| *d -= o);
            }
            let touch = F8::splat(if state.open { 1.0 } else { key.damped });
            let to = state.to.map(|t| F8::splat(t * gain));
            for g in &mut key.groups[..key.used] {
                let (mut re, mut im) = (F8::load(&g.re), F8::load(&g.im));
                let (cos, sin) = (F8::load(&g.cos).mul(touch), F8::load(&g.sin).mul(touch));
                let (push, force) = (F8::load(&g.push), F8::load(&g.force));
                let (b, t) = (force.mul(to[0]), force.mul(to[1]));
                for i in 0..n {
                    let turned = re.mul_add(cos, im.mul(sin));
                    im = im.mul(cos).sub(re.mul(sin));
                    re = push.mul_add(F8::splat(drive[i]), turned);
                    to_bass[i] = im.mul_add(b, to_bass[i]);
                    to_treble[i] = im.mul_add(t, to_treble[i]);
                }
                re.store(&mut g.re);
                im.store(&mut g.im);
            }
        }
        for i in 0..n {
            bass[i] += to_bass[i].sum();
            treble[i] += to_treble[i].sum();
        }
    }

    pub fn is_silent(&self) -> bool {
        let quiet = |g: &Modes| (0..LANES).all(|i| (g.re[i] * g.force[i]).abs() < SILENT && (g.im[i] * g.force[i]).abs() < SILENT);
        self.keys.iter().flat_map(|k| &k.groups[..k.used]).all(quiet)
    }

    pub fn silence(&mut self) {
        for g in self.keys.iter_mut().flat_map(|k| &mut k.groups) {
            (g.re, g.im) = (ZERO, ZERO);
        }
    }
}
