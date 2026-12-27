//! 内蔵 Auto Filter の値 (Ableton Live 12.2 以降の Auto Filter に倣う)。音の作り方と曲線は
//! [`crate::dsp::auto_filter`]、サンプルごとの処理は daw_audio の `native_dsp::auto_filter` が持つ。
//!
//! ON/OFF の唯一の SSoT は [`super::NativeDevice::bypassed`]。外部サイドチェインは配線
//! (`NativeDevice::aux_input`) があれば外部、無ければ自分の入力で、ここには ON/OFF を持たない。

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

use super::super::ParamRange;
use super::{DelayDiv, index_of, nearest};
use crate::note_value::{NoteKind, NoteValue};

/// 段階式の値 (並び = plain の index)。
macro_rules! steps {
    ($(#[$meta:meta])* $name:ident {
        $($(#[$variant_meta:meta])* $variant:ident = $label:literal),* $(,)?
    }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
        pub enum $name {
            $($(#[$variant_meta])* $variant),*
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];
            pub const LABELS: &'static [&'static str] = &[$($label),*];
        }
    };
}

steps! {
    /// フィルタの種類。
    FilterKind {
        LowPass = "Low-pass", HighPass = "High-pass", BandPass = "Band-pass", Notch = "Notch",
        /// LP → BP → HP を連続に移る。
        Morph = "Morph",
        /// 1 つのつまみで左 = LP、右 = HP。
        Dj = "DJ",
        Comb = "Comb",
        /// カットオフの速さで取り直す (折り返しノイズを出す)。
        Resampling = "Resampling",
        NotchLp = "Notch + LP",
        Vowel = "Vowel",
    }
}

impl FilterKind {
    /// 回路の選択が効くか。
    #[must_use]
    pub fn uses_circuit(self) -> bool {
        matches!(self, Self::LowPass | Self::HighPass | Self::BandPass | Self::Notch | Self::Morph)
    }

    /// 選べる傾き (空 = 傾きを持たない)。
    #[must_use]
    pub fn slopes(self) -> &'static [FilterSlope] {
        match self {
            Self::LowPass | Self::HighPass | Self::BandPass | Self::Notch | Self::NotchLp => {
                &[FilterSlope::Db12, FilterSlope::Db24]
            }
            Self::Morph => &[FilterSlope::Db6, FilterSlope::Db12, FilterSlope::Db24, FilterSlope::Db48],
            Self::Dj | Self::Comb | Self::Resampling | Self::Vowel => &[],
        }
    }

    /// LFO とエンベロープが動かす値 (図の点の横)。
    #[must_use]
    pub fn main_param(self) -> AutoFilterParam {
        match self {
            Self::Dj => AutoFilterParam::DjControl,
            Self::Vowel => AutoFilterParam::Pitch,
            _ => AutoFilterParam::Freq,
        }
    }

    /// 図の点の縦 (`None` = 縦に動かない)。
    #[must_use]
    pub fn second_param(self) -> Option<AutoFilterParam> {
        match self {
            Self::Vowel => Some(AutoFilterParam::Formant),
            Self::Resampling => None,
            _ => Some(AutoFilterParam::Res),
        }
    }

    /// Morph のつまみが効くか。
    #[must_use]
    pub fn uses_morph(self) -> bool {
        matches!(self, Self::Morph | Self::Comb | Self::NotchLp | Self::Vowel)
    }
}

steps! {
    /// 傾き (dB/oct)。6 / 48 は Morph だけが使う ([`FilterKind::slopes`])。
    FilterSlope { Db6 = "6 dB", Db12 = "12 dB", Db24 = "24 dB", Db48 = "48 dB" }
}

steps! {
    /// アナログ回路の模型。
    FilterCircuit {
        /// 歪みなし (Drive を上げたときだけ、フィルタの前で歪む)。
        Svf = "SVF",
        /// 帰還の中の歪みで山を抑える。
        Dfm = "DFM",
        /// Sallen-Key。
        Ms2 = "MS2",
        /// 4 段のラダー。山を立てるほど低域が痩せる。
        Prd = "PRD",
    }
}

steps! {
    /// LFO の速さの決め方。
    LfoTimeMode {
        Rate = "Hz", Time = "Time", Synced = "Synced", Triplet = "Triplet", Dotted = "Dotted", Sixteenth = "16th",
    }
}

steps! {
    /// LFO の 1 周の音符値 (短い順)。Synced / Triplet / Dotted が係数を掛ける。1 以上は 4/4 の小節数。
    LfoDiv {
        D64 = "1/64", D32 = "1/32", D16 = "1/16", D8 = "1/8", D4 = "1/4", D2 = "1/2", D1 = "1", B2 = "2", B4 = "4", B8 = "8",
    }
}

steps! {
    LfoWave {
        Sine = "Sine", Triangle = "Triangle", Saw = "Saw", Square = "Square", RampUp = "Ramp Up", RampDown = "Ramp Down",
        /// 滑らかな乱数。
        Wander = "Wander",
        SampleHold = "S&H",
    }
}

impl LfoWave {
    /// 乱数の波形 (Spin が効かない)。
    #[must_use]
    pub fn is_random(self) -> bool {
        matches!(self, Self::Wander | Self::SampleHold)
    }
}

steps! {
    /// 左右の LFO のずらし方。
    LfoStereo { Phase = "Phase", Spin = "Spin" }
}

steps! {
    /// LFO を階段状にする方法。
    LfoQuantize {
        None = "None",
        /// 1 周を等分する。
        Steps = "Steps",
        /// 拍の格子で取り直す。
        SampleHold = "S&H",
    }
}

steps! {
    /// 検出信号のフィルタの種類。
    ScFilterKind {
        HighPass = "High-pass", LowShelf = "Low-shelf", Peak = "Peak", HighShelf = "High-shelf", LowPass = "Low-pass",
        BandPass = "Band-pass",
    }
}

impl ScFilterKind {
    #[must_use]
    pub fn has_gain(self) -> bool {
        matches!(self, Self::LowShelf | Self::Peak | Self::HighShelf)
    }
}

/// Auto Filter のパラメーター住所。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum AutoFilterParam {
    Kind,
    Slope,
    Circuit,
    Freq,
    Res,
    Morph,
    /// DJ の左右 (%)。Freq の代わり。
    DjControl,
    /// Vowel の高さ (半音)。Freq の代わり。
    Pitch,
    /// Vowel の母音の位置 (%)。Res の代わり。
    Formant,
    Drive,
    LfoAmt,
    LfoMode,
    LfoHz,
    /// 1 周の秒数。
    LfoTime,
    LfoDiv,
    LfoSixteenths,
    LfoWave,
    LfoMorph,
    /// S&H の波形の滑らかさ。LfoMorph の代わり。
    LfoSmooth,
    LfoStereo,
    LfoPhase,
    LfoSpin,
    /// 左右とも同じだけずらす位相。拍に合わせた速さのときだけ効く。
    LfoOffset,
    LfoQuantize,
    LfoSteps,
    LfoShRate,
    EnvAmt,
    EnvAttack,
    EnvRelease,
    EnvHold,
    EnvSh,
    EnvShRate,
    ScGain,
    ScMix,
    ScFilter,
    ScKind,
    ScFreq,
    ScQ,
    ScFilterGain,
    ScMono,
    Clip,
    Output,
    Mix,
    /// 2 倍のサンプルレートで処理する。
    HiQuality,
}

