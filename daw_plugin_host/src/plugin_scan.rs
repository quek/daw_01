//! プラグインの scan — CLAP/VST3/LV2 の descriptor 列挙 (`--scan-plugins` one-shot モード)。
//!
//! arch-refactor S5-3 で `common::plugin_db` から移設した。DSO 実ロード
//! (`libloading` + `clap-sys` + `vst3`) を要するので plugin-host 側の責務であり、
//! **GUI プロセスは dlopen しない** (daw_gui は `--scan-plugins` サブプロセスを起動して
//! enumerated DB を受け取るだけ、`daw_gui::subprocess::scan_plugins`)。純データ
//! (`PluginDatabase` / `PluginEntry` / `builtin_descriptors`) は `common::plugin_db` に残る。

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap_sys::entry::clap_plugin_entry;
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::version::clap_version_is_compatible;
use libloading::{Library, Symbol};

use common::plugin_db::{PluginDatabase, PluginEntry, builtin_descriptors, first_of_each_vst3_class};
use common::plugin_format::PluginFormat;
use common::unreadable_plugin::{FileStamp, UnreadablePlugin};

use crate::clap_plugin::{c_str_to_string as cstr_to_string, read_feature_list};
use crate::scan_worker::{self, Candidate};

/// システムの CLAP/VST3/LV2 のプラグインを列挙し、builtin と合わせた `PluginDatabase` を返す。CLAP と VST3 は、使い捨ての子で
/// ファイルごとに読む ([`scan_worker`])。読めなかったファイルは一覧に添えて返す。`skip` のファイルは読まない。1 つに待つのは
/// `limit` まで。port 構成は probe しない (`port_probe_version = 0`)。GUI 側 rescan が probe subprocess で上書きする。
pub fn scan_system(skip: &[PathBuf], limit: Duration) -> Result<PluginDatabase> {
    let clap = crate::clap_scan::scan_system_clap_directory()?;
    let clap = clap.into_iter().map(|path| Candidate { format: PluginFormat::Clap, file: path.clone(), path });
    let vst3 = crate::vst3_scan::scan_system_vst3_directory()?;
    let vst3 = vst3.into_iter().map(|e| Candidate { format: PluginFormat::Vst3, path: e.bundle_path, file: e.dso_path });
    let files = clap.chain(vst3).filter(|c| !skip.contains(&c.path)).collect();

    let mut found = Vec::new();
    let mut unreadable = Vec::new();
    for (file, outcome) in scan_worker::read_all::<PluginEntry>(scan_worker::MODE, files, limit)? {
        let Candidate { format, path, file } = file;
        match outcome {
            Ok(entries) => {
                tracing::info!(path = %path.display(), count = entries.len(), "scanned plugin file");
                found.extend(entries);
            }
            Err(problem) => {
                tracing::warn!(path = %path.display(), ?problem, "plugin file could not be read, skipping");
                unreadable.push(UnreadablePlugin { format, path, stamp: FileStamp::of(&file), file, problem, ids: Vec::new() });
            }
        }
    }
    let mut entries = builtin_descriptors();
    entries.extend(first_of_each_vst3_class(found));
    // LV2 は TTL を読むだけ (DSO を読まない)。ポート構成もここで確定する。
    entries.extend(crate::lv2::scan::scan_lv2());

    // scan_system は port を probe しない (GUI の rescan が probe 後に版を立てる)。0 = 未 probe。
    Ok(PluginDatabase::new(entries, Some(now_secs()), 0).with_unreadable(unreadable))
}

