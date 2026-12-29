//! r.md #129: 内蔵 device と master Limiter の DSP 状態
//! (`docs/plan_rack_native_devices.md` §8.2)。旧 `mixer/channel_strip.rs` と
//! `mixer/master_strip.rs` を置き換える。
//!
//! 係数と利得計算の式は [`common::dsp`] が持つ (GUI のカーブ描画と同じ実装)。ここが持つのは
//! **状態** — バイクワッドの遅延、平滑済みの利得、係数のキャッシュ、リミッターの先読みリング。
//! ON/OFF (bypass) と切り替えの crossfade は呼び出し側 (`graph::native::run_native`) が持つので、
//! ここの `process` は常に「効いている」ものとして処理する。
//!
//! RT 規約: 確保・ロック・I/O なし。三角関数を呼ぶ係数の組み直しは、値が変わった区間だけ。
//! Comp / EQ / Bus Comp / Tone EQ の状態は固定長なので引き継ぎ ([`NativeDsp::adopt_state_from`])
//! は構造体のコピー、Reverb / Delay / Auto Filter は遅延メモリを持つので **swap で move** する。
//! どちらも RT 上では確保も解放もしない — 遅延メモリを確保するのは [`NativeDsp::new`]
//! (compile 時 = off-RT) だけで、[`NativeDsp::reset`] は容量を保ったまま 0 埋めする
//! (`reset` は bypass の OFF → ON で **RT から** 呼ばれる)。

pub mod auto_filter;
mod bus_comp;
mod comp;
mod delay;
mod eq;
mod limiter;
mod reverb;
mod ring;
mod tone_eq;
#[cfg(test)]
mod tests;

use common::dsp::{Biquad, BiquadState, StereoBiquad};
use common::audio_bridge::NativeReadout;
use common::model::{NativeKind, NativeParams};

pub use limiter::MasterLimiterState;

/// 動いている値から係数を作り直す間隔 (サンプル)。変調の刻み (64) では、速い動きが段になって聞こえる。
pub const CONTROL: usize = 16;

/// 内蔵 device の遅れ (サンプル)。compile 時の Song の値で決まり、bypass 中も同じ (`run_native` が素通しも同じだけ遅らせる)。
#[must_use]
pub fn native_latency(params: &NativeParams) -> usize {
    match params {
        NativeParams::AutoFilter(s) if s.hi_quality => auto_filter::HQ_LATENCY,
        _ => 0,
    }
}

/// [`NativeDsp::process`] に渡す 1 区間 (値が動かなければ buffer 全体、動く間は [`CONTROL`] サンプル)。
pub struct NativeBlock<'a> {
    /// 処理するバス (in-place)。
    pub l: &'a mut [f32],
    pub r: &'a mut [f32],
    pub n: usize,
    pub sample_rate: f32,
    /// この buffer のテンポ (Delay の tempo sync)。block 内は一定。
    pub bpm: f32,
    /// 外部 (または自トラック Pre-FX) の検出信号。長さが `n` に足りない分は 0 とみなす。
    /// `None` = 自分の入力で検出する。SC を受けない種類は無視する。
    pub sidechain: Option<(&'a [f32], &'a [f32])>,
    /// SC Listen: SC フィルタを通した後の検出信号の書き先 (`NativeKind::accepts_listen` でない種類では常に `None`)。
    /// バス自体は通常どおり処理する。
    pub listen_out: Option<(&'a mut [f32], &'a mut [f32])>,
    /// 曲の中の位置と乱数の種 (Auto Filter の LFO)。
    pub at: BlockAt,
}

/// 区間の頭の曲の位置と、時間で動く device だけが使う値。
#[derive(Clone, Copy, Default)]
pub struct BlockAt {
    pub playing: bool,
    pub beat: f64,
    pub secs: f64,
    /// 区間の頭の絶対サンプル位置 (続きかどうかの判定。曲の頭より前は負)。
    pub first_sample: i64,
    /// 乱数の波形の種 (device id)。
    pub seed: u64,
}

/// 内蔵 device 1 台ぶんの DSP 状態 (種類ごと)。
///
/// variant の大きさは揃っていないが Box にしない: 状態は compile 時に `ChainProgram::natives` へ
/// 並べて確保する。Reverb / Delay / Auto Filter だけが中に `Vec` (遅延リング) を持ち、その確保も compile 時。
#[allow(clippy::large_enum_variant)]
pub enum NativeDsp {
    Comp(comp::CompState),
    Eq(eq::EqState),
    BusComp(bus_comp::BusCompState),
    ToneEq(tone_eq::ToneEqState),
    Reverb(reverb::ReverbState),
    Delay(delay::DelayState),
    AutoFilter(auto_filter::AutoFilterState),
}

