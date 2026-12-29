//! プラグインを探したときに読めなかったファイル。一覧 ([`crate::plugin_db::PluginDatabase`]) と一緒に残し、ファイルが変わるか
//! 「再スキャン」まで読み直さない (落ちる・固まるプラグインに、起動のたびに待たされないように)。

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::plugin_format::PluginFormat;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScanProblem {
    /// 読んでいるプロセスが落ちた。
    Crashed,
    /// 決めた時間のうちに戻ってこなかった。
    Hung,
    /// 読み込みのエラー。
    Failed(String),
}

impl ScanProblem {
    #[must_use]
    pub fn why(&self) -> &'static str {
        match self {
            Self::Crashed => "探す途中で落ちました",
            Self::Hung => "探す途中で固まりました",
            Self::Failed(_) => "探す途中で読み込めませんでした",
        }
    }
}

/// ファイルが入れ替わったかを見分ける印。nix の store では更新時刻がいつも同じなので、symlink の先のパスも見る。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    real: PathBuf,
    len: u64,
    modified_ns: u64,
}

impl FileStamp {
    /// 読めなければ `None`。
    #[must_use]
    pub fn of(file: &Path) -> Option<Self> {
        let real = file.canonicalize().ok()?;
        let meta = std::fs::metadata(&real).ok()?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).unwrap_or_default();
        Some(Self { real, len: meta.len(), modified_ns: u64::try_from(modified.as_nanos()).unwrap_or(u64::MAX) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadablePlugin {
    pub format: PluginFormat,
    /// `.clap` / `.vst3` のパス (`PluginEntry::path` と同じ形)。
    pub path: PathBuf,
    /// 実際に読み込むファイル (VST3 の bundle では中の DSO)。
    pub file: PathBuf,
    pub stamp: Option<FileStamp>,
    pub problem: ScanProblem,
    /// 前は読めていたときの、中のプラグインの id。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
}

impl UnreadablePlugin {
    /// 画面に出す名前 (ファイル名から拡張子を除いたもの)。
    #[must_use]
    pub fn name(&self) -> String {
        self.path.file_stem().unwrap_or(self.path.as_os_str()).to_string_lossy().into_owned()
    }

    /// 読めなかったときから、ファイルが変わっていない。
    #[must_use]
    pub fn is_unchanged(&self) -> bool {
        self.stamp.is_some() && self.stamp == FileStamp::of(&self.file)
    }

    /// 曲が使っている `id` (名前は `name`) のプラグインは、このファイルの中にあるはずか。1 度も読めていなければ中の id が
    /// 分からないので、名前で見る。
    #[must_use]
    pub fn holds(&self, format: PluginFormat, id: &str, name: &str) -> bool {
        self.format == format
            && if self.ids.is_empty() { self.name().eq_ignore_ascii_case(name) } else { self.ids.iter().any(|i| i == id) }
    }
}
