//! VST3 plugin discovery.
//!
//! The VST3 SDK specifies that plugins ship as bundles — directories with a
//! `.vst3` extension containing the actual shared object inside a
//! platform-specific subfolder (`Contents/x86_64-linux/<name>.so`).
//!
//! Beyond path discovery, [`scan_vst3_classes`] loads each `.vst3` DSO just
//! long enough to enumerate its factory (`countClasses` / `getClassInfo`
//! / `getClassInfo2`) so the plugin database can offer each Audio Module
//! Class as its own picker entry — mirroring how CLAP exposes multiple
//! descriptors inside a single `.clap` file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use vst3::Steinberg::{IPluginFactory2, IPluginFactory2Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2, TUID, kResultOk};

/// Discovered VST3 entry: the folder/file the user sees plus the actual
/// DSO libloading should load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3Entry {
    /// The `.vst3` bundle directory (or a bare DSO file).
    /// This is what gets persisted in `PluginEntry.path` so projects stay
    /// portable across machines that happen to keep the same bundle name.
    pub bundle_path: PathBuf,
    /// Absolute path to the DSO inside the bundle (or equal to
    /// `bundle_path` when that is the DSO file itself).
    pub dso_path: PathBuf,
}

/// Re-entry safety upper bound for the directory recursion. VST3 install
/// trees are vendor/category-deep but flat; 8 absorbs symlink loops without
/// imposing a real limit.
const MAX_DEPTH: u8 = 8;

/// Scans **every** VST3 location the spec defines — user, global and
/// application, in that priority order (see [`crate::plugin_paths::vst3_search_roots`]).
///
/// Each root is walked **recursively** for `.vst3` entries (vendor
/// subfolders are standard per the VST3 SDK, e.g.
/// `~/.vst3/Steinberg/HALion 7.vst3`) and each one's DSO path is resolved.
/// The `.vst3` bundle itself is treated as a leaf — we don't recurse into
/// `Contents/x86_64-linux/` because that's the bundle internals, not a search
/// path. Individual unresolvable entries are logged and skipped.
///
/// Roots that don't exist are not an error; a root that exists but can't be
/// read is logged and skipped, so "not installed" and "couldn't look" stay
/// distinguishable.
///
/// 並びは探す順 (root の順、その中はパスの順)。同じ class をどれから使うかがこの順で決まる ([`first_of_each_class`])。
pub fn scan_system_vst3_directory() -> Result<Vec<Vst3Entry>> {
    let roots = crate::plugin_paths::vst3_search_roots();
    if roots.is_empty() {
        tracing::info!("no VST3 search root exists on this machine");
        return Ok(Vec::new());
    }
    let mut plugins = Vec::new();
    for root in &roots {
        match scan_directory(root) {
            Ok(found) => plugins.extend(found),
            Err(e) => tracing::warn!(
                error = ?e,
                path = %root.display(),
                "VST3 search root scan failed, skipping"
            ),
        }
    }
    Ok(plugins)
}

fn scan_directory(dir: &Path) -> Result<Vec<Vst3Entry>> {
    let mut plugins = Vec::new();
    walk(dir, &mut plugins, 0)?;
    plugins.sort_by(|a, b| a.bundle_path.cmp(&b.bundle_path));
    Ok(plugins)
}

fn walk(dir: &Path, out: &mut Vec<Vst3Entry>, depth: u8) -> Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("reading directory {}", dir.display()))?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "vst3") {
            // bundle (file or dir) は leaf として処理。 中の Contents/… には入らない
            match resolve_vst3_dso(&path) {
                Ok(dso) => out.push(Vst3Entry {
                    bundle_path: path,
                    dso_path: dso,
                }),
                Err(e) => {
                    tracing::warn!(
                        error = ?e,
                        path = %path.display(),
                        "VST3 entry unresolved, skipping"
                    );
                }
            }
            continue;
        }
        // symlink は辿って見る (`DirEntry::file_type` は辿らない。nix の profile や stow の vendor フォルダ)。
        if std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            // 非 .vst3 のサブディレクトリは vendor/category folder の
            // 可能性。 再帰して中の .vst3 を拾う。
            if let Err(e) = walk(&path, out, depth + 1) {
                tracing::warn!(
                    error = ?e,
                    path = %path.display(),
                    "VST3 subdirectory scan failed, skipping"
                );
            }
        }
    }
    Ok(())
}

