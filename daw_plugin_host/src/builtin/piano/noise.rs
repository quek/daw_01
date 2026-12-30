//! 鍵とアクションの雑音: 弾いた瞬間のフェルトと木の擦れる音と、離したときにダンパーと鍵が戻る音。
//!
//! 音程の無い雑音を、短く鳴らして響板へ送る。高さの分布・長さ・大きさは、実物の録音 (ヤマハ C5 の単音と離鍵の音、
//! スタインウェイの単音) に合わせてある。

/// 雑音の質。
#[derive(Clone, Copy)]
pub struct Kind {
    /// ここより上を 12 dB/oct で落とす [Hz]。
    pub top_hz: f32,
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
#[derive(Clone, Copy, Default)]
pub struct Burst {
    /// 残り [frame]。
    left: u32,
    dice: u32,
    /// 消えていく包絡と、それを追いかける (= 立ち上がりを丸める) 値。
    fading: f32,
    shaped: f32,
    fade: f32,
    follow: f32,
    low: [f32; 2],
    low_k: f32,
}

impl Burst {
    /// `size` = 大きさ。`seed` が同じなら同じ雑音 (live と書き出しで同じ音になる)。
    pub fn start(kind: &Kind, size: f32, seed: u32, sample_rate: f32) -> Self {
        let toward = |secs: f32| 1.0 - (-1.0 / (secs * sample_rate)).exp();
        Self {
            left: (kind.fall * 9.0 * sample_rate) as u32,
            dice: (seed ^ 0x9E37_79B9).wrapping_mul(0x2C1B_3C6D) | 1,
            fading: size,
            shaped: 0.0,
            fade: 1.0 - toward(kind.fall),
            follow: toward(kind.rise),
            low: [0.0; 2],
            low_k: toward(1.0 / (std::f32::consts::TAU * kind.top_hz)),
        }
    }

    pub fn is_over(&self) -> bool {
        self.left == 0
    }

    /// `out` に足す。
    pub fn render(&mut self, out: &mut [f32]) {
        for o in out.iter_mut().take(self.left as usize) {
            self.dice ^= self.dice << 13;
            self.dice ^= self.dice >> 17;
            self.dice ^= self.dice << 5;
            let white = self.dice as f32 / 2_147_483_648.0 - 1.0;
            self.fading *= self.fade;
            self.shaped += self.follow * (self.fading - self.shaped);
            self.low[0] += self.low_k * (white * self.shaped - self.low[0]);
            self.low[1] += self.low_k * (self.low[0] - self.low[1]);
            *o += self.low[1];
        }
        self.left = self.left.saturating_sub(out.len() as u32);
    }
}