use AutoFilterParam as P;

const fn stepped(len: usize) -> ParamRange {
    ParamRange::Stepped { count: len as u8 }
}

const PERCENT: ParamRange = ParamRange::Linear { lo: 0.0, hi: 100.0 };
const BIPOLAR: ParamRange = ParamRange::Linear { lo: -100.0, hi: 100.0 };
const DEGREES: ParamRange = ParamRange::Linear { lo: 0.0, hi: 360.0 };

impl AutoFilterParam {
    #[must_use]
    pub fn range(self) -> ParamRange {
        match self {
            P::Kind => stepped(FilterKind::ALL.len()),
            P::Slope => stepped(FilterSlope::ALL.len()),
            P::Circuit => stepped(FilterCircuit::ALL.len()),
            P::Freq => ParamRange::Log { lo: 20.0, hi: 20_000.0 },
            P::DjControl | P::LfoMorph | P::EnvAmt => BIPOLAR,
            P::Pitch => ParamRange::Linear { lo: -36.0, hi: 36.0 },
            P::Res | P::Morph | P::Formant | P::Drive | P::LfoSmooth | P::ScMix | P::Mix => PERCENT,
            P::LfoAmt => ParamRange::Quadratic { hi: 100.0 },
            P::LfoMode => stepped(LfoTimeMode::ALL.len()),
            P::LfoHz => ParamRange::Log { lo: 0.01, hi: 60.0 },
            P::LfoTime => ParamRange::Log { lo: 0.02, hi: 60.0 },
            P::LfoDiv => stepped(LfoDiv::ALL.len()),
            P::LfoSixteenths => ParamRange::Log { lo: 1.0, hi: 64.0 },
            P::LfoWave => stepped(LfoWave::ALL.len()),
            P::LfoStereo => stepped(LfoStereo::ALL.len()),
            P::LfoPhase | P::LfoOffset => DEGREES,
            P::LfoSpin => ParamRange::Linear { lo: 0.0, hi: 50.0 },
            P::LfoQuantize => stepped(LfoQuantize::ALL.len()),
            P::LfoSteps => ParamRange::Linear { lo: 2.0, hi: 64.0 },
            P::LfoShRate | P::EnvShRate => stepped(DelayDiv::ALL.len()),
            P::EnvAttack => ParamRange::Log { lo: 0.1, hi: 100.0 },
            P::EnvRelease => ParamRange::Log { lo: 1.0, hi: 3_000.0 },
            P::ScGain => ParamRange::Linear { lo: -24.0, hi: 24.0 },
            P::ScKind => stepped(ScFilterKind::ALL.len()),
            P::ScFreq => ParamRange::Log { lo: 30.0, hi: 15_000.0 },
            P::ScQ => ParamRange::Log { lo: 0.1, hi: 12.0 },
            P::ScFilterGain => ParamRange::Linear { lo: -15.0, hi: 15.0 },
            P::Output => ParamRange::Linear { lo: -70.0, hi: 0.0 },
            P::EnvHold | P::EnvSh | P::ScFilter | P::ScMono | P::Clip | P::HiQuality => ParamRange::Toggle,
        }
    }

