//! 内蔵 device のパラメーター住所 [`NativeParamId`] (オートメーション / 変調 / MIDI Learn の的)。
//!
//! 住所は **device id + この enum** (`AutomationTarget::NativeParam`)。種類を住所に含めるので、
//! song を引かずに色・値域・ラベルが決まる。

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

use super::{
    AutoFilterParam, AutoFilterSettings, BusCompParam, BusCompSettings, CompParam, CompSettings, DelayParam, DelaySettings, EqBand, EqParam, EqSettings,
    NativeKind, ParamRange, ReverbParam, ReverbSettings, ToneEqBand, ToneEqSettings,
};

/// 内蔵 device のパラメーター住所。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum NativeParamId {
    /// ON/OFF (値域 Toggle、値 = `!bypassed`)。種類を持つので song を引かずに照合できる。
    On(NativeKind),
    Comp(CompParam),
    /// 実在は 12 組 ([`NativeParamId::exists`])。
    Eq { band: EqBand, param: EqParam },
    BusComp(BusCompParam),
    ToneEq(ToneEqBand),
    Reverb(ReverbParam),
    Delay(DelayParam),
    AutoFilter(AutoFilterParam),
}

use NativeParamId as P;

const COMP_ALL: [NativeParamId; 7] = [
    P::On(NativeKind::Comp),
    P::Comp(CompParam::Threshold),
    P::Comp(CompParam::Ratio),
    P::Comp(CompParam::Attack),
    P::Comp(CompParam::Release),
    P::Comp(CompParam::ScFreq),
    P::Comp(CompParam::Makeup),
];

const fn eq(band: EqBand, param: EqParam) -> NativeParamId {
    P::Eq { band, param }
}

const EQ_ALL: [NativeParamId; 13] = [
    P::On(NativeKind::Eq),
    eq(EqBand::Hp, EqParam::Freq),
    eq(EqBand::Lf, EqParam::Freq),
    eq(EqBand::Lf, EqParam::Gain),
    eq(EqBand::Lmf, EqParam::Freq),
    eq(EqBand::Lmf, EqParam::Gain),
    eq(EqBand::Lmf, EqParam::Q),
    eq(EqBand::Hmf, EqParam::Freq),
    eq(EqBand::Hmf, EqParam::Gain),
    eq(EqBand::Hmf, EqParam::Q),
    eq(EqBand::Hf, EqParam::Freq),
    eq(EqBand::Hf, EqParam::Gain),
    eq(EqBand::Lp, EqParam::Freq),
];

const BUS_COMP_ALL: [NativeParamId; 6] = [
    P::On(NativeKind::BusComp),
    P::BusComp(BusCompParam::Threshold),
    P::BusComp(BusCompParam::Ratio),
    P::BusComp(BusCompParam::Attack),
    P::BusComp(BusCompParam::Release),
    P::BusComp(BusCompParam::Makeup),
];

const REVERB_ALL: [NativeParamId; 14] = [
    P::On(NativeKind::Reverb),
    P::Reverb(ReverbParam::Predelay),
    P::Reverb(ReverbParam::Size),
    P::Reverb(ReverbParam::Decay),
    P::Reverb(ReverbParam::Damp),
    P::Reverb(ReverbParam::LfDamp),
    P::Reverb(ReverbParam::Diffusion),
    P::Reverb(ReverbParam::LowCut),
    P::Reverb(ReverbParam::HighCut),
    P::Reverb(ReverbParam::ModRate),
    P::Reverb(ReverbParam::ModDepth),
    P::Reverb(ReverbParam::Width),
    P::Reverb(ReverbParam::Mix),
    P::Reverb(ReverbParam::Freeze),
];

const DELAY_ALL: [NativeParamId; 21] = [
    P::On(NativeKind::Delay),
    P::Delay(DelayParam::Sync),
    P::Delay(DelayParam::DivL),
    P::Delay(DelayParam::TimeL),
    P::Delay(DelayParam::OffsetL),
    P::Delay(DelayParam::DivR),
    P::Delay(DelayParam::TimeR),
    P::Delay(DelayParam::OffsetR),
    P::Delay(DelayParam::Link),
    P::Delay(DelayParam::Feedback),
    P::Delay(DelayParam::Cross),
    P::Delay(DelayParam::Hp),
    P::Delay(DelayParam::Lp),
    P::Delay(DelayParam::Pattern),
    P::Delay(DelayParam::Mode),
    P::Delay(DelayParam::Drive),
    P::Delay(DelayParam::ModRate),
    P::Delay(DelayParam::ModDepth),
    P::Delay(DelayParam::Width),
    P::Delay(DelayParam::Mix),
    P::Delay(DelayParam::Freeze),
];

