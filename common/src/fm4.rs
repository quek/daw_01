//! 内蔵 4 オペレーター FM シンセ (`builtin://daw_01.fm4`) の **パラメーター表**。
//!
//! 音を出す側 (daw_plugin_host の `builtin/fm4`) と、値を見せる側 (daw_gui) が共有する唯一の定義。
//!
//! 値は `min..=max` の実値で保存・送信し、変調だけが値域の幅に対する割合 (`-1..=1`) で届く (他の plugin と同じ)。
//! 耳に対して線形でないもの (時間・音量) は、値域を `0..=100` にして DSP 側で曲線に写す — つまみ・変調の効きが端に
//! 偏らない。

use crate::protocol::{PluginParamInfo, plugin_param_flags as flags};

/// オペレーター数。
pub const OPS: usize = 4;
/// アルゴリズム数。
pub const ALGORITHMS: usize = 8;

/// 全体のパラメーター (id = 値)。
pub const ALGORITHM: u32 = 0;
pub const FEEDBACK: u32 = 1;
pub const PITCH: u32 = 2;
pub const VOLUME: u32 = 3;
const GLOBALS: usize = 4;

/// オペレーターごとのパラメーター。id は [`op_param`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum OpParam {
    Ratio,
    Fine,
    Detune,
    Level,
    Attack,
    Decay,
    Sustain,
    Release,
    Velocity,
}

impl OpParam {
    pub const ALL: [Self; 9] = [
        Self::Ratio,
        Self::Fine,
        Self::Detune,
        Self::Level,
        Self::Attack,
        Self::Decay,
        Self::Sustain,
        Self::Release,
        Self::Velocity,
    ];
}

/// フィルター (ボイスごと。オペレーターを足した後に掛かる)。
const FILTER: u32 = (GLOBALS + OPS * OpParam::ALL.len()) as u32;
/// 種類 ([`FILTER_TYPES`] の添字)。
pub const FILTER_TYPE: u32 = FILTER;
/// 傾き (0 = 12 dB/oct、1 = 24 dB/oct)。
pub const FILTER_SLOPE: u32 = FILTER + 1;
pub const FILTER_CUTOFF: u32 = FILTER + 2;
pub const FILTER_RESO: u32 = FILTER + 3;
/// エンベロープが Cutoff を動かす量 (Cutoff の目盛)。
pub const FILTER_ENV_AMOUNT: u32 = FILTER + 4;
/// 鍵盤への追従 (100 = 1 オクターブ上の鍵で 1 オクターブ上がる。中心は [`FILTER_KEY_CENTER`])。
pub const FILTER_KEY: u32 = FILTER + 5;
/// 弱く弾いたときにエンベロープの量を減らす割合。
pub const FILTER_VELOCITY: u32 = FILTER + 6;
const FILTER_ATTACK: u32 = FILTER + 7;

/// [`FILTER_TYPE`] の値の名前。
pub const FILTER_TYPES: [&str; 5] = ["Off", "LP", "HP", "BP", "Notch"];
/// 鍵盤への追従の中心 (ここでは追従の量に依らず同じ Cutoff)。
pub const FILTER_KEY_CENTER: u8 = 60;

/// パラメーター総数。id は `0..PARAMS` の連番 (プロジェクトに保存されるので並べ替えない。足すときは末尾)。
pub const PARAMS: usize = FILTER_ATTACK as usize + 4;

/// エンベロープの数 (添字 `0..OPS` = オペレーター、[`FILTER_ENV`] = フィルター)。
pub const ENVS: usize = OPS + 1;
pub const FILTER_ENV: usize = OPS;

/// エンベロープ `env` の `p` (Attack / Decay / Sustain / Release) の id。
#[must_use]
pub const fn env_param(env: usize, p: OpParam) -> u32 {
    if env < OPS { op_param(env, p) } else { FILTER_ATTACK + (p as u32 - OpParam::Attack as u32) }
}

/// [`env_param`] の逆。
#[must_use]
pub fn env_of(id: u32) -> Option<(usize, OpParam)> {
    let stages = [OpParam::Attack, OpParam::Decay, OpParam::Sustain, OpParam::Release];
    match id.checked_sub(FILTER_ATTACK) {
        Some(i) => stages.get(i as usize).map(|p| (FILTER_ENV, *p)),
        None => op_of(id).filter(|(_, p)| stages.contains(p)),
    }
}

