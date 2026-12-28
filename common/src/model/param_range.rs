//! パラメーター 1 個の可動範囲と plain ↔ 正規化 (0..=1) の写像。
//!
//! **ノブ / オートメーション / 変調 / IPC クランプが共有する唯一の定義**
//! (`common::automation::target_range` がここを引く)。境界は f64 で持ち、
//! plain 値の書き込み ([`ParamRange::clamp`]) だけ f32 で行う。
//!
//! wire には載らない (値だけが載る) ので `common/build.rs` の `WIRE_SOURCES` 対象外。

/// 音量の上限 (線形振幅)。
const MAX_GAIN: f64 = super::MAX_TRACK_GAIN as f64;

/// 1 パラメータの可動範囲と、plain (実単位) ↔ 正規化 (0..=1) の写像。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamRange {
    /// 線形 (dB ゲイン・スレッショルド等)。
    Linear { lo: f64, hi: f64 },
    /// 対数 (周波数・時定数・レシオ)。`lo > 0` が前提。
    Log { lo: f64, hi: f64 },
    /// 対数 + 左端の `OFF` (plain `0.0`)。検出フィルタの周波数専用。
    ///
    /// 正規化 `0.0..OFF_SPAN` が OFF で、そこから上は `lo..=hi` の対数目盛。
    /// ノブを左へ回し切ると必ず OFF に落ちる。
    LogWithOff { lo: f64, hi: f64 },
    /// `0..=hi`、下のほうほど細かい (plain = `hi` × 正規化²)。
    Quadratic { hi: f64 },
    /// 音量 (線形振幅、`0` = 無音 〜 [`MAX_TRACK_GAIN`](super::MAX_TRACK_GAIN))。目盛はフェーダーと同じ
    /// ([`crate::fader`])。
    Fader,
    /// ON/OFF (plain `0.0` / `1.0`、`0.5` 閾値)。
    Toggle,
    /// `lo..=hi` の整数だけ (段階式の段の番号・拍子の分子・半音)。正規化は連続で、整数へ丸めるのは値を書く側
    /// ([`Self::clamp`] / [`Self::settled`])。
    Whole { lo: f64, hi: f64 },
}

impl ParamRange {
    /// [`ParamRange::LogWithOff`] で OFF に落ちる正規化値の上限。
    pub const OFF_SPAN: f64 = 0.02;

    /// `count` 段 (2 以上) の段階式。plain は段の番号 `0..count`。
    #[must_use]
    pub const fn steps(count: u8) -> Self {
        Self::Whole { lo: 0.0, hi: count.saturating_sub(1) as f64 }
    }

    /// plain → 正規化 (0..=1)。範囲外は端に丸める。
    #[must_use]
    pub fn to_norm(self, plain: f64) -> f64 {
        match self {
            Self::Linear { lo, hi } | Self::Whole { lo, hi } => ((plain - lo) / (hi - lo)).clamp(0.0, 1.0),
            Self::Log { lo, hi } => log_to_norm(plain, lo, hi),
            Self::LogWithOff { lo, hi } => {
                if plain < lo {
                    return 0.0;
                }
                Self::OFF_SPAN + log_to_norm(plain, lo, hi) * (1.0 - Self::OFF_SPAN)
            }
            Self::Quadratic { hi } => (plain / hi).clamp(0.0, 1.0).sqrt(),
            Self::Fader => crate::fader::amp_to_frac(plain),
            Self::Toggle => toggle(plain),
        }
    }

    /// 正規化 (0..=1) → plain。範囲外は端に丸める。
    #[must_use]
    pub fn from_norm(self, norm: f64) -> f64 {
        let n = norm.clamp(0.0, 1.0);
        match self {
            Self::Linear { lo, hi } | Self::Whole { lo, hi } => lo + n * (hi - lo),
            Self::Log { lo, hi } => norm_to_log(n, lo, hi),
            Self::LogWithOff { lo, hi } => {
                // ちょうど `OFF_SPAN` は下限の値 (`to_norm(lo)` がここに来る)。画面の高さは f32 なので、その丸めのぶんは
                // 下に見えても下限とみなす。
                if n < Self::OFF_SPAN - f64::from(f32::EPSILON) {
                    return 0.0;
                }
                norm_to_log((n - Self::OFF_SPAN) / (1.0 - Self::OFF_SPAN), lo, hi)
            }
            Self::Quadratic { hi } => hi * n * n,
            Self::Fader => crate::fader::frac_to_amp(n),
            Self::Toggle => toggle(n),
        }
    }

