//! DSP の部品 (バイクワッド係数・振幅応答・コンプの利得計算)。内蔵 device (Comp / EQ /
//! Bus Comp / Tone EQ / master Limiter) と Parallel の帯域分割が使う。
//!
//! **daw_audio (音を出す側) と daw_gui (カーブを描く側) が同じ実装を共有する。**
//! 片方に式を写すと、画面のカーブと実際の音が静かに食い違う。
//! ON/OFF は device の `bypassed` が持つので、係数を組む関数は ON/OFF を見ない。
//!
//! 係数は Robert Bristow-Johnson の Audio EQ Cookbook (W3C 版
//! <https://www.w3.org/TR/audio-eq-cookbook/>) をそのまま使う。差分方程式の規約も
//! 同文書の Direct Form 1:
//!
//! ```text
//! y[n] = b0 x[n] + b1 x[n-1] + b2 x[n-2] - a1 y[n-1] - a2 y[n-2]
//! ```
//!
//! (係数は `a0` で正規化済みとして保持する。)
//!
//! RT 規約: この module の関数はヒープ確保・ロック・I/O を行わない。三角関数は
//! **buffer 先頭で係数を組むときだけ**呼ぶ (サンプルループ内では呼ばない)。

use crate::model::{
    BUS_COMP_AUTO_RELEASE_MAX_MS, BUS_COMP_AUTO_RELEASE_MIN_MS, COMP_KNEE_DB, CompSettings,
    EQ_Q_MAX, EQ_Q_MIN, EQ_SHELF_Q, EqBand, EqSettings, ToneEqBand, ToneEqSettings,
};

pub mod auto_filter;
mod stereo;
pub use stereo::{Stereo, StereoBiquad};