    /// つまみの上に出す短いラベル。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            P::Kind => "Type",
            P::Slope => "Slope",
            P::Circuit => "Circuit",
            P::Freq | P::ScFreq => "Freq",
            P::Res => "Res",
            P::Morph | P::LfoMorph => "Morph",
            P::DjControl => "Control",
            P::Pitch => "Pitch",
            P::Formant => "Formant",
            P::Drive => "Drive",
            P::LfoAmt | P::EnvAmt => "Amt",
            P::LfoMode => "Mode",
            P::LfoHz | P::LfoDiv | P::LfoSixteenths => "Rate",
            P::LfoTime => "Time",
            P::LfoWave => "Wave",
            P::LfoSmooth => "Smooth",
            P::LfoStereo => "Stereo",
            P::LfoPhase => "Phase",
            P::LfoSpin => "Spin",
            P::LfoOffset => "Offset",
            P::LfoQuantize => "Quantize",
            P::LfoSteps => "Steps",
            P::LfoShRate | P::EnvShRate => "S&H",
            P::EnvAttack => "Attack",
            P::EnvRelease => "Release",
            P::EnvHold => "Hold",
            P::EnvSh => "S&H",
            P::ScGain | P::ScFilterGain => "Gain",
            P::ScMix => "Mix",
            P::ScFilter => "Filter",
            P::ScKind => "Type",
            P::ScQ => "Q",
            P::ScMono => "Mono",
            P::Clip => "Clip",
            P::Output => "Output",
            P::Mix => "Dry/Wet",
            P::HiQuality => "HQ",
        }
    }

    /// レーン名。同じ短いラベルを使う LFO / エンベロープ / サイドチェインを区別する。
    #[must_use]
    pub fn lane_label(self) -> &'static str {
        match self {
            P::DjControl => "DJ Control",
            P::Pitch => "Vowel Pitch",
            P::LfoAmt => "LFO Amt",
            P::LfoMode => "LFO Mode",
            P::LfoHz => "LFO Rate (Hz)",
            P::LfoTime => "LFO Time",
            P::LfoDiv => "LFO Rate (Synced)",
            P::LfoSixteenths => "LFO Rate (16th)",
            P::LfoWave => "LFO Wave",
            P::LfoMorph => "LFO Morph",
            P::LfoSmooth => "LFO Smooth",
            P::LfoStereo => "LFO Stereo",
            P::LfoPhase => "LFO Phase",
            P::LfoSpin => "LFO Spin",
            P::LfoOffset => "LFO Offset",
            P::LfoQuantize => "LFO Quantize",
            P::LfoSteps => "LFO Steps",
            P::LfoShRate => "LFO S&H Rate",
            P::EnvAmt => "Env Amt",
            P::EnvAttack => "Env Attack",
            P::EnvRelease => "Env Release",
            P::EnvHold => "Env Hold",
            P::EnvSh => "Env S&H",
            P::EnvShRate => "Env S&H Rate",
            P::ScGain => "SC Gain",
            P::ScMix => "SC Mix",
            P::ScFilter => "SC Filter",
            P::ScKind => "SC Filter Type",
            P::ScFreq => "SC Filter Freq",
            P::ScQ => "SC Filter Q",
            P::ScFilterGain => "SC Filter Gain",
            P::ScMono => "SC Mono",
            P::HiQuality => "Hi-Quality",
            _ => self.label(),
        }
    }

    /// 段階式の表示ラベル (`Some` = 段階式)。
    #[must_use]
    pub fn step_labels(self) -> Option<&'static [&'static str]> {
        match self {
            P::Kind => Some(FilterKind::LABELS),
            P::Slope => Some(FilterSlope::LABELS),
            P::Circuit => Some(FilterCircuit::LABELS),
            P::LfoMode => Some(LfoTimeMode::LABELS),
            P::LfoDiv => Some(LfoDiv::LABELS),
            P::LfoWave => Some(LfoWave::LABELS),
            P::LfoStereo => Some(LfoStereo::LABELS),
            P::LfoQuantize => Some(LfoQuantize::LABELS),
            P::LfoShRate | P::EnvShRate => Some(&DelayDiv::LABELS),
            P::ScKind => Some(ScFilterKind::LABELS),
            _ => None,
        }
    }

    /// 0 を中心に左右へ振れる値か。
    #[must_use]
    pub fn is_bipolar(self) -> bool {
        matches!(self, P::DjControl | P::Pitch | P::LfoMorph | P::EnvAmt | P::ScGain | P::ScFilterGain)
    }
}