const AUTO_FILTER_ALL: [NativeParamId; 45] = [
    P::On(NativeKind::AutoFilter),
    P::AutoFilter(AutoFilterParam::Kind),
    P::AutoFilter(AutoFilterParam::Slope),
    P::AutoFilter(AutoFilterParam::Circuit),
    P::AutoFilter(AutoFilterParam::HiQuality),
    P::AutoFilter(AutoFilterParam::Freq),
    P::AutoFilter(AutoFilterParam::DjControl),
    P::AutoFilter(AutoFilterParam::Pitch),
    P::AutoFilter(AutoFilterParam::Res),
    P::AutoFilter(AutoFilterParam::Formant),
    P::AutoFilter(AutoFilterParam::Morph),
    P::AutoFilter(AutoFilterParam::Drive),
    P::AutoFilter(AutoFilterParam::LfoAmt),
    P::AutoFilter(AutoFilterParam::LfoMode),
    P::AutoFilter(AutoFilterParam::LfoHz),
    P::AutoFilter(AutoFilterParam::LfoTime),
    P::AutoFilter(AutoFilterParam::LfoDiv),
    P::AutoFilter(AutoFilterParam::LfoSixteenths),
    P::AutoFilter(AutoFilterParam::LfoWave),
    P::AutoFilter(AutoFilterParam::LfoMorph),
    P::AutoFilter(AutoFilterParam::LfoSmooth),
    P::AutoFilter(AutoFilterParam::LfoStereo),
    P::AutoFilter(AutoFilterParam::LfoPhase),
    P::AutoFilter(AutoFilterParam::LfoSpin),
    P::AutoFilter(AutoFilterParam::LfoOffset),
    P::AutoFilter(AutoFilterParam::LfoQuantize),
    P::AutoFilter(AutoFilterParam::LfoSteps),
    P::AutoFilter(AutoFilterParam::LfoShRate),
    P::AutoFilter(AutoFilterParam::EnvAmt),
    P::AutoFilter(AutoFilterParam::EnvAttack),
    P::AutoFilter(AutoFilterParam::EnvRelease),
    P::AutoFilter(AutoFilterParam::EnvHold),
    P::AutoFilter(AutoFilterParam::EnvSh),
    P::AutoFilter(AutoFilterParam::EnvShRate),
    P::AutoFilter(AutoFilterParam::Clip),
    P::AutoFilter(AutoFilterParam::Output),
    P::AutoFilter(AutoFilterParam::Mix),
    P::AutoFilter(AutoFilterParam::ScGain),
    P::AutoFilter(AutoFilterParam::ScMix),
    P::AutoFilter(AutoFilterParam::ScMono),
    P::AutoFilter(AutoFilterParam::ScFilter),
    P::AutoFilter(AutoFilterParam::ScKind),
    P::AutoFilter(AutoFilterParam::ScFreq),
    P::AutoFilter(AutoFilterParam::ScQ),
    P::AutoFilter(AutoFilterParam::ScFilterGain),
];

const TONE_EQ_ALL: [NativeParamId; 4] = [
    P::On(NativeKind::ToneEq),
    P::ToneEq(ToneEqBand::Low),
    P::ToneEq(ToneEqBand::LoMid),
    P::ToneEq(ToneEqBand::High),
];

impl NativeParamId {
    /// この住所が属する種類。
    #[must_use]
    pub fn kind(self) -> NativeKind {
        match self {
            P::On(k) => k,
            P::Comp(_) => NativeKind::Comp,
            P::Eq { .. } => NativeKind::Eq,
            P::BusComp(_) => NativeKind::BusComp,
            P::ToneEq(_) => NativeKind::ToneEq,
            P::Reverb(_) => NativeKind::Reverb,
            P::Delay(_) => NativeKind::Delay,
            P::AutoFilter(_) => NativeKind::AutoFilter,
        }
    }

    /// 住所として実在するか。Eq: HP / LP = Freq、LF / HF = Freq / Gain、LMF / HMF = Freq / Gain / Q
    /// (つまみもカーブ点も持たない組は住所にしない)。他の種類は常に true。
    #[must_use]
    pub fn exists(self) -> bool {
        match self {
            P::Eq { band, param } => match param {
                EqParam::Freq => true,
                EqParam::Gain => band.has_gain(),
                EqParam::Q => band.has_q_knob(),
            },
            P::On(_) | P::Comp(_) | P::BusComp(_) | P::ToneEq(_) | P::Reverb(_) | P::Delay(_) | P::AutoFilter(_) => true,
        }
    }

    /// 値域 (正規化の唯一の表 `common::automation::target_range` がここを引く)。
    #[must_use]
    pub fn range(self) -> ParamRange {
        match self {
            P::On(_) => ParamRange::Toggle,
            P::Comp(p) => p.range(),
            P::Eq { band, param } => param.range(band),
            P::BusComp(p) => p.range(),
            P::ToneEq(b) => b.range(),
            P::Reverb(p) => p.range(),
            P::Delay(p) => p.range(),
            P::AutoFilter(p) => p.range(),
        }
    }