/// bundle の中の DSO の拡張子。
const BUNDLE_BINARY_EXT: &str = ".so";

/// bundle の `Contents/` の下の、この CPU 用のディレクトリ名。
fn bundle_arch_dir() -> String {
    format!("{}-linux", std::env::consts::ARCH)
}

/// Returns the actual DSO path for the given `.vst3` bundle.
///
/// Bundle layout (SDK `hosting/module_linux.cpp`): `<name>.vst3/Contents/<uname -m>-linux/<name>.so`
/// (x86_64 なら `x86_64-linux`。`std::env::consts::ARCH` は `uname -m` と同じ綴り)。
/// A plain file is taken to be the DSO itself.
pub fn resolve_vst3_dso(path: &Path) -> Result<PathBuf> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?;
    if meta.is_file() {
        return Ok(path.to_path_buf());
    }
    anyhow::ensure!(
        meta.is_dir(),
        "{} is neither a DSO file nor a bundle directory",
        path.display()
    );
    let Some(stem) = path.file_stem() else {
        anyhow::bail!("bundle {} has no file stem", path.display());
    };
    let mut dso = stem.to_os_string();
    dso.push(BUNDLE_BINARY_EXT);
    let candidate = path.join("Contents").join(bundle_arch_dir()).join(&dso);
    anyhow::ensure!(
        candidate.exists(),
        "expected {} inside VST3 bundle {} but did not find it",
        candidate.display(),
        path.display()
    );
    Ok(candidate)
}

/// One Audio Module Class discovered inside a VST3 bundle. Populated by
/// [`scan_vst3_classes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3ClassEntry {
    /// The `.vst3` bundle (or bare DSO file) the class lives in.
    pub bundle_path: PathBuf,
    /// 32-hex-digit form of the class CID. Stable across machines;
    /// persisted in `PluginEntry.id` and used at load time to pick the
    /// right descriptor.
    pub cid_hex: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    /// Pipe-separated subCategories from `PClassInfo2`, e.g. "Fx|Distortion".
    /// Empty when the factory only exposes `IPluginFactory` (PClassInfo).
    pub subcategories: String,
    /// Zero-based index within the factory's class list — informational
    /// only; we always load by CID.
    pub descriptor_index: u32,
    /// (r.md #5 ARA2) Whether a paired `ARA::IMainFactory` class (same name)
    /// exists in this binary — i.e. the plug-in supports ARA.
    pub is_ara: bool,
}

impl Vst3ClassEntry {
    /// Derives daw_gui picker `features` from VST3 `subcategories`. Maps
    /// VST3's "Instrument" / "Fx" to CLAP-flavoured tags so the existing
    /// picker filter (`instrument` / `audio-effect` / `note-effect`) keeps
    /// working without a format-aware rewrite.
    pub fn features(&self) -> Vec<String> {
        let mut out = Vec::new();
        let lower = self.subcategories.to_ascii_lowercase();
        if lower.split('|').any(|s| s == "instrument") {
            out.push("instrument".into());
        } else {
            // Default anything non-instrument (Fx, Spatial, Dynamics, etc.)
            // to the audio-effect bucket so the picker's effect filter
            // catches it.
            out.push("audio-effect".into());
        }
        if self.is_ara {
            // r.md #5: VST3 exposes no feature list, so normalise ARA support to
            // the same tag CLAP uses (`ara:supported`) — `PluginEntry::is_ara`
            // then derives uniformly for both formats.
            out.push("ara:supported".into());
        }
        out
    }
}

