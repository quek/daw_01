//! 外部プラグインが自分で持つプリセットの一覧 (ブラウザの「プリセット」)。集めるのは daw_plugin_host の使い捨てプロセス
//! (`daw_plugin_host::preset_scan`)。前に集めた物を控えておき、次の起動ではすぐに出す。

use std::path::Path;

use common::plugin_preset::PluginPreset;

use crate::browser_index::natural_cmp;

/// 一覧の 1 件と、名前のほかに探す語。
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub preset: PluginPreset,
    pub words: String,
}

/// プラグインごと、フォルダの順、名前の順に並べる。同じ物は 1 つにする。
#[must_use]
pub fn arrange(mut presets: Vec<PluginPreset>) -> Vec<Listed> {
    let folders = |a: &[String], b: &[String]| {
        let first = a.iter().zip(b).map(|(a, b)| natural_cmp(a, b).then_with(|| a.cmp(b))).find(|o| o.is_ne());
        first.unwrap_or_else(|| a.len().cmp(&b.len()))
    };
    presets.sort_by(|a, b| {
        let by_folder = a.plugin_id.cmp(&b.plugin_id).then_with(|| folders(&a.folder, &b.folder));
        by_folder.then_with(|| natural_cmp(&a.name, &b.name))
    });
    let mut seen = std::collections::HashSet::new();
    presets.retain(|p| seen.insert((p.plugin_id.clone(), p.addr.clone())));
    let words = |p: &PluginPreset| [&p.folder.join(" "), &p.creator, &p.tags.join(" ")].map(String::as_str).join(" ");
    presets.into_iter().map(|preset| Listed { words: words(&preset), preset }).collect()
}

/// 控えを読む。無い / 読めないなら `None` (集め直せばよい)。
#[must_use]
pub fn load(path: &Path) -> Option<Vec<PluginPreset>> {
    serde_json::from_slice(&std::fs::read(path).ok()?).inspect_err(|e| tracing::warn!(error = %e, "plugin preset list is unreadable")).ok()
}

pub fn save(path: &Path, presets: &[PluginPreset]) -> anyhow::Result<()> {
    Ok(common::atomic_file::write_replace(path, &serde_json::to_vec(presets)?)?)
}