/// 正規化済み (a0 = 1) のバイクワッド係数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl Biquad {
    /// 素通し (係数を通しても信号が変わらない)。
    pub const IDENTITY: Self = Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    /// `a0` で割って正規化する。
    fn normalized(b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) -> Self {
        if a0.abs() < f32::EPSILON || !a0.is_finite() {
            return Self::IDENTITY;
        }
        let inv = 1.0 / a0;
        Self { b0: b0 * inv, b1: b1 * inv, b2: b2 * inv, a1: a1 * inv, a2: a2 * inv }
    }

    /// 共通の前処理 (ω0 / cos / α)。Nyquist を越える周波数は素通しに落とす。
    fn prep(sample_rate: f32, freq_hz: f32, q: f32) -> Option<(f32, f32, f32)> {
        if sample_rate <= 0.0 || !freq_hz.is_finite() || freq_hz <= 0.0 {
            return None;
        }
        // Nyquist 直下で係数が発散するので少し内側で止める。
        let f = freq_hz.min(sample_rate * 0.49);
        let q = q.clamp(EQ_Q_MIN * 0.5, EQ_Q_MAX * 4.0);
        let w0 = std::f32::consts::TAU * f / sample_rate;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        Some((cos_w0, alpha, w0))
    }

    #[must_use]
    pub fn low_pass(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let Some((c, alpha, _)) = Self::prep(sample_rate, freq_hz, q) else {
            return Self::IDENTITY;
        };
        Self::normalized((1.0 - c) * 0.5, 1.0 - c, (1.0 - c) * 0.5, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    #[must_use]
    pub fn high_pass(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let Some((c, alpha, _)) = Self::prep(sample_rate, freq_hz, q) else {
            return Self::IDENTITY;
        };
        Self::normalized(
            (1.0 + c) * 0.5,
            -(1.0 + c),
            (1.0 + c) * 0.5,
            1.0 + alpha,
            -2.0 * c,
            1.0 - alpha,
        )
    }

    /// 2 次オールパス (振幅 0 dB、位相だけ回す)。 r.md #112 の帯域分割で、 上側クロスオーバー
    /// の位相回転を低域にも与えて 3 帯域の和を平坦にするために使う: Butterworth 2 次の
    /// `LP² + HP²` は同じ ω0 / Q のこのオールパスに等しい (Linkwitz-Riley)。
    #[must_use]
    pub fn all_pass(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let Some((c, alpha, _)) = Self::prep(sample_rate, freq_hz, q) else {
            return Self::IDENTITY;
        };
        Self::normalized(1.0 - alpha, -2.0 * c, 1.0 + alpha, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    /// ピーク利得 0 dB のバンドパス (検出フィルタ用)。
    #[must_use]
    pub fn band_pass(sample_rate: f32, freq_hz: f32, q: f32) -> Self {
        let Some((c, alpha, _)) = Self::prep(sample_rate, freq_hz, q) else {
            return Self::IDENTITY;
        };
        Self::normalized(alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    #[must_use]
    pub fn peaking(sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) -> Self {
        let Some((c, alpha, _)) = Self::prep(sample_rate, freq_hz, q) else {
            return Self::IDENTITY;
        };
        let a = 10f32.powf(gain_db / 40.0);
        Self::normalized(
            1.0 + alpha * a,
            -2.0 * c,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * c,
            1.0 - alpha / a,
        )
    }

    #[must_use]
    pub fn low_shelf(sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) -> Self {
        let Some((c, alpha, _)) = Self::prep(sample_rate, freq_hz, q) else {
            return Self::IDENTITY;
        };
        let a = 10f32.powf(gain_db / 40.0);
        let sqrt_a2 = 2.0 * a.sqrt() * alpha;
        Self::normalized(
            a * ((a + 1.0) - (a - 1.0) * c + sqrt_a2),
            2.0 * a * ((a - 1.0) - (a + 1.0) * c),
            a * ((a + 1.0) - (a - 1.0) * c - sqrt_a2),
            (a + 1.0) + (a - 1.0) * c + sqrt_a2,
            -2.0 * ((a - 1.0) + (a + 1.0) * c),
            (a + 1.0) + (a - 1.0) * c - sqrt_a2,
        )
    }

    #[must_use]
    pub fn high_shelf(sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) -> Self {
        let Some((c, alpha, _)) = Self::prep(sample_rate, freq_hz, q) else {
            return Self::IDENTITY;
        };
        let a = 10f32.powf(gain_db / 40.0);
        let sqrt_a2 = 2.0 * a.sqrt() * alpha;
        Self::normalized(
            a * ((a + 1.0) + (a - 1.0) * c + sqrt_a2),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
            a * ((a + 1.0) + (a - 1.0) * c - sqrt_a2),
            (a + 1.0) - (a - 1.0) * c + sqrt_a2,
            2.0 * ((a - 1.0) - (a + 1.0) * c),
            (a + 1.0) - (a - 1.0) * c - sqrt_a2,
        )
    }

    /// `freq_hz` における振幅応答 (dB)。カーブ描画と検証テストの唯一の口。
    ///
    /// `|H(e^{jw})|` を係数から直接評価する (フィルタを走らせない)。
    #[must_use]
    pub fn magnitude_db(&self, sample_rate: f32, freq_hz: f32) -> f32 {
        if sample_rate <= 0.0 {
            return 0.0;
        }
        let w = std::f32::consts::TAU * below_nyquist(freq_hz, sample_rate) / sample_rate;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let num_re = self.b0 + self.b1 * c1 + self.b2 * c2;
        let num_im = -(self.b1 * s1 + self.b2 * s2);
        let den_re = 1.0 + self.a1 * c1 + self.a2 * c2;
        let den_im = -(self.a1 * s1 + self.a2 * s2);
        let num = (num_re * num_re + num_im * num_im).sqrt();
        let den = (den_re * den_re + den_im * den_im).sqrt();
        if den <= f32::MIN_POSITIVE || num <= f32::MIN_POSITIVE {
            return -120.0;
        }
        20.0 * (num / den).log10()
    }
}

/// 応答を求める周波数。レートの半分より上の音は無いので、そこから先は端の値のままにする (式は折り返して鏡像を返す)。
pub(crate) fn below_nyquist(hz: f32, sample_rate: f32) -> f32 {
    hz.min(sample_rate * 0.499)
}

/// 非正規化数と非有限を 0 に落とす。無音区間では出力が指数的に 0 へ近づき、非正規化数に
/// 落ちると 1 サンプルの演算が数十倍遅くなる (= 無音のトラックほど重い) ので、帰還のある状態
/// (フィルタ / 減衰の尾) は書き戻す前にこれを通す。発散 (NaN / inf) もここで断ち切る —
/// 一度混ざると状態が二度と戻らない。RT-safe。
#[inline]
#[must_use]
pub fn flush_denormal(x: f32) -> f32 {
    if x.is_finite() && x.abs() > DENORMAL_FLOOR { x } else { 0.0 }
}

/// [`flush_denormal`] が 0 に潰す絶対値の上限 (SIMD 版 `stereo` の比較マスクも同じ値を使う)。
pub(crate) const DENORMAL_FLOOR: f32 = 1e-25;

/// 非有限 (NaN / inf) を 0 に落とす (非正規化数はそのまま)。RT-safe。
#[inline]
#[must_use]
pub fn finite_or_zero(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

/// Direct Form 1 の遅延状態 (1 チャンネル分)。
#[derive(Debug, Clone, Copy, Default)]
pub struct BiquadState {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl BiquadState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 1 サンプル進める。RT-safe (確保・分岐の重い処理なし)。
    #[inline]
    #[must_use]
    pub fn process(&mut self, c: &Biquad, x: f32) -> f32 {
        let y = flush_denormal(
            c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2,
        );
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// EQ の段数 ([`EqBand::ALL`] と同順)。
pub const EQ_STAGES: usize = 6;

/// [`EqSettings`] から 6 段の係数を組む。バンドの `on = false` の段は素通し。
///
/// 三角関数を 6 回まわすので **buffer 先頭で 1 回だけ**呼ぶ (RT のサンプル
/// ループ内では呼ばない)。
#[must_use]
pub fn eq_stages(eq: &EqSettings, sample_rate: f32) -> [Biquad; EQ_STAGES] {
    let mut out = [Biquad::IDENTITY; EQ_STAGES];
    for (slot, band) in out.iter_mut().zip(EqBand::ALL) {
        let b = eq.band(band);
        if !b.on {
            continue;
        }
        *slot = match band {
            EqBand::Hp => Biquad::high_pass(sample_rate, b.freq_hz, EQ_SHELF_Q),
            EqBand::Lp => Biquad::low_pass(sample_rate, b.freq_hz, EQ_SHELF_Q),
            EqBand::Lmf | EqBand::Hmf => {
                Biquad::peaking(sample_rate, b.freq_hz, b.q, b.gain_db)
            }
            EqBand::Lf => {
                if b.bell {
                    Biquad::peaking(sample_rate, b.freq_hz, b.q, b.gain_db)
                } else {
                    Biquad::low_shelf(sample_rate, b.freq_hz, EQ_SHELF_Q, b.gain_db)
                }
            }
            EqBand::Hf => {
                if b.bell {
                    Biquad::peaking(sample_rate, b.freq_hz, b.q, b.gain_db)
                } else {
                    Biquad::high_shelf(sample_rate, b.freq_hz, EQ_SHELF_Q, b.gain_db)
                }
            }
        };
    }
    out
}

/// EQ 全体の振幅応答 (dB)。HP/LP を含む合成カーブ = strip に描く線そのもの。
#[must_use]
pub fn eq_magnitude_db(stages: &[Biquad; EQ_STAGES], sample_rate: f32, freq_hz: f32) -> f32 {
    stages.iter().map(|s| s.magnitude_db(sample_rate, freq_hz)).sum()
}

/// 検出フィルタ (バンドパス) の Q。**周波数から一意に決まる** (§5.3)。
///
/// 低域では広く (地鳴りを外す用途は緩い山でよい)、高域では締まる (歯擦音を
/// 狙う)。`Q(20Hz) = 0.3` / `Q(16kHz) = 3.0` を対数で結んだだけの式:
///
/// ```text
/// Q(f) = Q_MIN * (f / F_MIN) ^ (ln(Q_MAX/Q_MIN) / ln(F_MAX/F_MIN))
/// ```
#[must_use]
pub fn sc_filter_q(freq_hz: f32) -> f32 {
    const F_MIN: f32 = 20.0;
    const F_MAX: f32 = 16_000.0;
    if freq_hz <= F_MIN {
        return EQ_Q_MIN;
    }
    let exponent = (EQ_Q_MAX / EQ_Q_MIN).ln() / (F_MAX / F_MIN).ln();
    (EQ_Q_MIN * (freq_hz / F_MIN).powf(exponent)).clamp(EQ_Q_MIN, EQ_Q_MAX)
}

/// 検出フィルタの係数。`sc_freq_hz == 0` (OFF) なら `None` = フルレンジ検出。
#[must_use]
pub fn sc_filter(comp: &CompSettings, sample_rate: f32) -> Option<Biquad> {
    if comp.sc_freq_hz <= 0.0 {
        return None;
    }
    Some(Biquad::band_pass(sample_rate, comp.sc_freq_hz, sc_filter_q(comp.sc_freq_hz)))
}

/// 静的圧縮カーブ: 検出レベル (dBFS) → 利得変化量 (dB、0 以下)。
///
/// ソフトニー ([`COMP_KNEE_DB`] 幅) はニーの中で二次関数で繋ぐ標準形。
/// `ratio <= 1` は圧縮なし。
#[must_use]
pub fn comp_static_gain_db(level_db: f32, threshold_db: f32, ratio: f32) -> f32 {
    if ratio <= 1.0 {
        return 0.0;
    }
    let slope = 1.0 / ratio - 1.0; // 負値
    let over = level_db - threshold_db;
    let half_knee = COMP_KNEE_DB * 0.5;
    if over <= -half_knee {
        0.0
    } else if over >= half_knee {
        slope * over
    } else {
        let x = over + half_knee;
        slope * x * x / (2.0 * COMP_KNEE_DB)
    }
}

/// 一次ローパスの平滑係数。`ms` 経過で目標との差が `1/e` になる。
#[must_use]
pub fn smoothing_coeff(ms: f32, sample_rate: f32) -> f32 {
    if ms <= 0.0 || sample_rate <= 0.0 {
        return 0.0;
    }
    (-1.0 / (ms * 0.001 * sample_rate)).exp()
}

/// 内蔵音源の Volume (0..=100) → 振幅。100 = 0 dB、80 = -12 dB (和音で割れない既定)、0 = 無音。
#[must_use]
pub fn synth_volume_amp(volume: f32) -> f32 {
    if volume <= 0.0 { 0.0 } else { db_to_amp(-0.6 * (100.0 - volume)) }
}

/// 4 点の 3 次補間 (Catmull-Rom)。`t` は `p1`→`p2` の位置 (0..=1)。
#[inline]
#[must_use]
pub fn catmull_rom(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
    let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
    let c = -0.5 * p0 + 0.5 * p2;
    ((a * t + b) * t + c) * t + p1
}

/// カットオフ周波数 (Hz) → 1 極ローパス `y += (x - y) * a` の係数 `a`。
#[inline]
#[must_use]
pub fn one_pole_coeff(freq_hz: f32, sample_rate: f32) -> f32 {
    if sample_rate <= 0.0 || !freq_hz.is_finite() || freq_hz <= 0.0 {
        return 1.0;
    }
    let a = 1.0 - (-std::f32::consts::TAU * freq_hz / sample_rate).exp();
    a.clamp(0.0, 1.0)
}

/// dB = `DB_PER_NEPER` × ln(振幅)、ln(振幅) = `NEPER_PER_DB` × dB。
const DB_PER_NEPER: f32 = 20.0 / std::f32::consts::LN_10;
const NEPER_PER_DB: f32 = std::f32::consts::LN_10 / 20.0;

/// 線形振幅 → dBFS (無音は `-120`)。コンプの検出でサンプルごとに呼ぶので、`log10` ではなく自然対数に定数を
/// 掛けて速く求める (数学的には同じ値で、f32 の丸めで末尾の桁だけが変わりうる)。
#[must_use]
#[inline]
pub fn amp_to_db(amp: f32) -> f32 {
    if amp <= 1e-6 { -120.0 } else { amp.ln() * DB_PER_NEPER }
}

/// 線形振幅 → dBFS の表示 / 測定用 (無音 `<= 0` は `-∞`)。RT の検出は [`amp_to_db`] (`-120` で打ち止め)。
#[must_use]
pub fn amp_to_dbfs(amp: f32) -> f32 {
    if amp <= 0.0 { f32::NEG_INFINITY } else { 20.0 * amp.log10() }
}

/// [`amp_to_dbfs`] の逆 (フェーダーの dB → 振幅)。`-∞` (と非有限) は無音 `0`。
#[must_use]
pub fn dbfs_to_amp(db: f32) -> f32 {
    if db.is_finite() { 10f32.powf(db / 20.0) } else { 0.0 }
}

/// dB → 線形振幅。コンプの利得適用でサンプルごとに呼ぶので、`powf` ではなく `exp` で求める。
#[must_use]
#[inline]
pub fn db_to_amp(db: f32) -> f32 {
    (db * NEPER_PER_DB).exp()
}

/// Tone EQ の 3 段 ([`ToneEqBand::ALL`] と同順)。
///
/// 周波数は固定、ゲインだけが動く。EQ と同じ [`Biquad`] を使う。
#[must_use]
pub fn tone_eq_stages(eq: &ToneEqSettings, sample_rate: f32) -> [Biquad; 3] {
    let mut out = [Biquad::IDENTITY; 3];
    for (slot, band) in out.iter_mut().zip(ToneEqBand::ALL) {
        let gain = eq.gain_db(band);
        let f = band.freq_hz();
        *slot = match band.bell_q() {
            Some(q) => Biquad::peaking(sample_rate, f, q, gain),
            None if band == ToneEqBand::Low => {
                Biquad::low_shelf(sample_rate, f, EQ_SHELF_Q, gain)
            }
            None => Biquad::high_shelf(sample_rate, f, EQ_SHELF_Q, gain),
        };
    }
    out
}

/// Tone EQ の振幅応答 (dB)。[`eq_magnitude_db`] の 3 段版。
#[must_use]
pub fn tone_eq_magnitude_db(stages: &[Biquad; 3], sample_rate: f32, freq_hz: f32) -> f32 {
    stages.iter().map(|s| s.magnitude_db(sample_rate, freq_hz)).sum()
}

/// Bus Comp の `Auto` リリースの時定数 (ms)。
///
/// program-adaptive: **深く潰れ続けた後ほど遅く、瞬間的なピークの後ほど速く**戻る
/// (Reason の Master Bus Compressor と同じ考え方)。`sustained_gr_db` は
/// 「最近どれくらい潰れ続けているか」の平均 (0 以下の dB) で、呼び出し側が
/// [`crate::model::BUS_COMP_AUTO_RELEASE_TRACK_MS`] の時定数で均した値を渡す。
#[must_use]
pub fn bus_comp_auto_release_ms(sustained_gr_db: f32) -> f32 {
    // 0dB → 下端 / -12dB 以上潰れ続けていれば上端、その間は線形。
    const FULL_SLOW_GR_DB: f32 = 12.0;
    let t = (-sustained_gr_db / FULL_SLOW_GR_DB).clamp(0.0, 1.0);
    BUS_COMP_AUTO_RELEASE_MIN_MS + t * (BUS_COMP_AUTO_RELEASE_MAX_MS - BUS_COMP_AUTO_RELEASE_MIN_MS)
}

/// リミッターの静的カーブ: 入力ピーク (dBFS) → 必要なゲイン変化量 (dB、0 以下)。
///
/// ニーは持たない (シーリングを 1dB でも超えさせない方が仕事として正しい)。
#[must_use]
pub fn limiter_gain_db(peak_db: f32, ceiling_db: f32) -> f32 {
    (ceiling_db - peak_db).min(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EqBandSettings, EqParam};

    const SR: f32 = 48_000.0;

    #[test]
    fn 既定の_eq_は全帯域でフラット() {
        let eq = EqSettings::default();
        let stages = eq_stages(&eq, SR);
        for f in [30.0, 200.0, 1_000.0, 8_000.0, 16_000.0] {
            assert!(eq_magnitude_db(&stages, SR, f).abs() < 1e-4, "{f}Hz");
        }
    }

    #[test]
    fn ハイパスは下を落として上を通す() {
        let mut eq = EqSettings::default();
        eq.hp = EqBandSettings { on: true, freq_hz: 200.0, ..eq.hp };
        let stages = eq_stages(&eq, SR);
        // カットオフで -3dB 付近、1 オクターブ下は約 -12dB、上は素通し。
        let at_fc = eq_magnitude_db(&stages, SR, 200.0);
        let one_oct_below = eq_magnitude_db(&stages, SR, 100.0);
        let above = eq_magnitude_db(&stages, SR, 2_000.0);
        assert!((at_fc - -3.0).abs() < 1.5, "fc={at_fc}");
        assert!(one_oct_below < -10.0 && one_oct_below > -16.0, "-1oct={one_oct_below}");
        assert!(above.abs() < 0.5, "above={above}");
    }

    #[test]
    fn ベルは中心で指定ゲインになる() {
        let mut eq = EqSettings::default();
        eq.hmf.gain_db = 6.0;
        eq.hmf.q = 2.0;
        let stages = eq_stages(&eq, SR);
        let at_center = eq_magnitude_db(&stages, SR, eq.hmf.freq_hz);
        assert!((at_center - 6.0).abs() < 0.1, "center={at_center}");
        // 十分離れた帯域は影響を受けない。
        assert!(eq_magnitude_db(&stages, SR, 60.0).abs() < 0.5);
    }

    #[test]
    fn シェルフは帯域端で指定ゲインへ漸近する() {
        let mut eq = EqSettings::default();
        eq.lf.gain_db = -9.0;
        eq.lf.freq_hz = 200.0;
        let stages = eq_stages(&eq, SR);
        assert!((eq_magnitude_db(&stages, SR, 20.0) - -9.0).abs() < 1.0);
        assert!(eq_magnitude_db(&stages, SR, 5_000.0).abs() < 0.3);
    }

    #[test]
    fn 係数を走らせた出力が振幅応答と一致する() {
        // 「式は合っているが実装がずれている」を潰す: 正弦波を通した実測 RMS と
        // `magnitude_db` の解析値を突き合わせる。
        let c = Biquad::peaking(SR, 1_000.0, 1.0, 6.0);
        let mut st = BiquadState::default();
        let f = 1_000.0_f32;
        let mut peak = 0.0_f32;
        // 定常状態になるまで空回し → その後 1 周期分の最大値を測る。
        for i in 0..4_800 {
            let x = (std::f32::consts::TAU * f * i as f32 / SR).sin();
            let y = st.process(&c, x);
            if i > 2_400 {
                peak = peak.max(y.abs());
            }
        }
        let measured_db = 20.0 * peak.log10();
        let analytic_db = c.magnitude_db(SR, f);
        assert!(
            (measured_db - analytic_db).abs() < 0.1,
            "measured={measured_db} analytic={analytic_db}"
        );
    }

    #[test]
    fn 検出フィルタの_q_は周波数とともに締まる() {
        let cases = [(20.0, 0.30), (200.0, 0.66), (2_000.0, 1.46), (16_000.0, 3.00)];
        for (f, expected) in cases {
            let q = sc_filter_q(f);
            assert!((q - expected).abs() < 0.02, "{f}Hz: q={q} expected={expected}");
        }
    }

    #[test]
    fn 圧縮カーブはニーを挟んで理論値に載る() {
        // ratio 4:1 / threshold -20dB / knee 6dB。
        let cases = [
            // (入力 dB, 期待 GR dB)
            (-40.0, 0.0),              // ニーの下 = 無圧縮
            (-23.0, 0.0),              // ニー下端ちょうど
            (-20.0, -0.5625),          // ニー中央 = 二次補間
            (-17.0, -2.25),            // ニー上端 = 直線と接続
            (-10.0, -7.5),             // 直線部: 10dB 超過 × (1/4 - 1)
            (0.0, -15.0),
        ];
        for (level, expected) in cases {
            let gr = comp_static_gain_db(level, -20.0, 4.0);
            assert!((gr - expected).abs() < 1e-3, "level={level} gr={gr} expected={expected}");
        }
        // ratio 1:1 は常に無圧縮。
        assert_eq!(comp_static_gain_db(0.0, -40.0, 1.0), 0.0);
    }

    #[test]
    fn ゲイン範囲の両端でも係数が発散しない() {
        for gain in [-EqParam::Gain.range(EqBand::Hf).display_range().1 as f32, 15.0] {
            for band in EqBand::GAIN_BANDS {
                let mut eq = EqSettings::default();
                eq.band_mut(band).gain_db = gain;
                let stages = eq_stages(&eq, SR);
                for f in [20.0, 1_000.0, 20_000.0] {
                    assert!(eq_magnitude_db(&stages, SR, f).is_finite(), "{band:?} {gain} {f}");
                }
            }
        }
    }
}