impl LfoDiv {
    /// 拍の長さ。
    #[must_use]
    pub fn beats(self, kind: NoteKind) -> f64 {
        let (div, bars) = match self {
            Self::D64 => (64, 1.0),
            Self::D32 => (32, 1.0),
            Self::D16 => (16, 1.0),
            Self::D8 => (8, 1.0),
            Self::D4 => (4, 1.0),
            Self::D2 => (2, 1.0),
            Self::D1 => (1, 1.0),
            Self::B2 => (1, 2.0),
            Self::B4 => (1, 4.0),
            Self::B8 => (1, 8.0),
        };
        NoteValue::new(div, kind).beats() * bars
    }
}

/// Auto Filter の値。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Encode, Decode)]
#[serde(default)]
pub struct AutoFilterSettings {
    pub kind: FilterKind,
    pub slope: FilterSlope,
    pub circuit: FilterCircuit,
    pub freq_hz: f32,
    pub res_pct: f32,
    pub morph_pct: f32,
    pub dj_pct: f32,
    pub pitch_st: f32,
    pub formant_pct: f32,
    pub drive_pct: f32,
    pub lfo_amt_pct: f32,
    pub lfo_mode: LfoTimeMode,
    pub lfo_hz: f32,
    pub lfo_secs: f32,
    pub lfo_div: LfoDiv,
    pub lfo_sixteenths: f32,
    pub lfo_wave: LfoWave,
    pub lfo_morph_pct: f32,
    pub lfo_smooth_pct: f32,
    pub lfo_stereo: LfoStereo,
    pub lfo_phase_deg: f32,
    pub lfo_spin_pct: f32,
    pub lfo_offset_deg: f32,
    pub lfo_quantize: LfoQuantize,
    pub lfo_steps: f32,
    pub lfo_sh_rate: DelayDiv,
    pub env_amt_pct: f32,
    pub env_attack_ms: f32,
    pub env_release_ms: f32,
    pub env_hold: bool,
    pub env_sh: bool,
    pub env_sh_rate: DelayDiv,
    pub sc_gain_db: f32,
    pub sc_mix_pct: f32,
    pub sc_filter: bool,
    pub sc_kind: ScFilterKind,
    pub sc_freq_hz: f32,
    pub sc_q: f32,
    pub sc_filter_gain_db: f32,
    pub sc_mono: bool,
    pub clip: bool,
    pub output_db: f32,
    pub mix_pct: f32,
    pub hi_quality: bool,
}

