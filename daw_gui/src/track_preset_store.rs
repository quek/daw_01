//! トラックプリセットの置き場 (`<root>/track_presets/<id>/`、`docs/plan_track_preset.md`)。
//!
//! 1 件 = 1 フォルダ。`tracks.daw` は選んだトラックだけの普通のプロジェクトで、版の移行と正規化は
//! `common::project` のものがそのまま効く。素材は `samples/` / `images/` に写しを持つので、元の曲を動かしても
//! 消しても使える。`preset.json` は一覧用の見出し (名前とトラック名)。
//!
//! 書くときは別名のフォルダに全部揃えてから改名するので、途中で落ちても壊れたプリセットは一覧に出ない。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use common::model::{AudioSourcePath, ImageSourcePath, Song, VideoSourcePath};
use common::recovery::DocId;
use serde::{Deserialize, Serialize};

use crate::media_dest::{MediaDest, MediaPool};

const META_FILE: &str = "preset.json";
const PROJECT_FILE: &str = "tracks.daw";
/// 見出しの形式の版 (中身の版は `.daw` が持つ)。
const META_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct Meta {
    version: u32,
    name: String,
    /// 上から順のトラック名。
    tracks: Vec<String>,
}

/// 一覧の 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetEntry {
    pub id: DocId,
    pub name: String,
    pub tracks: Vec<String>,
}

/// 保存済みのプリセット (名前順)。読めないものは飛ばす。
#[must_use]
pub fn list(root: &Path) -> Vec<PresetEntry> {
    let Ok(dir) = std::fs::read_dir(root) else { return Vec::new() };
    let mut out: Vec<PresetEntry> = dir
        .flatten()
        .filter_map(|e| DocId::parse(e.file_name().to_str()?))
        .filter_map(|id| match read_meta(root, id) {
            Ok(meta) => Some(PresetEntry { id, name: meta.name, tracks: meta.tracks }),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), %id, "unreadable track preset");
                None
            }
        })
        .collect();
    out.sort_by_cached_key(|p| (p.name.to_lowercase(), p.id.to_string()));
    out
}

fn read_meta(root: &Path, id: DocId) -> Result<Meta> {
    let meta: Meta = serde_json::from_slice(&std::fs::read(root.join(id.to_string()).join(META_FILE))?)?;
    if meta.version > META_VERSION {
        bail!("新しい版の daw_01 で保存されたプリセットです");
    }
    Ok(meta)
}

fn write_meta(dir: &Path, meta: &Meta) -> Result<()> {
    let json = serde_json::to_vec_pretty(meta)?;
    common::atomic_file::write_replace(&dir.join(META_FILE), &json).context("見出しを書けません")
}

/// `song` (プリセットにするトラックだけの Song) を `name` で保存する。素材は `project_dir` を基準に解いて写す。
/// `replace` は書き終えてから消す (失敗したら前のものが残る)。
pub fn save(root: &Path, name: &str, mut song: Song, project_dir: Option<&Path>, replace: Option<DocId>) -> Result<()> {
    let id = DocId::new();
    let tmp = root.join(format!(".tmp-{id}"));
    let written = write_contents(&tmp, name, &mut song, project_dir)
        .and_then(|()| std::fs::rename(&tmp, root.join(id.to_string())).context("プリセットを置けません"));
    if let Err(e) = written {
        // 自分が作った書きかけだけを片付ける。
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Some(old) = replace {
        delete(root, old)?;
    }
    Ok(())
}

fn write_contents(dir: &Path, name: &str, song: &mut Song, project_dir: Option<&Path>) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("{} を作れません", dir.display()))?;
    // 使っていない中身と素材を落としてから写す。
    song.normalize_for_save();
    copy_media(dir, song, project_dir)?;
    common::project::save_project(dir.join(PROJECT_FILE), song, None)?;
    let tracks = song.tracks.iter().map(|t| t.name.clone()).collect();
    write_meta(dir, &Meta { version: META_VERSION, name: name.to_string(), tracks })
}

/// 素材を全部 `dir` へ写し、パスをその中の相対にする。
fn copy_media(dir: &Path, song: &mut Song, project_dir: Option<&Path>) -> Result<()> {
    let samples = MediaDest::bundle(dir, MediaPool::Samples);
    let images = MediaDest::bundle(dir, MediaPool::Images);
    for s in song.media.audio_sources.values_mut() {
        if let AudioSourcePath::Absolute(p) | AudioSourcePath::ProjectRelative(p) = &s.path {
            s.path = samples.audio_path(&copy_one(&samples, p, project_dir)?);
        }
    }
    for s in song.media.video_sources.values_mut() {
        let (VideoSourcePath::Absolute(p) | VideoSourcePath::ProjectRelative(p)) = &s.path;
        s.path = samples.video_path(&copy_one(&samples, p, project_dir)?);
    }
    for s in song.media.image_sources.values_mut() {
        let (ImageSourcePath::Absolute(p) | ImageSourcePath::ProjectRelative(p)) = &s.path;
        s.path = images.image_path(&copy_one(&images, p, project_dir)?);
    }
    Ok(())
}

/// 1 つ写してファイル名を返す。名前に内容の hash を付けるので、同じ名前の別の素材とぶつからない。
fn copy_one(dest: &MediaDest, path: &Path, project_dir: Option<&Path>) -> Result<String> {
    // 絶対パスなら `join` はそのまま返す。
    let src = project_dir.map_or_else(|| path.to_path_buf(), |d| d.join(path));
    let missing = || format!("素材が見つかりません: {}", src.display());
    let hash = crate::import_audio::file_hash8(&src).with_context(missing)?;
    let hashed = src.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with(&format!("_{hash}")));
    let name = src.file_name().and_then(|s| s.to_str()).filter(|_| hashed).map_or_else(
        || crate::import_audio::content_filename(&src, &hash, "media", "bin"),
        str::to_string,
    );
    crate::import_audio::copy_into_dir(&src, &dest.dir(), &name)
        .with_context(|| format!("素材を写せません: {}", src.display()))?;
    Ok(name)
}

/// プリセットと、その素材の基準フォルダ。
pub fn load(root: &Path, id: DocId) -> Result<(common::project::LoadedProject, PathBuf)> {
    read_meta(root, id)?;
    let dir = root.join(id.to_string());
    let file = dir.join(PROJECT_FILE);
    let loaded = common::project::load_project(&file).with_context(|| file.display().to_string())?;
    Ok((loaded, dir))
}

pub fn rename(root: &Path, id: DocId, name: &str) -> Result<()> {
    let meta = Meta { name: name.to_string(), ..read_meta(root, id)? };
    write_meta(&root.join(id.to_string()), &meta)
}

/// プリセットのフォルダを消す。追加済みの曲は素材の写しを自分で持つので影響しない。
pub fn delete(root: &Path, id: DocId) -> Result<()> {
    let dir = root.join(id.to_string());
    std::fs::remove_dir_all(&dir).with_context(|| format!("{} を消せません", dir.display()))
}
