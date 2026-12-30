//! 鍵とアクションの雑音: 弾いた瞬間のフェルトと木の擦れる音と、離したときにダンパーと鍵が戻る音。
//!
//! 音程の無い雑音を、短く鳴らして響板へ送る。高さの分布・長さ・大きさは、実物の録音 (ヤマハ C5 の単音と離鍵の音、
//! スタインウェイの単音) に合わせてある。

use common::dsp::{one_pole_coeff, smoothing_coeff};

use super::body::Dice;

/// 雑音の質。
#[derive(Clone, Copy)]
pub struct Kind {
    /// ここより上を 12 dB/oct で落とす [Hz]。
    top_hz: f32,
    /// 立ち上がりと、消えていく時定数 [秒]。
    rise: f32,
    fall: f32,
}

/// 弾いた瞬間。高い鍵ほどハンマーが軽く、雑音も高い。
pub fn strike(key: u8) -> Kind {
    Kind { top_hz: 450.0 * ((f32::from(key) - 60.0) / 24.0).exp2(), rise: 0.002, fall: 0.022 }
}
/// 離したとき: 低く柔らかい「ボフッ」。
pub const RELEASE: Kind = Kind { top_hz: 170.0, rise: 0.012, fall: 0.035 };

/// 雑音 1 発。
#[derive(Clone, Copy)]
pub struct Burst {
    /// 残り [frame]。
    left: u32,
    dice: Dice,
    /// 消えていく包絡と、それを追いかける (= 立ち上がりを丸める) 値。
    fading: f32,
    shaped: f32,
    fade: f32,
    follow: f32,
    low: [f32; 2],
    low_k: f32,
}

impl Burst {
    pub const NONE: Self =
        Self { left: 0, dice: Dice::new(1), fading: 0.0, shaped: 0.0, fade: 0.0, follow: 0.0, low: [0.0; 2], low_k: 0.0 };

    /// `size` = 大きさ (0 なら何も鳴らさない)。`seed` が同じなら同じ雑音 (live と書き出しで同じ音になる)。
    pub fn start(kind: &Kind, size: f32, seed: u32, sample_rate: f32) -> Self {
        if size <= 0.0 {
            return Self::NONE;
        }
        Self {
            left: (kind.fall * 9.0 * sample_rate) as u32,
            dice: Dice::new((seed ^ 0x9E37_79B9).wrapping_mul(0x2C1B_3C6D) | 1),
            // 白色雑音の力は 0 Hz から sample rate の半分までに散るので、低域に残る分を sample rate に依らずそろえる。
            fading: size * (sample_rate / 48_000.0).sqrt(),
            shaped: 0.0,
            fade: smoothing_coeff(kind.fall * 1_000.0, sample_rate),
            follow: 1.0 - smoothing_coeff(kind.rise * 1_000.0, sample_rate),
            low: [0.0; 2],
            low_k: one_pole_coeff(kind.top_hz, sample_rate),
        }
    }

    pub fn is_over(&self) -> bool {
        self.left == 0
    }

    /// 以後、毎秒 `rate` の速さで消す。
    pub fn cut(&mut self, rate: f32, sample_rate: f32) {
        self.fade = (-rate / sample_rate).exp();
        self.follow = 1.0 - self.fade;
        self.left = self.left.min((9.0 / rate * sample_rate) as u32);
    }

    /// `out` に足す。
    pub fn render(&mut self, out: &mut [f32]) {
        for o in out.iter_mut().take(self.left as usize) {
            let white = self.dice.next() as f32 / 2_147_483_648.0 - 1.0;
            self.fading *= self.fade;
            self.shaped += self.follow * (self.fading - self.shaped);
            self.low[0] += self.low_k * (white * self.shaped - self.low[0]);
            self.low[1] += self.low_k * (self.low[0] - self.low[1]);
            *o += self.low[1];
        }
        self.left = self.left.saturating_sub(out.len() as u32);
    }
}