impl Default for AutoFilterSettings {
    /// 挿しただけでは音がほとんど変わらない値 (Live の工場出荷値は公開されていない)。
    fn default() -> Self {
        Self {
            kind: FilterKind::LowPass,
            slope: FilterSlope::Db24,
            circuit: FilterCircuit::Svf,
            freq_hz: 12_500.0,
            res_pct: 0.0,
            morph_pct: 0.0,
            dj_pct: 0.0,
            pitch_st: 0.0,
            formant_pct: 0.0,
            drive_pct: 0.0,
            lfo_amt_pct: 0.0,
            lfo_mode: LfoTimeMode::Rate,
            lfo_hz: 0.25,
            lfo_secs: 4.0,
            lfo_div: LfoDiv::D1,
            lfo_sixteenths: 16.0,
            lfo_wave: LfoWave::Sine,
            lfo_morph_pct: 0.0,
            lfo_smooth_pct: 0.0,
            lfo_stereo: LfoStereo::Phase,
            lfo_phase_deg: 180.0,
            lfo_spin_pct: 0.0,
            lfo_offset_deg: 0.0,
            lfo_quantize: LfoQuantize::None,
            lfo_steps: 8.0,
            lfo_sh_rate: DelayDiv::D16,
            env_amt_pct: 0.0,
            env_attack_ms: 7.0,
            env_release_ms: 150.0,
            env_hold: false,
            env_sh: false,
            env_sh_rate: DelayDiv::D16,
            sc_gain_db: 0.0,
            sc_mix_pct: 100.0,
            sc_filter: false,
            sc_kind: ScFilterKind::HighPass,
            sc_freq_hz: 200.0,
            sc_q: 0.71,
            sc_filter_gain_db: 0.0,
            sc_mono: true,
            clip: false,
            output_db: 0.0,
            mix_pct: 100.0,
            hi_quality: false,
        }
    }
}

