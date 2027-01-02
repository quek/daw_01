//! プラグインが自分で持つプリセットの列挙 (`--scan-presets` の使い捨てプロセス)。
//!
//! - CLAP: `factory/preset-discovery.h`。プラグインの provider が、プリセットの置き場所とファイルの種類を名乗り、ファイル 1 つごとに
//!   中身を答える。DSO を読むので、走査と同じ使い捨ての子 ([`scan_worker`]) の中で聞く。
//! - VST3: 決まった場所 (`Preset Locations`) の `.vstpreset`。どのプラグインの物かはファイルの頭に書いてある。
//! - LV2: TTL の `pset:Preset` ([`crate::lv2::scan::scan_presets`])。

use std::ffi::{CString, OsStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap_sys::factory::preset_discovery::*;
use clap_sys::universal_plugin_id::clap_universal_plugin_id;
use clap_sys::version::CLAP_VERSION;
use common::plugin_format::PluginFormat;
use common::plugin_preset::{PluginPreset, PresetAddr};

use crate::clap_plugin::c_str_to_string;
use crate::plugin_scan::ClapFile;
use crate::scan_worker::{self, Candidate};

/// 1 つのプラグインのプリセットを読むのを待つ長さ (何千ものファイルを 1 つずつ開く)。
const LIMIT: Duration = Duration::from_secs(120);
/// フォルダを潜る深さの上限 (symlink の輪)。
const MAX_DEPTH: usize = 12;
/// 1 つのプラグインのプリセットの数の上限。
const MAX_PRESETS: usize = 50_000;

/// 全部のプリセット。`skip` の `.clap` は読まない。
pub fn scan_system(skip: &[PathBuf]) -> Result<Vec<PluginPreset>> {
    let claps = crate::clap_scan::scan_system_clap_directory()?.into_iter().filter(|p| !skip.contains(p));
    let claps = claps.map(|path| Candidate { format: PluginFormat::Clap, file: path.clone(), path }).collect();
    let mut out = Vec::new();
    for (file, outcome) in scan_worker::read_all::<PluginPreset>(scan_worker::PRESET_MODE, claps, LIMIT)? {
        match outcome {
            Ok(presets) => {
                tracing::info!(path = %file.path.display(), count = presets.len(), "scanned presets");
                out.extend(presets);
            }
            Err(problem) => tracing::warn!(path = %file.path.display(), ?problem, "presets could not be read"),
        }
    }
    out.extend(crate::lv2::scan::scan_presets());
    for root in crate::plugin_paths::vst3_preset_roots() {
        out.extend(vst3_presets(&root));
    }
    Ok(out)
}

/// `root` (`…/presets`) の下の `.vstpreset`。フォルダは `会社/プラグイン/…` の続き。
pub(crate) fn vst3_presets(root: &Path) -> Vec<PluginPreset> {
    let mut out = Vec::new();
    for_each_file(root, 0, &mut |path| {
        if let Some(name) = with_extension(path, "vstpreset")
            && let Some(plugin_id) = crate::vst3_preset::class_id_of(path)
            && let Some(file) = path.to_str().map(String::from)
        {
            let folder = folders_between(root, path).into_iter().skip(2).collect();
            out.push(PluginPreset { plugin_id, name, folder, creator: String::new(), tags: Vec::new(), addr: PresetAddr::Vst3 { file } });
        }
        out.len() < MAX_PRESETS
    });
    out
}

/// 拡張子が `ext` なら、それを除いた名前。
fn with_extension(path: &Path, ext: &str) -> Option<String> {
    path.extension()?.eq_ignore_ascii_case(ext).then_some(())?;
    Some(path.file_stem()?.to_string_lossy().into_owned())
}

/// `root` から `path` までの間のフォルダの名前。
fn folders_between(root: &Path, path: &Path) -> Vec<String> {
    let inside = path.parent().and_then(|p| p.strip_prefix(root).ok());
    inside.into_iter().flat_map(Path::iter).map(|s| s.to_string_lossy().into_owned()).collect()
}

/// `root` の下のファイルごとに `f`。`f` が `false` を返したらやめる。名前の順。
fn for_each_file(root: &Path, depth: usize, f: &mut dyn FnMut(&Path) -> bool) -> bool {
    let Ok(dir) = std::fs::read_dir(root) else { return true };
    let mut inside: Vec<PathBuf> = dir.flatten().map(|e| e.path()).collect();
    inside.sort();
    inside.iter().all(|path| match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => depth >= MAX_DEPTH || for_each_file(path, depth + 1, f),
        Ok(meta) if meta.is_file() => f(path),
        _ => true,
    })
}

// --- CLAP ------------------------------------------------------------------