/// Cutoff の値 0 の高さ [Hz] と、100 までに上がるオクターブ数 (100 = 20 kHz)。
pub const CUTOFF_MIN_HZ: f32 = 20.0;
pub const CUTOFF_OCTAVES: f32 = 9.965_784;

/// Cutoff の値 → Hz (画面の表示と入力)。
#[must_use]
pub fn cutoff_hz(value: f64) -> f64 {
    f64::from(CUTOFF_MIN_HZ) * (value * 0.01 * f64::from(CUTOFF_OCTAVES)).exp2()
}

/// [`cutoff_hz`] の逆。
#[must_use]
pub fn cutoff_hz_to_value(hz: f64) -> f64 {
    (hz.max(f64::MIN_POSITIVE) / f64::from(CUTOFF_MIN_HZ)).log2() * 100.0 / f64::from(CUTOFF_OCTAVES)
}

/// オペレーター `op` (`0` = OP1) の `p` の id。
#[must_use]
pub const fn op_param(op: usize, p: OpParam) -> u32 {
    (GLOBALS + op * OpParam::ALL.len()) as u32 + p as u32
}

/// [`op_param`] の逆 (全体のパラメーターと範囲外は `None`)。
#[must_use]
pub fn op_of(id: u32) -> Option<(usize, OpParam)> {
    let i = (id as usize).checked_sub(GLOBALS)?;
    let op = i / OpParam::ALL.len();
    (op < OPS).then(|| (op, OpParam::ALL[i % OpParam::ALL.len()]))
}

/// アルゴリズムごとの「オペレーター i を変調する相手」(bit = オペレーター、0 = OP1)。並びは TX81Z / DX21 と同じ。
/// 変調元は必ず自分より後ろの番号 (= 後ろから順に描ける)。
pub const MODULATORS: [[u8; OPS]; ALGORITHMS] = [
    [0b0010, 0b0100, 0b1000, 0], // 4→3→2→1
    [0b0010, 0b1100, 0, 0],      // (3+4)→2→1
    [0b1010, 0b0100, 0, 0],      // (4 + 3→2)→1
    [0b0110, 0, 0b1000, 0],      // (2 + 4→3)→1
    [0b0010, 0, 0b1000, 0],      // 2→1, 4→3
    [0b1000, 0b1000, 0b1000, 0], // 4→(1, 2, 3)
    [0, 0, 0b1000, 0],           // 1, 2, 4→3
    [0, 0, 0, 0],                // 1, 2, 3, 4
];
/// アルゴリズムごとの、音として出るオペレーター。
pub const CARRIERS: [u8; ALGORITHMS] = [0b0001, 0b0001, 0b0001, 0b0001, 0b0101, 0b0111, 0b0111, 0b1111];

/// Attack / Decay / Release の 1 あたり何桁延びるか (0 = 1 ms、100 = 10 秒)。
const TIME_DECADES: f64 = 0.04;

/// Attack / Decay / Release の値 → 秒。attack は 0→1、decay / release は -60 dB までの時間。
#[must_use]
pub fn env_seconds(value: f32) -> f32 {
    // [`env_ms`] と同じ曲線 (下端 1 ms)。音の側は発音中に何度も引くので f32 で計算する。
    0.001 * (value * (TIME_DECADES as f32 * std::f32::consts::LN_10)).exp()
}

/// Attack / Decay / Release の値 → ミリ秒 (画面の表示と入力)。
#[must_use]
pub fn env_ms(value: f64) -> f64 {
    10f64.powf(value * TIME_DECADES)
}

/// [`env_ms`] の逆。
#[must_use]
pub fn env_ms_to_value(ms: f64) -> f64 {
    ms.max(f64::MIN_POSITIVE).log10() / TIME_DECADES
}

/// パラメーター 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Fm4Param {
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    /// 整数だけを取る。
    pub stepped: bool,
    /// ノートごとの変調を受ける (`false` = 全ボイス共通)。
    pub per_note: bool,
}