/// Scans every `.vst3` under the system VST3 directory, loads each one
/// briefly to enumerate its factory, and returns a flat list of Audio
/// Module Class entries. Failures for individual files are logged and
/// skipped (so one broken plugin doesn't hide the rest of the library).
pub fn scan_vst3_classes() -> Result<Vec<Vst3ClassEntry>> {
    let entries = scan_system_vst3_directory()?;
    let mut out = Vec::new();
    for entry in entries {
        match scan_one_vst3_file(&entry.bundle_path, &entry.dso_path) {
            Ok(mut classes) => {
                tracing::info!(
                    path = %entry.bundle_path.display(),
                    count = classes.len(),
                    "scanned VST3 bundle"
                );
                out.append(&mut classes);
            }
            Err(e) => {
                tracing::warn!(error = ?e, path = %entry.bundle_path.display(), "VST3 scan failed, skipping");
            }
        }
    }
    Ok(first_of_each_class(out))
}

/// 同じ class は、先に見つけた 1 つだけを使う (VST3 Developer Portal「Plug-in Locations」: 「First found plug-in (for a given
/// Processor UID) has to be used.」)。
fn first_of_each_class(classes: Vec<Vst3ClassEntry>) -> Vec<Vst3ClassEntry> {
    let mut used: HashMap<String, PathBuf> = HashMap::new();
    let mut out = Vec::with_capacity(classes.len());
    for class in classes {
        if let Some(first) = used.get(&class.cid_hex) {
            tracing::info!(name = %class.name, used = %first.display(), hidden = %class.bundle_path.display(), "same VST3 class found twice");
            continue;
        }
        used.insert(class.cid_hex.clone(), class.bundle_path.clone());
        out.push(class);
    }
    out
}

fn scan_one_vst3_file(bundle_path: &Path, dso_path: &Path) -> Result<Vec<Vst3ClassEntry>> {
    // module entry / exit は本読み込みと同じ口 (`module_cache::Vst3Dso`)。
    let dso = crate::module_cache::Vst3Dso::open(dso_path)?;

    let result = (|| -> Result<Vec<Vst3ClassEntry>> {
        let factory = dso.factory()?;
        let factory2 = factory.cast::<IPluginFactory2>();

        let count = unsafe { factory.countClasses() };
        // A malformed/hostile factory could report an absurd class count;
        // cap the pre-allocation so we don't trigger an allocation bomb.
        const MAX_CLASSES: i32 = 4096;
        let mut out = Vec::with_capacity(count.clamp(0, MAX_CLASSES) as usize);

        // (r.md #5 ARA2) First pass: collect the names of `ARA::IMainFactory`
        // classes. Their presence means the binary supports ARA; ARAVST3.h pairs
        // the main factory to the audio-module class of the same name.
        let mut ara_class_names: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for i in 0..count {
            let mut info = std::mem::MaybeUninit::<PClassInfo>::zeroed();
            if unsafe { factory.getClassInfo(i, info.as_mut_ptr()) } != kResultOk {
                continue;
            }
            let info = unsafe { info.assume_init() };
            if c_array_to_string(&info.category) == crate::ara::vst3_ara::K_ARA_MAIN_FACTORY_CLASS {
                ara_class_names.insert(c_array_to_string(&info.name));
            }
        }

        for i in 0..count {
            let mut info = std::mem::MaybeUninit::<PClassInfo>::zeroed();
            let res = unsafe { factory.getClassInfo(i, info.as_mut_ptr()) };
            if res != kResultOk {
                continue;
            }
            let info = unsafe { info.assume_init() };
            let category = c_array_to_string(&info.category);
            if category != "Audio Module Class" {
                continue;
            }
            let name = c_array_to_string(&info.name);
            let cid_hex = tuid_to_hex(&info.cid);

            let (vendor, version, subcategories) = if let Some(f2) = factory2.as_ref() {
                let mut info2 = std::mem::MaybeUninit::<PClassInfo2>::zeroed();
                let res2 = unsafe { f2.getClassInfo2(i, info2.as_mut_ptr()) };
                if res2 == kResultOk {
                    let info2 = unsafe { info2.assume_init() };
                    (
                        c_array_to_string(&info2.vendor),
                        c_array_to_string(&info2.version),
                        c_array_to_string(&info2.subCategories),
                    )
                } else {
                    (String::new(), String::new(), String::new())
                }
            } else {
                (String::new(), String::new(), String::new())
            };

            let is_ara = ara_class_names.contains(&name);
            out.push(Vst3ClassEntry {
                bundle_path: bundle_path.to_path_buf(),
                cid_hex,
                name,
                vendor,
                version,
                subcategories,
                descriptor_index: i as u32,
                is_ara,
            });
        }
        Ok(out)
    })();

    // The factory ComPtr is dropped at the closure's scope end above, before
    // `dso` runs the module exit and unloads (dso drops here). A panic inside
    // the closure unwinds the ComPtr first too, so the exit is still ordered
    // correctly on the panic path.
    result
}