/// ファイル 1 つの中のプラグインを列挙する ([`scan_worker`] の子の中で呼ぶ)。
pub(crate) fn read_file(file: &Candidate) -> Result<Vec<PluginEntry>> {
    match file.format {
        PluginFormat::Clap => scan_one_file(&file.path),
        PluginFormat::Vst3 => crate::vst3_scan::scan_one_vst3_file(&file.path, &file.file),
        PluginFormat::Lv2 | PluginFormat::Builtin => anyhow::bail!("{} is not read by file", file.format.as_str()),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 読むためだけに開いた `.clap`。落とすと `deinit` してから外す。
pub(crate) struct ClapFile {
    entry: *const clap_plugin_entry,
    _library: Library,
}

impl ClapFile {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let library = unsafe { Library::new(path) }.with_context(|| format!("failed to load {}", path.display()))?;
        let entry_ptr: *const clap_plugin_entry = unsafe {
            let sym: Symbol<*const clap_plugin_entry> = library.get(b"clap_entry\0").context("missing clap_entry symbol")?;
            *sym
        };
        anyhow::ensure!(!entry_ptr.is_null(), "clap_entry is null");
        let entry = unsafe { &*entry_ptr };
        let version = entry.clap_version;
        anyhow::ensure!(
            clap_version_is_compatible(version),
            "incompatible CLAP version {}.{}.{}",
            version.major,
            version.minor,
            version.revision
        );
        let c_path = CString::new(path.as_os_str().as_encoded_bytes()).context("plugin path contains interior nul byte")?;
        let init_fn = entry.init.context("entry.init is null")?;
        anyhow::ensure!(unsafe { init_fn(c_path.as_ptr()) }, "entry.init returned false");
        Ok(Self { entry: entry_ptr, _library: library })
    }

    /// `id` の factory。無ければ null。
    pub(crate) fn factory<T>(&self, id: &CStr) -> Result<*const T> {
        let get = unsafe { (*self.entry).get_factory }.context("get_factory is null")?;
        Ok(unsafe { get(id.as_ptr()) }.cast())
    }
}

impl Drop for ClapFile {
    fn drop(&mut self) {
        if let Some(deinit) = unsafe { (*self.entry).deinit } {
            unsafe { deinit() };
        }
    }
}

/// Loads a `.clap` just long enough to query its descriptors, then unloads it cleanly.
/// Does NOT instantiate any plugin (no `create_plugin` call).
fn scan_one_file(path: &Path) -> Result<Vec<PluginEntry>> {
    let file = ClapFile::open(path)?;
    let factory_ptr: *const clap_plugin_factory = file.factory(CLAP_PLUGIN_FACTORY_ID)?;
    if factory_ptr.is_null() {
        return Ok(Vec::new());
    }
    let factory = unsafe { &*factory_ptr };
    let get_count = factory
        .get_plugin_count
        .context("factory.get_plugin_count is null")?;
    let get_desc = factory
        .get_plugin_descriptor
        .context("factory.get_plugin_descriptor is null")?;
    let count = unsafe { get_count(factory_ptr) };

    // Pre-reserve, but cap the up-front allocation so a hostile/garbage factory count can't
    // trigger a huge allocation. The loop below still honours the real `count`.
    const MAX_DESCRIPTORS: u32 = 4096;
    let mut out = Vec::with_capacity(count.min(MAX_DESCRIPTORS) as usize);
    for i in 0..count {
        let desc_ptr = unsafe { get_desc(factory_ptr, i) };
        if desc_ptr.is_null() {
            continue;
        }
        let desc = unsafe { &*desc_ptr };
        let id = cstr_to_string(desc.id);
        if id.is_empty() {
            tracing::warn!(index = i, path = %path.display(), "descriptor with empty id, skipping");
            continue;
        }
        // CLAP descriptor には port 有無が無いので、ここでは feature 由来の保守的暫定値。
        // 正確な port 構成は CLAP probe (rescan) が上書きする。
        let features = read_feature_list(desc.features, path);
        let has_note_eff = features.iter().any(|f| f == "note-effect");
        let has_instr = features.iter().any(|f| f == "instrument");
        out.push(PluginEntry {
            id,
            format: PluginFormat::Clap,
            name: cstr_to_string(desc.name),
            vendor: cstr_to_string(desc.vendor),
            version: cstr_to_string(desc.version),
            features,
            path: path.to_path_buf(),
            descriptor_index: i,
            // 純 MIDI FX (note-effect かつ instrument でない) 以外は audio 出力ありと仮定。
            has_note_input: has_note_eff || has_instr,
            has_note_output: has_note_eff,
            has_audio_output: !has_note_eff || has_instr,
            // audio 入力 (= audio エフェクト) は note-effect でも instrument でもない場合のみ true。
            has_audio_input: !has_note_eff && !has_instr,
            // 外部 CLAP は映像 device ではない。
            has_video_input: false,
            has_video_output: false,
            // VST3 と同じく probe 前は楽観的に true。
            has_embedded_gui: true,
        });
    }

    Ok(out)
}