impl NativeDsp {
    /// **off-RT 専用** (compile から呼ばれる)。Reverb / Delay / Auto Filter はここで遅延メモリを確保する。
    #[must_use]
    pub fn new(params: &NativeParams, sample_rate: f32) -> Self {
        match params {
            NativeParams::Comp(_) => Self::Comp(comp::CompState::default()),
            NativeParams::Eq(_) => Self::Eq(eq::EqState::default()),
            NativeParams::BusComp(_) => Self::BusComp(bus_comp::BusCompState::default()),
            NativeParams::ToneEq(_) => Self::ToneEq(tone_eq::ToneEqState::default()),
            NativeParams::Reverb(_) => Self::Reverb(reverb::ReverbState::new(sample_rate)),
            NativeParams::Delay(_) => Self::Delay(delay::DelayState::new(sample_rate)),
            NativeParams::AutoFilter(s) => Self::AutoFilter(auto_filter::AutoFilterState::new(sample_rate, s.hi_quality)),
        }
    }

    #[must_use]
    pub fn kind(&self) -> NativeKind {
        match self {
            Self::Comp(_) => NativeKind::Comp,
            Self::Eq(_) => NativeKind::Eq,
            Self::BusComp(_) => NativeKind::BusComp,
            Self::ToneEq(_) => NativeKind::ToneEq,
            Self::Reverb(_) => NativeKind::Reverb,
            Self::Delay(_) => NativeKind::Delay,
            Self::AutoFilter(_) => NativeKind::AutoFilter,
        }
    }

    /// 遅延・平滑値・係数キャッシュを無音の状態に戻す (**確保なし**)。
    /// bypass から戻る瞬間に **RT 上で** 呼ぶ — 古い状態のまま再開すると、止めた時点の残響が鳴る。
    pub fn reset(&mut self) {
        match self {
            Self::Comp(st) => *st = comp::CompState::default(),
            Self::Eq(st) => *st = eq::EqState::default(),
            Self::BusComp(st) => *st = bus_comp::BusCompState::default(),
            Self::ToneEq(st) => *st = tone_eq::ToneEqState::default(),
            // 遅延リングは容量を保ったまま 0 埋めする (ここで確保すると RT 違反)。
            Self::Reverb(st) => st.reset(),
            Self::Delay(st) => st.reset(),
            Self::AutoFilter(st) => st.reset(),
        }
    }

    /// 最後に処理した値で、入力が止んだ後に -60 dB まで下がる長さ (サンプル。下がらなければ `u64::MAX`)。
    #[must_use]
    pub fn ring_frames(&self) -> u64 {
        match self {
            Self::Reverb(st) => st.ring_frames(),
            Self::Delay(st) => st.ring_frames(),
            Self::Comp(_) | Self::Eq(_) | Self::BusComp(_) | Self::ToneEq(_) | Self::AutoFilter(_) => 0,
        }
    }

    /// `params` で 1 buffer を処理し、この buffer の表示用の値を返す。GR を持たない種類は GR 0。
    /// `params` の種類が自分と違えば素通しして GR 0 (構造の変更は song と schedule が同じ便で届くので
    /// 通常は起きない、防御用)。
    pub fn process(&mut self, params: &NativeParams, b: NativeBlock<'_>) -> NativeReadout {
        let gr = match (self, params) {
            (Self::Comp(st), NativeParams::Comp(s)) => st.process(s, b),
            (Self::Eq(st), NativeParams::Eq(s)) => st.process(s, b),
            (Self::BusComp(st), NativeParams::BusComp(s)) => st.process(s, b),
            (Self::ToneEq(st), NativeParams::ToneEq(s)) => st.process(s, b),
            (Self::Reverb(st), NativeParams::Reverb(s)) => st.process(s, b),
            (Self::Delay(st), NativeParams::Delay(s)) => st.process(s, b),
            (Self::AutoFilter(st), NativeParams::AutoFilter(s)) => return NativeReadout::Motion(st.process(s, b)),
            _ => 0.0,
        };
        NativeReadout::GainReduction(gr)
    }

