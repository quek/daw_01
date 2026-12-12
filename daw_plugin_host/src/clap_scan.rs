use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Re-entry safety upper bound for the directory recursion. CLAP install
/// trees are flat (1-2 levels of vendor folder); 8 absorbs symlink loops
/// without imposing a real limit.
const MAX_DEPTH: u8 = 8;

/// Enumerates CLAP plugins in **every** location CLAP's `entry.h` defines
/// (see [`crate::plugin_paths`] for the verbatim spec text): the system-wide
/// and per-user Common Files trees, plus everything listed in the
/// `CLAP_PATH` environment variable — which the spec makes a host's
/// obligation ("a CLAP host **must** query the environment for a CLAP_PATH
/// variable"), not a suggestion.
///
/// **Recurses into subdirectories** (vendor folders are common, e.g.
/// `…\CLAP\Surge XT\Surge XT.clap`). Per CLAP entry.h hosts *should*
/// recursively scan the standard locations.
///
/// Roots that don't exist are not an error — they simply aren't installed.
/// A root that exists but can't be read *is* reported (logged and skipped)
/// so "no plugins" and "couldn't look" stay distinguishable.
pub fn scan_system_clap_directory() -> Result<Vec<PathBuf>> {
    let roots = crate::plugin_paths::clap_search_roots();
    if roots.is_empty() {
        tracing::info!("no CLAP search root exists on this machine");
        return Ok(Vec::new());
    }
    let mut plugins = Vec::new();
    for root in &roots {
        match scan_directory(root) {
            Ok(found) => plugins.extend(found),
            Err(e) => tracing::warn!(
                error = ?e,
                path = %root.display(),
                "CLAP search root scan failed, skipping"
            ),
        }
    }
    plugins.sort();
    // 同じ .clap が 2 つのルートから見えるとピッカーに二重登録される。
    // ルートが 1 本だった頃は起きなかったので、 ここで初めて必要になる。
    plugins.dedup();
    Ok(plugins)
}

fn scan_directory(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut plugins = Vec::new();
    walk(dir, &mut plugins, 0)?;
    plugins.sort();
    Ok(plugins)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: u8) -> Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("reading directory {}", dir.display()))?;
    for entry in entries {
        let path = entry?.path();
        // symlink は辿って見る (`DirEntry::file_type` は辿らない)。nix の profile や stow で入れた `.clap` /
        // vendor フォルダは symlink。切れた symlink は飛ばす。輪は MAX_DEPTH で止まる。
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_file() && path.extension().is_some_and(|ext| ext == "clap") {
            out.push(path);
        } else if meta.is_dir() {
            // Per-subdir I/O errors (e.g. access denied) shouldn't kill the
            // whole scan; log and continue.
            if let Err(e) = walk(&path, out, depth + 1) {
                tracing::warn!(
                    error = ?e,
                    path = %path.display(),
                    "CLAP subdirectory scan failed, skipping"
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn scan_finds_clap_at_root() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.clap"), b"x").unwrap();
        std::fs::write(dir.path().join("ignored.txt"), b"x").unwrap();
        let v = scan_directory(dir.path()).unwrap();
        assert_eq!(v, vec![dir.path().join("a.clap")]);
    }

    #[test]
    fn scan_recurses_into_vendor_subdir() {
        let dir = tempdir().unwrap();
        let vendor = dir.path().join("VendorX");
        std::fs::create_dir(&vendor).unwrap();
        std::fs::write(vendor.join("p.clap"), b"x").unwrap();
        let v = scan_directory(dir.path()).unwrap();
        assert_eq!(v, vec![vendor.join("p.clap")]);
    }

    #[test]
    fn scan_collects_root_plus_subdir() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("root.clap"), b"x").unwrap();
        let nested = dir.path().join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("nested.clap"), b"x").unwrap();
        let mut v = scan_directory(dir.path()).unwrap();
        v.sort();
        assert_eq!(
            v,
            vec![nested.join("nested.clap"), dir.path().join("root.clap")]
        );
    }

    /// nix の profile (`lib/clap/<名前>.clap` → store の実体) の形。
    #[cfg(unix)]
    #[test]
    fn scan_follows_symlinks() {
        let store = tempdir().unwrap();
        std::fs::write(store.path().join("real.clap"), b"x").unwrap();
        let vendor = store.path().join("vendor");
        std::fs::create_dir(&vendor).unwrap();
        std::fs::write(vendor.join("nested.clap"), b"x").unwrap();
        let dir = tempdir().unwrap();
        std::os::unix::fs::symlink(store.path().join("real.clap"), dir.path().join("link.clap")).unwrap();
        std::os::unix::fs::symlink(&vendor, dir.path().join("vendor")).unwrap();
        std::os::unix::fs::symlink(store.path().join("gone.clap"), dir.path().join("broken.clap")).unwrap();
        let v = scan_directory(dir.path()).unwrap();
        assert_eq!(v, vec![dir.path().join("link.clap"), dir.path().join("vendor").join("nested.clap")]);
    }

    #[test]
    fn scan_ignores_non_clap_files() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.dll"), b"x").unwrap();
        std::fs::write(dir.path().join("b.txt"), b"x").unwrap();
        assert!(scan_directory(dir.path()).unwrap().is_empty());
    }
}