/// Decode a NUL-terminated VST3 `c_char` name buffer into a `String`.
/// Shared SSoT — `daw_plugin_host` re-uses this so scan-side and load-side
/// string decoding can't drift.
pub fn c_array_to_string(buf: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `String128` ([TChar; 128] = u16 array) を Rust String に (最初の NUL まで)。
pub fn utf16_buf_to_string<const N: usize>(buf: &[u16; N]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(N);
    String::from_utf16_lossy(&buf[..end])
}

/// Format a VST3 class id (`TUID`) as uppercase hex. Shared SSoT — scan-side
/// (writes `cid_hex` to the plugin DB) and load-side (`daw_plugin_host`,
/// matches against it) MUST produce identical hex, so both call this.
pub fn tuid_to_hex(tuid: &TUID) -> String {
    let mut s = String::with_capacity(32);
    for b in tuid {
        s.push_str(&format!("{:02X}", *b as u8));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn resolves_bare_dso_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("bare.vst3");
        std::fs::write(&path, b"").unwrap();
        assert_eq!(resolve_vst3_dso(&path).unwrap(), path);
    }

    #[test]
    fn resolves_bundle_layout() {
        let dir = tempdir().unwrap();
        let bundle = dir.path().join("foo.vst3");
        let dso_dir = bundle.join("Contents").join(bundle_arch_dir());
        std::fs::create_dir_all(&dso_dir).unwrap();
        let dso = dso_dir.join(format!("foo{BUNDLE_BINARY_EXT}"));
        std::fs::write(&dso, b"").unwrap();
        assert_eq!(resolve_vst3_dso(&bundle).unwrap(), dso);
    }

    #[test]
    fn missing_bundle_dso_errors() {
        let dir = tempdir().unwrap();
        let bundle = dir.path().join("broken.vst3");
        std::fs::create_dir_all(bundle.join("Contents").join(bundle_arch_dir())).unwrap();
        assert!(resolve_vst3_dso(&bundle).is_err());
    }

    /// 0 件の root を walk する基本テスト。
    #[test]
    fn walk_empty_dir_yields_nothing() {
        let dir = tempdir().unwrap();
        assert!(scan_directory(dir.path()).unwrap().is_empty());
    }

    /// vendor subfolder 内の .vst3 bundle が拾えることを検証 (本修正の主目的)。
    #[test]
    fn walk_recurses_into_vendor_subfolder() {
        let dir = tempdir().unwrap();
        let vendor = dir.path().join("Steinberg");
        let bundle = vendor.join("HALion.vst3");
        let dso_dir = bundle.join("Contents").join(bundle_arch_dir());
        std::fs::create_dir_all(&dso_dir).unwrap();
        std::fs::write(dso_dir.join(format!("HALion{BUNDLE_BINARY_EXT}")), b"").unwrap();
        let v = scan_directory(dir.path()).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].bundle_path, bundle);
    }

    /// .vst3 bundle 内の `Contents/` 等には再帰しない (内部ファイルを別 entry
    /// として誤検出しないこと)。
    #[test]
    fn walk_does_not_recurse_into_vst3_bundle() {
        let dir = tempdir().unwrap();
        let bundle = dir.path().join("foo.vst3");
        let dso_dir = bundle.join("Contents").join(bundle_arch_dir());
        std::fs::create_dir_all(&dso_dir).unwrap();
        std::fs::write(dso_dir.join(format!("foo{BUNDLE_BINARY_EXT}")), b"").unwrap();
        // walk は bundle に入らないので、 検出される entry は bundle 自体の 1 つだけ。
        let v = scan_directory(dir.path()).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].bundle_path, bundle);
    }
}