impl Fm4Param {
    /// `v` を取れる値に収める。
    #[must_use]
    pub fn fit(&self, v: f32) -> f32 {
        let v = v.clamp(self.min, self.max);
        if self.stepped { v.round() } else { v }
    }
}

/// 全パラメーター (添字 = id)。既定値は FM エレピ (アルゴリズム 5 = 2 組の 2 段 FM。片方は比 14 の打鍵音)。
#[must_use]
pub fn params() -> Vec<Fm4Param> {
    let p = |name: String, min, max, default| Fm4Param { name, min, max, default, stepped: false, per_note: true };
    let mut out = vec![
        Fm4Param { stepped: true, per_note: false, ..p("Algorithm".into(), 1.0, ALGORITHMS as f32, 5.0) },
        p("Feedback".into(), 0.0, 100.0, 0.0),
        p("Pitch".into(), -24.0, 24.0, 0.0),
        Fm4Param { per_note: false, ..p("Volume".into(), 0.0, 100.0, 80.0) },
    ];
    // Ratio, Fine, Detune, Level, Attack, Decay, Sustain, Release, Velocity
    const DEFAULTS: [[f32; 9]; OPS] = [
        [1.0, 0.0, 0.0, 100.0, 0.0, 86.0, 0.0, 60.0, 50.0],
        [1.0, 0.0, 0.0, 76.0, 0.0, 78.0, 20.0, 60.0, 70.0],
        [1.0, 0.0, 0.0, 92.0, 0.0, 82.0, 0.0, 60.0, 50.0],
        [14.0, 0.0, 0.0, 70.0, 0.0, 58.0, 0.0, 50.0, 80.0],
    ];
    for (op, d) in DEFAULTS.iter().enumerate() {
        for (kind, &default) in OpParam::ALL.iter().zip(d) {
            let name = format!("OP{} {kind:?}", op + 1);
            out.push(match kind {
                // 0 = 0.5 倍 (下のオクターブ)。
                OpParam::Ratio => Fm4Param { stepped: true, ..p(name, 0.0, 32.0, default) },
                OpParam::Fine => p(name, 0.0, 1.0, default),
                OpParam::Detune => p(name, -50.0, 50.0, default),
                _ => p(name, 0.0, 100.0, default),
            });
        }
    }
    let shared = |name: &str, max, default| Fm4Param { stepped: true, per_note: false, ..p(name.into(), 0.0, max, default) };
    out.extend([
        shared("Filter Type", (FILTER_TYPES.len() - 1) as f32, 0.0),
        shared("Filter Slope", 1.0, 1.0),
        p("Filter Cutoff".into(), 0.0, 100.0, 70.0),
        p("Filter Resonance".into(), 0.0, 100.0, 0.0),
        p("Filter Env".into(), -100.0, 100.0, 0.0),
        p("Filter Key".into(), 0.0, 100.0, 0.0),
        p("Filter Velocity".into(), 0.0, 100.0, 0.0),
        p("Filter Attack".into(), 0.0, 100.0, 0.0),
        p("Filter Decay".into(), 0.0, 100.0, 65.0),
        p("Filter Sustain".into(), 0.0, 100.0, 0.0),
        p("Filter Release".into(), 0.0, 100.0, 60.0),
    ]);
    out
}

/// [`param_infos`] を 1 回だけ作ったもの (添字 = param id)。host の返事を待たずに値域と名前を引く口。
#[must_use]
pub fn param_table() -> &'static [PluginParamInfo] {
    static TABLE: std::sync::LazyLock<Vec<PluginParamInfo>> = std::sync::LazyLock::new(param_infos);
    &TABLE
}

/// host が daw_gui へ送る形。
#[must_use]
pub fn param_infos() -> Vec<PluginParamInfo> {
    params()
        .into_iter()
        .zip(0u32..)
        .map(|(p, id)| PluginParamInfo {
            id,
            name: p.name,
            module: String::new(),
            min_value: f64::from(p.min),
            max_value: f64::from(p.max),
            default_value: f64::from(p.default),
            flags: flags::AUTOMATABLE
                | flags::MODULATABLE
                | if p.stepped { flags::STEPPED } else { 0 }
                | if p.per_note { flags::MODULATABLE_PER_NOTE_ID } else { 0 },
        })
        .collect()
}