    /// 再 compile を跨ぐ状態の引き継ぎ。同じ種類のときだけ `old` の状態を引き取って `true`。
    ///
    /// 固定長の 4 種はコピー、遅延メモリを持つ 3 種は **swap** (RT 上でポインタを入れ替えるだけ。
    /// 確保も解放もしない — `old` は呼び出し側が持ったまま次の swap で捨てられる)。
    /// 容量が違う = サンプルレートが変わったときは引き継がない (長さの意味が変わっている)。
    pub fn adopt_state_from(&mut self, old: &mut NativeDsp) -> bool {
        match (self, old) {
            (Self::Comp(a), Self::Comp(b)) => *a = *b,
            (Self::Eq(a), Self::Eq(b)) => *a = *b,
            (Self::BusComp(a), Self::BusComp(b)) => *a = *b,
            (Self::ToneEq(a), Self::ToneEq(b)) => *a = *b,
            (Self::Reverb(a), Self::Reverb(b)) if a.capacity_key() == b.capacity_key() => std::mem::swap(a, b),
            (Self::Delay(a), Self::Delay(b)) if a.capacity_key() == b.capacity_key() => std::mem::swap(a, b),
            (Self::AutoFilter(a), Self::AutoFilter(b)) if a.capacity_key() == b.capacity_key() => std::mem::swap(a, b),
            _ => return false,
        }
        true
    }
}

/// `n` を処理できる長さに丸める (`l` / `r` の短い方)。
fn block_len(l: &[f32], r: &[f32], n: usize) -> usize {
    n.min(l.len()).min(r.len())
}

/// バイクワッドを直列に並べた段の共通処理 (EQ / Tone EQ)。`active` の bit が立っている段だけを
/// サンプルごとに回し (L / R 同時、[`StereoBiquad`])、素通し ([`Biquad::IDENTITY`]) の段は回さない (§8.8-3)。
///
/// 回さない段も、遅延状態だけは「素通しを回した場合」と同じ値に揃える (末尾 2 サンプルを
/// IDENTITY で通す)。これで段が後から有効になった瞬間の出力は、全段を常に回していた旧実装と
/// 同じになる (止まっていた間の古い遅延値から再開しない)。
fn run_stages<const N: usize>(
    state: &mut [[BiquadState; 2]; N],
    coeffs: &[Biquad; N],
    active: u8,
    l: &mut [f32],
    r: &mut [f32],
    n: usize,
) {
    for (k, (st, c)) in state.iter_mut().zip(coeffs).enumerate() {
        if active & (1 << k) != 0 {
            StereoBiquad::run(st, c, l, r, n);
        } else {
            for i in n.saturating_sub(2)..n {
                let _ = st[0].process(&Biquad::IDENTITY, l[i]);
                let _ = st[1].process(&Biquad::IDENTITY, r[i]);
            }
        }
    }
}

/// 素通しでない段の bit 集合 (段 k = bit k)。
fn active_mask(coeffs: &[Biquad]) -> u8 {
    coeffs
        .iter()
        .enumerate()
        .filter(|(_, c)| **c != Biquad::IDENTITY)
        .fold(0u8, |m, (k, _)| m | (1 << k))
}

/// Comp / Bus Comp 共通の 1 サンプルの利得計算 (§8.8-2)。検出レベル `det` から平滑済みの
/// `gain_db` (0 以下) を 1 サンプル進める。
///
/// - 検出が非有限なら 0 とみなす (NaN を平滑状態に入れると二度と戻らない、§18-H)。
/// - ニーの下端より小さい検出は `comp_static_gain_db` を呼ばずに 0 (同関数は
///   `over <= -half_knee` で厳密に 0 を返すので値は変わらない)。
/// - `gain_db` が −1e-6 dB より浅くなったら 0 に落とす (無音で非正規化数へ漂うのを断つ)。
#[inline]
#[allow(clippy::too_many_arguments)]
fn comp_gain_step(
    gain_db: &mut f32,
    det: f32,
    knee_floor_amp: f32,
    threshold_db: f32,
    ratio: f32,
    attack_c: f32,
    release_c: f32,
) {
    let det = common::dsp::finite_or_zero(det);
    let target = if det <= knee_floor_amp {
        0.0
    } else {
        common::dsp::comp_static_gain_db(common::dsp::amp_to_db(det), threshold_db, ratio)
    };
    let coeff = if target < *gain_db { attack_c } else { release_c };
    *gain_db = target + (*gain_db - target) * coeff;
    if *gain_db > -1e-6 {
        *gain_db = 0.0;
    }
}

/// サイドチェインの `i` 番目のサンプル (足りない分は 0)。
#[inline]
fn sc_sample(sc: (&[f32], &[f32]), i: usize) -> (f32, f32) {
    (sc.0.get(i).copied().unwrap_or(0.0), sc.1.get(i).copied().unwrap_or(0.0))
}