/// `.clap` 1 つの中のプリセット ([`scan_worker`] の子の中で呼ぶ)。
pub(crate) fn read_file(file: &Candidate) -> Result<Vec<PluginPreset>> {
    let clap = ClapFile::open(&file.path)?;
    let find = |id| clap.factory::<clap_preset_discovery_factory>(id);
    let mut factory = find(CLAP_PRESET_DISCOVERY_FACTORY_ID)?;
    if factory.is_null() {
        factory = find(CLAP_PRESET_DISCOVERY_FACTORY_ID_COMPAT)?;
    }
    let mut out = Vec::new();
    if factory.is_null() {
        return Ok(out);
    }
    let calls = unsafe { &*factory };
    let (count, describe) = (calls.count.context("count is null")?, calls.get_descriptor.context("get_descriptor is null")?);
    for i in 0..unsafe { count(factory) } {
        let Some(desc) = (unsafe { describe(factory, i).as_ref() }).filter(|d| !d.id.is_null()) else { continue };
        if let Err(e) = read_provider(factory, desc.id, &mut out) {
            tracing::warn!(error = ?e, provider = %c_str_to_string(desc.id), "preset provider could not be read");
        }
    }
    Ok(out)
}

/// provider が名乗った、プリセットの置き場所と種類。
#[derive(Default)]
struct Declared {
    /// 小文字の拡張子。空の文字列 = 全部。
    extensions: Vec<String>,
    /// 名前と、場所 (`None` = プラグインの中)。
    locations: Vec<(String, Option<PathBuf>)>,
}

/// 落とすと `destroy` する provider。
struct Provider(*const clap_preset_discovery_provider);

impl Drop for Provider {
    fn drop(&mut self) {
        if let Some(destroy) = unsafe { (*self.0).destroy } {
            unsafe { destroy(self.0) };
        }
    }
}

fn read_provider(factory: *const clap_preset_discovery_factory, id: *const c_char, out: &mut Vec<PluginPreset>) -> Result<()> {
    let create = unsafe { (*factory).create }.context("create is null")?;
    let mut declared = Declared::default();
    // provider より長く生きる (宣言の順の逆に落ちる)。
    let indexer = clap_preset_discovery_indexer {
        clap_version: CLAP_VERSION,
        name: c"daw_01".as_ptr(),
        vendor: c"daw_01".as_ptr(),
        url: c"".as_ptr(),
        version: c"0.1.0".as_ptr(),
        indexer_data: (&raw mut declared).cast(),
        declare_filetype: Some(declare_filetype),
        declare_location: Some(declare_location),
        declare_soundpack: Some(declare_soundpack),
        get_extension: Some(no_extension),
    };
    let provider = unsafe { create(factory, &raw const indexer, id) };
    anyhow::ensure!(!provider.is_null(), "create returned null");
    let provider = Provider(provider);
    let init = unsafe { (*provider.0).init }.context("init is null")?;
    anyhow::ensure!(unsafe { init(provider.0) }, "init returned false");
    // 読む間は provider も名乗り直せる。控えは、いまの分だけを取り出して使う。
    // SAFETY: `declared` に触るのは、provider を呼んでいる間の callback だけ。
    let Declared { extensions, locations } = std::mem::take(unsafe { &mut *indexer.indexer_data.cast::<Declared>() });
    for (name, place) in locations {
        let folder = if name.is_empty() { Vec::new() } else { vec![name] };
        let Some(root) = place else {
            read_metadata(&provider, None, &folder, out);
            continue;
        };
        if root.is_file() {
            read_metadata(&provider, Some(&root), &folder, out);
            continue;
        }
        for_each_file(&root, 0, &mut |path| {
            let ext = path.extension().and_then(OsStr::to_str).unwrap_or_default().to_ascii_lowercase();
            if extensions.iter().any(|e| e.is_empty() || *e == ext) {
                let folder = [folder.clone(), folders_between(&root, path)].concat();
                read_metadata(&provider, Some(path), &folder, out);
            }
            out.len() < MAX_PRESETS
        });
    }
    Ok(())
}

/// # Safety
/// `indexer` は [`read_provider`] が渡した物。
unsafe fn declared<'a>(indexer: *const clap_preset_discovery_indexer) -> Option<&'a mut Declared> {
    unsafe { indexer.as_ref()?.indexer_data.cast::<Declared>().as_mut() }
}

unsafe extern "C" fn declare_filetype(indexer: *const clap_preset_discovery_indexer, filetype: *const clap_preset_discovery_filetype) -> bool {
    let (Some(declared), Some(filetype)) = (unsafe { declared(indexer) }, unsafe { filetype.as_ref() }) else { return false };
    declared.extensions.push(c_str_to_string(filetype.file_extension).to_ascii_lowercase());
    true
}

unsafe extern "C" fn declare_location(indexer: *const clap_preset_discovery_indexer, location: *const clap_preset_discovery_location) -> bool {
    let (Some(declared), Some(location)) = (unsafe { declared(indexer) }, unsafe { location.as_ref() }) else { return false };
    let place = match location.kind {
        CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN => None,
        CLAP_PRESET_DISCOVERY_LOCATION_FILE if !location.location.is_null() => Some(c_str_to_string(location.location).into()),
        _ => return false,
    };
    declared.locations.push((c_str_to_string(location.name), place));
    true
}

unsafe extern "C" fn declare_soundpack(_: *const clap_preset_discovery_indexer, _: *const clap_preset_discovery_soundpack) -> bool {
    true
}

unsafe extern "C" fn no_extension(_: *const clap_preset_discovery_indexer, _: *const c_char) -> *const c_void {
    std::ptr::null()
}