impl AutoFilterSettings {
    /// 連続値の住所とフィールド。
    fn continuous(&mut self, p: AutoFilterParam) -> Option<&mut f32> {
        Some(match p {
            P::Freq => &mut self.freq_hz,
            P::Res => &mut self.res_pct,
            P::Morph => &mut self.morph_pct,
            P::DjControl => &mut self.dj_pct,
            P::Pitch => &mut self.pitch_st,
            P::Formant => &mut self.formant_pct,
            P::Drive => &mut self.drive_pct,
            P::LfoAmt => &mut self.lfo_amt_pct,
            P::LfoHz => &mut self.lfo_hz,
            P::LfoTime => &mut self.lfo_secs,
            P::LfoSixteenths => &mut self.lfo_sixteenths,
            P::LfoMorph => &mut self.lfo_morph_pct,
            P::LfoSmooth => &mut self.lfo_smooth_pct,
            P::LfoPhase => &mut self.lfo_phase_deg,
            P::LfoSpin => &mut self.lfo_spin_pct,
            P::LfoOffset => &mut self.lfo_offset_deg,
            P::LfoSteps => &mut self.lfo_steps,
            P::EnvAmt => &mut self.env_amt_pct,
            P::EnvAttack => &mut self.env_attack_ms,
            P::EnvRelease => &mut self.env_release_ms,
            P::ScGain => &mut self.sc_gain_db,
            P::ScMix => &mut self.sc_mix_pct,
            P::ScFreq => &mut self.sc_freq_hz,
            P::ScQ => &mut self.sc_q,
            P::ScFilterGain => &mut self.sc_filter_gain_db,
            P::Output => &mut self.output_db,
            P::Mix => &mut self.mix_pct,
            _ => return None,
        })
    }

    /// 住所 → plain 値 (段階式は段の index、ON/OFF は 1.0 / 0.0)。
    #[must_use]
    pub fn param(&self, p: AutoFilterParam) -> f32 {
        let on = |v: bool| f32::from(u8::from(v));
        match p {
            P::Kind => index_of(FilterKind::ALL, self.kind),
            P::Slope => index_of(FilterSlope::ALL, self.slope),
            P::Circuit => index_of(FilterCircuit::ALL, self.circuit),
            P::LfoMode => index_of(LfoTimeMode::ALL, self.lfo_mode),
            P::LfoDiv => index_of(LfoDiv::ALL, self.lfo_div),
            P::LfoWave => index_of(LfoWave::ALL, self.lfo_wave),
            P::LfoStereo => index_of(LfoStereo::ALL, self.lfo_stereo),
            P::LfoQuantize => index_of(LfoQuantize::ALL, self.lfo_quantize),
            P::LfoShRate => index_of(&DelayDiv::ALL, self.lfo_sh_rate),
            P::EnvShRate => index_of(&DelayDiv::ALL, self.env_sh_rate),
            P::ScKind => index_of(ScFilterKind::ALL, self.sc_kind),
            P::EnvHold => on(self.env_hold),
            P::EnvSh => on(self.env_sh),
            P::ScFilter => on(self.sc_filter),
            P::ScMono => on(self.sc_mono),
            P::Clip => on(self.clip),
            P::HiQuality => on(self.hi_quality),
            _ => {
                let mut copy = *self;
                copy.continuous(p).map_or(0.0, |v| *v)
            }
        }
    }