    /// 補間するときの座標。この上を一定の速さで進めば、画面の縦でも一定の速さで進む。可動範囲の外の値も、外のまま写る
    /// (端より先が無い [`Self::LogWithOff`] と [`Self::Fader`] だけは、端に留まる)。
    #[inline]
    fn position(self, v: f64) -> f64 {
        match self {
            Self::Log { lo, .. } => (if v > 0.0 { v } else { lo }).ln(),
            Self::Quadratic { .. } => v.max(0.0).sqrt(),
            Self::LogWithOff { .. } | Self::Fader => self.to_norm(v),
            Self::Linear { .. } | Self::Toggle | Self::Whole { .. } => v,
        }
    }

    /// [`Self::position`] の逆。
    #[inline]
    fn at_position(self, p: f64) -> f64 {
        match self {
            Self::Log { .. } => p.exp(),
            Self::Quadratic { .. } => p * p,
            Self::LogWithOff { .. } | Self::Fader => self.from_norm(p),
            Self::Linear { .. } | Self::Toggle | Self::Whole { .. } => p,
        }
    }

    /// 目盛が実単位に比例するか (画面の縦の真ん中が、実単位でも真ん中)。
    #[must_use]
    pub fn is_even(self) -> bool {
        matches!(self, Self::Linear { .. } | Self::Toggle | Self::Whole { .. })
    }

    /// `a` から `b` へ、この目盛の上で `w` (0 = `a`、1 = `b`) だけ進んだ plain 値。
    ///
    /// オートメーションの 2 点の間はここを通る。画面の縦はこの目盛なので、直線で結んだ区間は画面でも直線になる
    /// (周波数なら 1 拍に同じオクターブ数ずつ動く)。`a` / `b` は可動範囲の外でもよい。段のある対象でも段へは丸めない
    /// ([`Self::settled`])。
    #[inline]
    #[must_use]
    pub fn between(self, a: f64, b: f64, w: f64) -> f64 {
        self.travel(a, b).at(w)
    }

    /// [`Self::between`] を同じ 2 点で続けて引く形。
    #[inline]
    #[must_use]
    pub fn travel(self, a: f64, b: f64) -> Travel {
        let from = self.position(a);
        Travel { range: self, ends: (a, b), from, rise: if a == b { 0.0 } else { self.position(b) - from } }
    }

    /// 対象が実際に取る値。オン / オフと整数だけの対象は最寄りの段 (書く側の [`Self::clamp`] と同じ丸め)、それ以外は
    /// そのまま。
    #[must_use]
    pub fn settled(self, plain: f64) -> f64 {
        match self {
            Self::Toggle => toggle(plain),
            Self::Whole { .. } => plain.round(),
            _ => plain,
        }
    }

    /// 間の値を取らない対象 (オン / オフ、整数だけ) か。
    #[must_use]
    pub fn has_steps(self) -> bool {
        matches!(self, Self::Toggle | Self::Whole { .. })
    }

    /// 値を画面に描く高さ (0..=1)。段のある対象は、実際に取る段の高さ。
    #[must_use]
    pub fn height(self, plain: f64) -> f64 {
        self.to_norm(self.settled(plain))
    }

    /// 画面の高さ `height` に置いた点の値 ([`Self::height`] の逆)。動かしている途中の絵も、離して書く値も、貼り付ける値も
    /// ここを通る。
    #[must_use]
    pub fn value_at_height(self, height: f64) -> f64 {
        self.settled(self.from_norm(height))
    }

    /// 値 `base` に、変調のずれ `offset` (可動範囲に対する割合) を足した値。
    ///
    /// 目盛の上で足すので、周波数なら上下へ同じオクターブ数ずつ動く。音量だけは振幅で足す — トレモロは振幅の揺れで、
    /// フェーダーの目盛で足すと、同じ深さでも下側だけが無音の近くまで沈む。
    #[must_use]
    pub fn modulated(self, base: f64, offset: f64) -> f64 {
        match self {
            Self::Fader => (base + offset * MAX_GAIN).clamp(0.0, MAX_GAIN),
            _ => self.from_norm(self.to_norm(base) + offset),
        }
    }

