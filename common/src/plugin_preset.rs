//! 外部プラグインが自分で持つプリセット (ブラウザの「プリセット」)。集めるのは daw_plugin_host の使い捨てプロセス、
//! 読み込むのは daw_plugin_host に載った plugin。

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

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

/// device に読み込んだプリセット。曲には保存しない (読み込んだ後の音は `PluginInstance::state` が持つ)。
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedSound {
    /// 読み込むたびに違う番号。履歴の中の同じ device が、どの音の続きかを見分ける。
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
