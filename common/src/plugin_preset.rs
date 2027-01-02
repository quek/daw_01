//! 外部プラグインが自分で持つプリセット (ブラウザの「プリセット」)。集めるのは daw_plugin_host の使い捨てプロセス、
//! 読み込むのは daw_plugin_host に載った plugin。

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

use crate::plugin_format::PluginFormat;

/// プリセット 1 つの住所。形式ごとに、plugin へ渡す物が違う。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum PresetAddr {
    /// `clap_plugin_preset_load.from_location` の引数。`file` が無ければ plugin の中。
    Clap { file: Option<String>, load_key: Option<String> },
    /// `.vstpreset` のファイル。
    Vst3 { file: String },
    /// `pset:Preset` の URI。
    Lv2 { uri: String },
}

/// 一覧の 1 件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginPreset {
    pub plugin_id: String,
    pub name: String,
    /// 置いてあるフォルダ (外側から)。
    pub folder: Vec<String>,
    pub creator: String,
    /// プラグインの付けた札 ("bass" など)。探すのに使う。
    pub tags: Vec<String>,
    pub addr: PresetAddr,
}

/// device に読み込んだプリセット。ファイルに残すのは住所だけで、番号は開くたびに付け直す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Encode, Decode)]
#[serde(from = "PresetAddr", into = "PresetAddr")]
pub struct LoadedSound {
    /// 読み込むたびに違う番号。同じ device の中身が、どの音の続きかを見分ける (履歴の曲どうしも、host の実体も)。
    pub id: u64,
    pub addr: PresetAddr,
}

impl LoadedSound {
    #[must_use]
    pub fn new(addr: PresetAddr) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self { id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed), addr }
    }
}

impl From<PresetAddr> for LoadedSound {
    fn from(addr: PresetAddr) -> Self {
        Self::new(addr)
    }
}

impl From<LoadedSound> for PresetAddr {
    fn from(sound: LoadedSound) -> Self {
        sound.addr
    }
}

/// `daw_plugin_host` を試聴の音を作るプロセスとして起こす引数。stdin に [`AuditionRequest`] を 1 行ずつ渡すと、stdout に
/// [`AUDITION_MARK`] で始まる [`AuditionDone`] の行を返す (どちらも JSON)。stdin が閉じたら終わる。
pub const AUDITION_MODE: &str = "--audition";
/// 答えの行の印。プラグインやログが stdout に書いた物と見分ける。
pub const AUDITION_MARK: &str = "daw01-audition ";

/// プリセットを読み込んだプラグインで 1 音を鳴らし、`out` に WAV を作る。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditionRequest {
    pub request: u64,
    pub format: PluginFormat,
    /// プラグインのファイル。
    pub path: std::path::PathBuf,
    pub plugin_id: String,
    pub addr: PresetAddr,
    pub key: u8,
    /// アルペジオやディレイの速さ。
    pub bpm: f64,
    pub out: std::path::PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditionDone {
    pub request: u64,
    pub error: Option<AuditionError>,
}

/// 試聴の音を作れなかった理由。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuditionError {
    /// 読み込めたが、音が出なかった。
    Silent,
    Failed(String),
    /// 作っている途中で、プロセスごと落ちた。
    Crashed,
    /// 待っても戻ってこない。
    Hung,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PluginInstance;

    /// 読み込みの済む前に保存しても、プリセットは曲に残る。
    #[test]
    fn a_preset_without_state_survives_saving() {
        let mut device = PluginInstance::new("urn:p".into(), crate::plugin_format::PluginFormat::Lv2);
        let addr = PresetAddr::Lv2 { uri: "urn:x".into() };
        device.take_sound(addr.clone());
        let saved = serde_json::to_string(&device).unwrap();
        let opened: PluginInstance = serde_json::from_str(&saved).unwrap();
        assert_eq!(opened.sound.map(|s| s.addr), Some(addr));
    }
}