    /// 住所へ書く (`v` は値域へクランプ済み・有限であること)。段階式は最寄りの段へ丸める。
    /// 戻り値 = 実際に変わったか。
    pub(super) fn write(&mut self, p: AutoFilterParam, v: f32) -> bool {
        let before = *self;
        match p {
            P::Kind => self.kind = nearest(FilterKind::ALL, v),
            P::Slope => self.slope = nearest(FilterSlope::ALL, v),
            P::Circuit => self.circuit = nearest(FilterCircuit::ALL, v),
            P::LfoMode => self.lfo_mode = nearest(LfoTimeMode::ALL, v),
            P::LfoDiv => self.lfo_div = nearest(LfoDiv::ALL, v),
            P::LfoWave => self.lfo_wave = nearest(LfoWave::ALL, v),
            P::LfoStereo => self.lfo_stereo = nearest(LfoStereo::ALL, v),
            P::LfoQuantize => self.lfo_quantize = nearest(LfoQuantize::ALL, v),
            P::LfoShRate => self.lfo_sh_rate = nearest(&DelayDiv::ALL, v),
            P::EnvShRate => self.env_sh_rate = nearest(&DelayDiv::ALL, v),
            P::ScKind => self.sc_kind = nearest(ScFilterKind::ALL, v),
            P::EnvHold => self.env_hold = v >= 0.5,
            P::EnvSh => self.env_sh = v >= 0.5,
            P::ScFilter => self.sc_filter = v >= 0.5,
            P::ScMono => self.sc_mono = v >= 0.5,
            P::Clip => self.clip = v >= 0.5,
            P::HiQuality => self.hi_quality = v >= 0.5,
            _ => {
                if let Some(slot) = self.continuous(p) {
                    *slot = v;
                }
            }
        }
        *self != before
    }

    /// フィールド単位の値域回復。冪等。
    pub fn sanitize(&mut self) {
        let d = Self::default();
        for id in super::super::NativeParamId::all_of(super::NativeKind::AutoFilter) {
            let super::super::NativeParamId::AutoFilter(p) = *id else { continue };
            if let Some(slot) = self.continuous(p) {
                *slot = if slot.is_finite() { p.range().clamp(*slot) } else { d.param(p) };
            }
        }
    }

    /// 実際に効く傾き (その種類が選べない傾きは 12 か 24 dB に丸める)。値は選んだまま残し、種類を戻せば元の傾きで鳴る。
    #[must_use]
    pub fn effective_slope(&self) -> FilterSlope {
        let slopes = self.kind.slopes();
        match self.slope {
            s if slopes.is_empty() || slopes.contains(&s) => s,
            FilterSlope::Db6 => FilterSlope::Db12,
            _ => FilterSlope::Db24,
        }
    }

    /// 右の LFO が左と違う速さで回るか (乱数の波形では効かない)。
    #[must_use]
    pub fn lfo_spins(&self) -> bool {
        self.lfo_stereo == LfoStereo::Spin && !self.lfo_wave.is_random()
    }

    /// LFO の速さとして今効く値の住所。
    #[must_use]
    pub fn lfo_rate_param(&self) -> AutoFilterParam {
        match self.lfo_mode {
            LfoTimeMode::Rate => P::LfoHz,
            LfoTimeMode::Time => P::LfoTime,
            LfoTimeMode::Synced | LfoTimeMode::Triplet | LfoTimeMode::Dotted => P::LfoDiv,
            LfoTimeMode::Sixteenth => P::LfoSixteenths,
        }
    }

    /// LFO の 1 周の拍数。拍に合わせない速さなら `None` ([`Self::lfo_free_hz`])。
    #[must_use]
    pub fn lfo_beats(&self) -> Option<f64> {
        let kind = match self.lfo_mode {
            LfoTimeMode::Rate | LfoTimeMode::Time => return None,
            LfoTimeMode::Sixteenth => {
                let sixteenth = NoteValue::new(16, NoteKind::Straight).beats();
                return Some(sixteenth * f64::from(self.lfo_sixteenths.round().max(1.0)));
            }
            LfoTimeMode::Synced => NoteKind::Straight,
            LfoTimeMode::Triplet => NoteKind::Triplet,
            LfoTimeMode::Dotted => NoteKind::Dotted,
        };
        Some(self.lfo_div.beats(kind))
    }

    /// 拍に合わせない LFO の速さ (Hz)。
    #[must_use]
    pub fn lfo_free_hz(&self) -> f64 {
        match self.lfo_mode {
            LfoTimeMode::Time => 1.0 / f64::from(self.lfo_secs.max(1e-3)),
            _ => f64::from(self.lfo_hz),
        }
    }
}