    /// つまみの下に出す短いラベル。
    #[must_use]
    pub fn knob_label(self) -> &'static str {
        match self {
            P::On(_) => "On",
            P::Comp(p) => p.label(),
            P::Eq { param, .. } => param.label(),
            P::BusComp(p) => p.label(),
            P::ToneEq(b) => b.label(),
            P::Reverb(p) => p.label(),
            P::Delay(p) => p.label(),
            P::AutoFilter(p) => p.label(),
        }
    }

    /// レーン名 / gesture 名に出すラベル (device 名を除いた部分)。
    #[must_use]
    pub fn lane_label(self) -> &'static str {
        match self {
            P::Eq { band, param } => eq_lane_label(band, param),
            P::AutoFilter(p) => p.lane_label(),
            P::On(_) | P::Comp(_) | P::BusComp(_) | P::ToneEq(_) | P::Reverb(_) | P::Delay(_) => self.knob_label(),
        }
    }

    /// その種類の全住所。`On` を先頭に、Par の列順。
    #[must_use]
    pub fn all_of(kind: NativeKind) -> &'static [NativeParamId] {
        match kind {
            NativeKind::Comp => &COMP_ALL,
            NativeKind::Eq => &EQ_ALL,
            NativeKind::BusComp => &BUS_COMP_ALL,
            NativeKind::ToneEq => &TONE_EQ_ALL,
            NativeKind::Reverb => &REVERB_ALL,
            NativeKind::Delay => &DELAY_ALL,
            NativeKind::AutoFilter => &AUTO_FILTER_ALL,
        }
    }

    /// 既定値 (plain)。組み込みも picker 追加も同じ。`On` は `None` (既定は device ごとに違う)。
    #[must_use]
    pub fn default_plain(self) -> Option<f32> {
        match self {
            P::On(_) => None,
            P::Comp(p) => Some(CompSettings::default().param(p)),
            P::Eq { band, param } => Some(EqSettings::default().param(band, param)),
            P::BusComp(p) => Some(BusCompSettings::default().param(p)),
            P::ToneEq(b) => Some(ToneEqSettings::default().gain_db(b)),
            P::Reverb(p) => Some(ReverbSettings::default().param(p)),
            P::Delay(p) => Some(DelaySettings::default().param(p)),
            P::AutoFilter(p) => Some(AutoFilterSettings::default().param(p)),
        }
    }

    /// 段階式の表示ラベル (`Some` = 段階式)。
    #[must_use]
    pub fn step_labels(self) -> Option<&'static [&'static str]> {
        match self {
            P::BusComp(p) => p.step_labels(),
            P::Delay(p) => p.step_labels(),
            P::AutoFilter(p) => p.step_labels(),
            P::On(_) | P::Comp(_) | P::Eq { .. } | P::ToneEq(_) | P::Reverb(_) => None,
        }
    }

    /// EQ のバンドを指す住所ならそのバンド。
    #[must_use]
    pub fn eq_band(self) -> Option<EqBand> {
        match self {
            P::Eq { band, .. } => Some(band),
            P::On(_) | P::Comp(_) | P::BusComp(_) | P::ToneEq(_) | P::Reverb(_) | P::Delay(_) | P::AutoFilter(_) => None,
        }
    }
}

fn eq_lane_label(band: EqBand, param: EqParam) -> &'static str {
    match (band, param) {
        (EqBand::Hp, EqParam::Freq) => "HP Freq",
        (EqBand::Hp, EqParam::Gain) => "HP Gain",
        (EqBand::Hp, EqParam::Q) => "HP Q",
        (EqBand::Lp, EqParam::Freq) => "LP Freq",
        (EqBand::Lp, EqParam::Gain) => "LP Gain",
        (EqBand::Lp, EqParam::Q) => "LP Q",
        (EqBand::Lf, EqParam::Freq) => "LF Freq",
        (EqBand::Lf, EqParam::Gain) => "LF Gain",
        (EqBand::Lf, EqParam::Q) => "LF Q",
        (EqBand::Lmf, EqParam::Freq) => "LMF Freq",
        (EqBand::Lmf, EqParam::Gain) => "LMF Gain",
        (EqBand::Lmf, EqParam::Q) => "LMF Q",
        (EqBand::Hmf, EqParam::Freq) => "HMF Freq",
        (EqBand::Hmf, EqParam::Gain) => "HMF Gain",
        (EqBand::Hmf, EqParam::Q) => "HMF Q",
        (EqBand::Hf, EqParam::Freq) => "HF Freq",
        (EqBand::Hf, EqParam::Gain) => "HF Gain",
        (EqBand::Hf, EqParam::Q) => "HF Q",
    }
}

/// レーン名 / gesture 名の SSoT: `"{device_name}: {lane_label}"` (plugin の
/// `"{plugin}: {param}"` と同じ形)。例: `"Comp 2: Thr"`。
#[must_use]
pub fn native_param_label(device_name: &str, p: NativeParamId) -> String {
    format!("{device_name}: {}", p.lane_label())
}
