//! 内蔵 FM シンセの自分の音色の置き場 (`<root>/fm4_presets/<id>.json`)。1 件 1 ファイル。
//!
//! 値は param id ごとに書く。後から増えた param は既定値になり、知らない id は無視する。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use common::fm4;
use common::fm4_presets::Category;
use common::recovery::DocId;
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct File {
    version: u32,
    name: String,
    category: Category,
    values: BTreeMap<u32, f32>,
}

/// 自分の音色 1 つ。`values` の添字 = param id。
#[derive(Debug, Clone, PartialEq)]
pub struct UserPreset {
    pub id: DocId,
    pub name: String,
    pub category: Category,
    pub values: Vec<f32>,
}

/// 自分の音色を全部読む (置き場が無ければ空)。
#[must_use]
pub fn load(dirs: Option<&common::app_dirs::AppDirs>) -> Vec<UserPreset> {
    dirs.map_or_else(Vec::new, |d| list(&d.fm4_presets_dir()))
}

fn path(root: &Path, id: DocId) -> PathBuf {
    root.join(format!("{id}.json"))
}

/// 保存済みの音色 (名前順)。読めないものは飛ばす。
#[must_use]
pub fn list(root: &Path) -> Vec<UserPreset> {
    let Ok(dir) = std::fs::read_dir(root) else { return Vec::new() };
    let ids = dir.flatten().filter_map(|e| DocId::parse(e.file_name().to_str()?.strip_suffix(".json")?));
    let mut out: Vec<UserPreset> = ids
        .filter_map(|id| read(root, id).inspect_err(|e| tracing::warn!(error = %format!("{e:#}"), %id, "unreadable fm4 preset")).ok())
        .collect();
    out.sort_by_cached_key(|p| (p.name.to_lowercase(), p.id.to_string()));
    out
}

fn read(root: &Path, id: DocId) -> Result<UserPreset> {
    let file: File = serde_json::from_slice(&std::fs::read(path(root, id))?)?;
    if file.version > VERSION {
        bail!("新しい版の daw_01 で保存された音色です");
    }
    let values = (0u32..)
        .zip(fm4::params())
        .map(|(i, p)| p.fit(file.values.get(&i).copied().filter(|v| v.is_finite()).unwrap_or(p.default)))
        .collect();
    Ok(UserPreset { id, name: file.name, category: file.category, values })
}

/// 書く (同じ id があれば置き換える)。
pub fn write(root: &Path, preset: &UserPreset) -> Result<()> {
    std::fs::create_dir_all(root).with_context(|| format!("{} を作れません", root.display()))?;
    let file = File {
        version: VERSION,
        name: preset.name.clone(),
        category: preset.category,
        values: (0u32..).zip(preset.values.iter().copied()).collect(),
    };
    common::atomic_file::write_replace(&path(root, preset.id), &serde_json::to_vec_pretty(&file)?).context("音色を書けません")
}

pub fn delete(root: &Path, id: DocId) -> Result<()> {
    let path = path(root, id);
    std::fs::remove_file(&path).with_context(|| format!("{} を消せません", path.display()))
}
