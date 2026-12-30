//! 内蔵の物理モデルのピアノ (`builtin://daw_01.piano`) の **パラメーター表**。
//!
//! 音を出す側 (daw_plugin_host の `builtin/piano`) と、値を見せる側 (daw_gui) が共有する唯一の定義。

use crate::protocol::{PluginParamInfo, plugin_param_flags as flags};

// 弦とハンマーの値 (Hardness / Dynamics / Decay / Unison / Tune) は打鍵のときに読む: 実物と同じく、鳴っている弦の性質は
// 変わらず、つまみや変調は次の打鍵から効く。Release と Noise は打鍵と離鍵のとき、ほかは鳴っている音にもすぐ効く。

/// パラメーターの id。プロジェクトに保存されるので並べ替えない (足すときは末尾)。
pub const VOLUME: u32 = 0;
/// ハンマーのフェルトの硬さ (50 = 基準)。
pub const HARDNESS: u32 = 1;
/// 強弱の幅 (50 = 基準、0 = どの強さでも同じ)。
pub const DYNAMICS: u32 = 2;
/// 弦の減衰の長さ (50 = 基準)。
pub const DECAY: u32 = 3;
/// 鍵を離してから音が止まるまでの長さ (50 = 基準)。
pub const RELEASE: u32 = 4;
/// 1 つの鍵の 2〜3 本の弦の、調律のずれ [cent]。
pub const UNISON: u32 = 5;
/// 響板の響きの割合。
pub const BODY: u32 = 6;
/// 左右の広がり (50 = 基準、0 = モノラル)。
pub const WIDTH: u32 = 7;
/// 全体の高さ [cent]。
pub const TUNE: u32 = 8;
/// 鍵とアクションの雑音 (50 = 基準、0 = 無し)。
pub const NOISE: u32 = 9;
/// 弾いていない弦の共鳴 (50 = 基準、0 = 無し)。
pub const RESONANCE: u32 = 10;

/// パラメーター総数 (id は `0..PARAMS` の連番)。
pub const PARAMS: usize = 11;

/// (名前, 最小, 最大, 既定値, 単位)。添字 = id。
const TABLE: [(&str, f64, f64, f64, &str); PARAMS] = [
    ("Volume", 0.0, 100.0, 80.0, ""),
    ("Hardness", 0.0, 100.0, 50.0, ""),
    ("Dynamics", 0.0, 100.0, 50.0, ""),
    ("Decay", 0.0, 100.0, 50.0, ""),
    ("Release", 0.0, 100.0, 50.0, ""),
    ("Unison", 0.0, 20.0, 0.8, "c"),
    ("Body", 0.0, 100.0, 50.0, "%"),
    ("Width", 0.0, 100.0, 50.0, ""),
    ("Tune", -100.0, 100.0, 0.0, "c"),
    ("Noise", 0.0, 100.0, 50.0, ""),
    ("Resonance", 0.0, 100.0, 50.0, ""),
];

/// 値の単位 (画面の表示)。
#[must_use]
pub fn unit(id: u32) -> &'static str {
    TABLE.get(id as usize).map_or("", |p| p.4)
}

/// 全パラメーター (添字 = id)。
#[must_use]
pub fn param_table() -> &'static [PluginParamInfo] {
    static TABLE_INFO: std::sync::LazyLock<Vec<PluginParamInfo>> = std::sync::LazyLock::new(|| {
        let info = |(id, &(name, min_value, max_value, default_value, _)): (u32, &(&str, f64, f64, f64, &str))| PluginParamInfo {
            id,
            name: name.into(),
            module: String::new(),
            min_value,
            max_value,
            default_value,
            flags: flags::AUTOMATABLE | flags::MODULATABLE,
        };
        (0u32..).zip(&TABLE).map(info).collect()
    });
    &TABLE_INFO
}