/// ファイル 1 つ (`None` = プラグインの中) について、provider の答えを集める所。
struct Answers {
    found: Vec<Answer>,
    /// 名前の無いプリセットの名前。
    file_name: String,
}

#[derive(Default)]
struct Answer {
    name: String,
    load_key: Option<String>,
    plugins: Vec<String>,
    creator: String,
    tags: Vec<String>,
}

fn read_metadata(provider: &Provider, file: Option<&Path>, folder: &[String], out: &mut Vec<PluginPreset>) {
    let Some(read) = (unsafe { (*provider.0).get_metadata }) else { return };
    // 住所は文字で覚えるので、文字にできないパスは出さない。
    let text = match file.map(|f| f.to_str().and_then(|f| CString::new(f).ok())) {
        Some(None) => return,
        text => text.flatten(),
    };
    let file_name = file.and_then(Path::file_stem).map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let mut answers = Answers { found: Vec::new(), file_name };
    let receiver = clap_preset_discovery_metadata_receiver {
        receiver_data: (&raw mut answers).cast(),
        on_error: Some(on_error),
        begin_preset: Some(begin_preset),
        add_plugin_id: Some(add_plugin_id),
        set_soundpack_id: Some(ignore_text),
        set_flags: Some(ignore_flags),
        add_creator: Some(add_creator),
        set_description: Some(ignore_text),
        set_timestamps: Some(ignore_times),
        add_feature: Some(add_feature),
        add_extra_info: Some(ignore_info),
    };
    let kind = if file.is_some() { CLAP_PRESET_DISCOVERY_LOCATION_FILE } else { CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN };
    let location = text.as_ref().map_or(std::ptr::null(), |t| t.as_ptr());
    if !unsafe { read(provider.0, kind, location, &raw const receiver) } {
        return;
    }
    // SAFETY: 読み終えたので、もう callback は来ない。
    let found = std::mem::take(unsafe { &mut (*receiver.receiver_data.cast::<Answers>()).found });
    let file = text.and_then(|t| t.into_string().ok());
    for answer in found {
        let addr = PresetAddr::Clap { file: file.clone(), load_key: answer.load_key };
        out.extend(answer.plugins.into_iter().map(|plugin_id| PluginPreset {
            plugin_id,
            name: answer.name.clone(),
            folder: folder.to_vec(),
            creator: answer.creator.clone(),
            tags: answer.tags.clone(),
            addr: addr.clone(),
        }));
    }
}

type Receiver = *const clap_preset_discovery_metadata_receiver;

/// # Safety
/// `receiver` は [`read_metadata`] が渡した物。
unsafe fn answers<'a>(receiver: Receiver) -> Option<&'a mut Answers> {
    unsafe { receiver.as_ref()?.receiver_data.cast::<Answers>().as_mut() }
}

/// いま答えているプリセットを直す。
unsafe fn last(receiver: Receiver, f: impl FnOnce(&mut Answer)) {
    if let Some(answer) = unsafe { answers(receiver) }.and_then(|a| a.found.last_mut()) {
        f(answer);
    }
}

unsafe extern "C" fn begin_preset(receiver: Receiver, name: *const c_char, load_key: *const c_char) -> bool {
    let Some(answers) = (unsafe { answers(receiver) }) else { return false };
    if answers.found.len() >= MAX_PRESETS {
        return false;
    }
    let name = Some(c_str_to_string(name)).filter(|n| !n.is_empty()).unwrap_or_else(|| answers.file_name.clone());
    let load_key = (!load_key.is_null()).then(|| c_str_to_string(load_key));
    answers.found.push(Answer { name, load_key, ..Answer::default() });
    true
}

unsafe extern "C" fn add_plugin_id(receiver: Receiver, id: *const clap_universal_plugin_id) {
    let Some(id) = (unsafe { id.as_ref() }) else { return };
    if c_str_to_string(id.abi) == "clap" {
        unsafe { last(receiver, |a| a.plugins.push(c_str_to_string(id.id))) };
    }
}

unsafe extern "C" fn add_creator(receiver: Receiver, creator: *const c_char) {
    unsafe {
        last(receiver, |a| {
            if a.creator.is_empty() {
                a.creator = c_str_to_string(creator);
            }
        });
    }
}

unsafe extern "C" fn add_feature(receiver: Receiver, feature: *const c_char) {
    unsafe { last(receiver, |a| a.tags.push(c_str_to_string(feature))) };
}

unsafe extern "C" fn on_error(_: Receiver, os_error: i32, message: *const c_char) {
    tracing::debug!(os_error, message = %c_str_to_string(message), "preset metadata error");
}

unsafe extern "C" fn ignore_text(_: Receiver, _: *const c_char) {}
unsafe extern "C" fn ignore_flags(_: Receiver, _: u32) {}
unsafe extern "C" fn ignore_times(_: Receiver, _: clap_sys::timestamp::clap_timestamp, _: clap_sys::timestamp::clap_timestamp) {}
unsafe extern "C" fn ignore_info(_: Receiver, _: *const c_char, _: *const c_char) {}