    /// `base` をちょうど `value` まで動かすずれ ([`Self::modulated`] の逆)。
    #[must_use]
    pub fn offset_to(self, base: f64, value: f64) -> f64 {
        match self {
            Self::Fader => (value - base) / MAX_GAIN,
            _ => self.to_norm(value) - self.to_norm(base),
        }
    }

    /// [`Self::between`] の逆: `v` は `a` から `b` へどこまで進んだ所か (0 = `a`、1 = `b`)。`a` と `b` が目盛の上で
    /// 同じ所なら `None`。
    #[must_use]
    pub fn progress(self, a: f64, b: f64, v: f64) -> Option<f64> {
        let Travel { from, rise, .. } = self.travel(a, b);
        (rise.abs() > 1e-12).then(|| (self.position(v) - from) / rise)
    }

    /// plain を可動範囲へ丸める (値を書く口のクランプ)。整数だけの対象は最寄りの整数へ丸める。
    /// 非有限値の扱いは呼び出し側 (各 `sanitize` / `set`) が持つ。
    #[must_use]
    pub fn clamp(self, plain: f32) -> f32 {
        match self {
            Self::Linear { lo, hi } | Self::Log { lo, hi } => plain.clamp(lo as f32, hi as f32),
            Self::LogWithOff { lo, hi } => {
                if plain < lo as f32 {
                    0.0
                } else {
                    plain.min(hi as f32)
                }
            }
            Self::Quadratic { hi } => plain.clamp(0.0, hi as f32),
            Self::Fader => plain.clamp(0.0, super::MAX_TRACK_GAIN),
            Self::Toggle => toggle(f64::from(plain)) as f32,
            Self::Whole { lo, hi } => plain.round().clamp(lo as f32, hi as f32),
        }
    }

    /// 目盛の両端の値。[`Self::LogWithOff`] は OFF を除いた下端。
    #[must_use]
    pub fn bounds(self) -> (f64, f64) {
        match self {
            Self::Linear { lo, hi } | Self::Log { lo, hi } | Self::LogWithOff { lo, hi } | Self::Whole { lo, hi } => {
                (lo, hi)
            }
            Self::Quadratic { hi } => (0.0, hi),
            Self::Fader => (0.0, MAX_GAIN),
            Self::Toggle => (0.0, 1.0),
        }
    }

    /// 表示レンジ (数値欄の clamp 用)。`LogWithOff` は OFF (0) を下端に含む。
    #[must_use]
    pub fn display_range(self) -> (f64, f64) {
        let (lo, hi) = self.bounds();
        if matches!(self, Self::LogWithOff { .. }) { (0.0, hi) } else { (lo, hi) }
    }
}

/// 2 つの値の間の、目盛の上での動き ([`ParamRange::travel`])。両端を目盛へ写すのは作るときの 1 回だけ。
#[derive(Debug, Clone, Copy)]
pub struct Travel {
    range: ParamRange,
    ends: (f64, f64),
    /// 始まりの座標と、終わりまでの差 ([`ParamRange::position`])。
    from: f64,
    rise: f64,
}

impl Travel {
    /// 始めから終わりまで、同じ値か。
    #[inline]
    #[must_use]
    pub fn is_flat(&self) -> bool {
        self.rise == 0.0
    }

    /// `w` (0 = 始め、1 = 終わり) だけ進んだ値。
    #[inline]
    #[must_use]
    pub fn at(&self, w: f64) -> f64 {
        // 端では、目盛との往復の丸めを挟まずに値そのものを返す。
        if w <= 0.0 || self.is_flat() {
            self.ends.0
        } else if w >= 1.0 {
            self.ends.1
        } else {
            self.range.at_position(self.from + self.rise * w)
        }
    }
}

/// 角度 (radian) を −π..=π に折り返す。回転の値と、そのレーンの目盛が持つ範囲 (中の値は、そのまま返す)。
#[must_use]
pub fn wrap_angle(radians: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    if (-PI..=PI).contains(&radians) { radians } else { (radians + PI).rem_euclid(TAU) - PI }
}

fn toggle(v: f64) -> f64 {
    if v >= 0.5 { 1.0 } else { 0.0 }
}

fn log_to_norm(plain: f64, lo: f64, hi: f64) -> f64 {
    if plain <= lo {
        return 0.0;
    }
    ((plain / lo).ln() / (hi / lo).ln()).clamp(0.0, 1.0)
}

fn norm_to_log(norm: f64, lo: f64, hi: f64) -> f64 {
    lo * (hi / lo).powf(norm.clamp(0.0, 1.0))
}
