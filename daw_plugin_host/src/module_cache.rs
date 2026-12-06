//! 読み込んだプラグインモジュール (DSO) をパス単位で 1 つだけ持つ。
//!
//! **1 パス = 1 `LoadLibrary` + 1 entry 呼び出し + 1 factory** で、そこから N
//! インスタンスを作る。インスタンスごとに読み直してはいけない。
//!
//! # 一次情報
//!
//! - VST3: SDK の `VST3::Hosting::Module` (`vst3_public_sdk/source/vst/hosting/module_win32.cpp` /
//!   `module_linux.cpp`) が規範。`load` が `LoadLibrary` / `dlopen` → module entry → `GetPluginFactory` を
//!   **1 回** 行い、デストラクタが factory を release → module exit → `FreeLibrary` / `dlclose` の順で畳む。
//!   ホストは `Module::Ptr` (shared_ptr) をパス単位で持ち回す。entry / exit は OS で名前と形が違う
//!   ([`Vst3Dso`])。
//! - CLAP 1.2.0: `clap/include/clap/entry.h` —
//!   「hosts will call each once and in matched pairs」「a host should make an absolute
//!   best effort to call `init()` and `deinit()` once」。
//!
//! # なぜ効くか
//!
//! entry (`InitDll` / `clap_entry.init`) はプラグインのグローバル (サンプル / プリセット
//! キャッシュ / DSP テーブル) を初期化する場所で、多くのプラグインは冪等ではない。
//! インスタンスごとに呼ぶと、そのグローバルが本数ぶん重複して常駐する。実測 (2026-09-21、
//! Analog Lab V × 40): 1 本あたり 275 MB / 読み込み 110 秒。
//!
//! # 所有
//!
//! [`ModuleCache`] は `PluginHost` (plugin-main スレッド) が 1 つ持つ。インスタンスは
//! `Arc<…Module>` を握り、**最後のインスタンスが消えた時点で** モジュールが畳まれる
//! (SDK の shared_ptr と同じ寿命)。cache 側は `Weak` なので、生存本数を二重に数えない。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use anyhow::{Context, Result};
use clap_sys::entry::clap_plugin_entry;
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::version::clap_version_is_compatible;
use libloading::{Library, Symbol};
use vst3::{ComPtr, Steinberg::IPluginFactory};

use crate::vst3_scan::resolve_vst3_dll;

/// module exit (`ExitDll` / `ModuleExit`) の形。どちらも引数なしで `bool` を返す。
type ModuleExitFn = unsafe extern "system" fn() -> bool;

/// module entry を済ませた VST3 の DSO。drop で module exit → `FreeLibrary` / `dlclose`
/// (**factory はその前に手放すこと** — SDK のデストラクタの順)。scan ([`crate::vst3_scan`]) と本読み込み
/// ([`Vst3Module`]) の両方がこれで開く (entry / exit の呼び方を 1 か所に置く)。
///
/// - Windows (`module_win32.cpp`): `InitDll()` / `ExitDll()` は **任意** (VST3 3.6.x の要件。無い = 正常)。
/// - Linux (`module_linux.cpp`): `ModuleEntry(dlopen の handle)` / `ModuleExit()` は **必須** (無ければ読まない)。
pub(crate) struct Vst3Dso {
    exit: Option<ModuleExitFn>,
    library: Option<Library>,
}

impl Vst3Dso {
    /// `dll_path` を読み、module entry を 1 回呼ぶ。
    pub(crate) fn open(dll_path: &Path) -> Result<Self> {
        #[cfg(windows)]
        {
            let library = unsafe { Library::new(dll_path) }
                .with_context(|| format!("LoadLibrary {}", dll_path.display()))?;
            // `InitDll` と `ExitDll` は別々に探す (`module_win32.cpp` のデストラクタは `InitDll` の有無と無関係に
            // `ExitDll` を探して呼ぶ)。
            let exit = unsafe {
                if let Ok(init_dll) = library.get::<ModuleExitFn>(b"InitDll\0") {
                    anyhow::ensure!(init_dll(), "InitDll returned false for {}", dll_path.display());
                }
                library.get::<ModuleExitFn>(b"ExitDll\0").ok().map(|f| *f)
            };
            Ok(Self { exit, library: Some(library) })
        }
        #[cfg(target_os = "linux")]
        {
            use libloading::os::unix::{Library as UnixLibrary, RTLD_LAZY, RTLD_LOCAL};
            // SDK と同じ `dlopen(path, RTLD_LAZY)`。entry には dlopen の handle を渡すので、生の handle を一度取り出す。
            let unix = unsafe { UnixLibrary::open(Some(dll_path), RTLD_LAZY | RTLD_LOCAL) }
                .with_context(|| format!("dlopen {}", dll_path.display()))?;
            let handle = unix.into_raw();
            // SAFETY: いま `into_raw` で取り出した handle を同じ型へ戻すだけ。
            let library: Library = unsafe { UnixLibrary::from_raw(handle) }.into();
            let (entry, exit) = unsafe {
                let entry = *library
                    .get::<unsafe extern "C" fn(*mut std::ffi::c_void) -> bool>(b"ModuleEntry\0")
                    .context("missing ModuleEntry export (required on Linux)")?;
                let exit = *library.get::<ModuleExitFn>(b"ModuleExit\0").context("missing ModuleExit export (required on Linux)")?;
                (entry, exit)
            };
            // SAFETY: `handle` は `library` が持つ生きた dlopen の handle。
            anyhow::ensure!(unsafe { entry(handle) }, "ModuleEntry returned false for {}", dll_path.display());
            Ok(Self { exit: Some(exit), library: Some(library) })
        }
    }

    /// `GetPluginFactory()` を呼ぶ (戻りは `self` より先に落とすこと)。
    pub(crate) fn factory(&self) -> Result<ComPtr<IPluginFactory>> {
        let library = self.library.as_ref().context("VST3 module already closed")?;
        let factory_raw: *mut IPluginFactory = unsafe {
            let sym: Symbol<extern "system" fn() -> *mut IPluginFactory> =
                library.get(b"GetPluginFactory\0").context("missing GetPluginFactory export")?;
            sym()
        };
        anyhow::ensure!(!factory_raw.is_null(), "GetPluginFactory returned null");
        unsafe { ComPtr::<IPluginFactory>::from_raw(factory_raw) }.context("factory came back null via from_raw")
    }
}

impl Drop for Vst3Dso {
    fn drop(&mut self) {
        if let Some(library) = self.library.take() {
            if let Some(exit) = self.exit {
                // SAFETY: `library` がまだ読み込まれているので、そこから取った関数を呼べる。
                unsafe {
                    exit();
                }
            }
            drop(library);
        }
    }
}

/// 読み込み済みの VST3 モジュール。
///
/// フィールドは **drop 順が契約**: `factory` (`Option`、Drop で先に落とす) → `dso` (module exit →
/// `FreeLibrary` / `dlclose`)。SDK のデストラクタと同じ順。
pub struct Vst3Module {
    /// 解決後の DSO 実体のパス (bundle ではない)。cache の鍵と同じ。
    path: PathBuf,
    /// `GetPluginFactory()` の戻り。`Drop` で `dso` より先に release する。
    factory: Option<ComPtr<IPluginFactory>>,
    dso: Option<Vst3Dso>,
}

impl Vst3Module {
    /// `dll_path` の DSO を読み、module entry と `GetPluginFactory` を 1 回ずつ呼ぶ。
    fn load(dll_path: &Path) -> Result<Self> {
        let dso = Vst3Dso::open(dll_path)?;
        let factory = dso.factory()?;
        tracing::info!(path = %dll_path.display(), "VST3 module loaded (module entry + factory)");
        Ok(Self { path: dll_path.to_path_buf(), factory: Some(factory), dso: Some(dso) })
    }

    /// このモジュールの唯一の factory。全インスタンスがこれを共有する。
    pub fn factory(&self) -> &ComPtr<IPluginFactory> {
        // `Drop` の中以外では必ず `Some` (`load` が `Some` で構築する)。
        self.factory.as_ref().expect("factory taken outside Drop")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Vst3Module {
    fn drop(&mut self) {
        // SDK のデストラクタの順: factory を release してから module exit、最後に unload。
        self.factory = None;
        if self.dso.take().is_some() {
            tracing::info!(path = %self.path.display(), "VST3 module unloaded (module exit + unload)");
        }
    }
}

/// 読み込み済みの CLAP モジュール。
///
/// `entry` / `factory` は DSO の静的領域を指す (host 側で所有しない)。`library` が
/// 生きている間だけ有効で、`Drop` が `deinit()` → `FreeLibrary` の順で畳む。
pub struct ClapModule {
    path: PathBuf,
    entry: *const clap_plugin_entry,
    factory: *const clap_plugin_factory,
    library: Option<Library>,
}

impl ClapModule {
    fn load(path: &Path) -> Result<Self> {
        let library = unsafe { Library::new(path) }
            .with_context(|| format!("failed to load CLAP library at {}", path.display()))?;

        let entry_ptr: *const clap_plugin_entry = unsafe {
            let sym: Symbol<*const clap_plugin_entry> = library
                .get(b"clap_entry\0")
                .context("CLAP library does not export clap_entry symbol")?;
            *sym
        };
        anyhow::ensure!(!entry_ptr.is_null(), "clap_entry symbol is null");
        let entry = unsafe { &*entry_ptr };

        anyhow::ensure!(
            clap_version_is_compatible(entry.clap_version),
            "CLAP version {}.{}.{} is incompatible with host",
            entry.clap_version.major,
            entry.clap_version.minor,
            entry.clap_version.revision
        );

        let path_str = path.to_string_lossy();
        let c_path = std::ffi::CString::new(path_str.as_bytes())
            .context("plugin path contains interior nul byte")?;
        let init_fn = entry.init.context("clap_plugin_entry::init is null")?;
        anyhow::ensure!(
            unsafe { init_fn(c_path.as_ptr()) },
            "clap_entry.init returned false for {}",
            path.display()
        );

        let get_factory = entry
            .get_factory
            .context("clap_plugin_entry::get_factory is null")?;
        let factory = unsafe { get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr()) }
            as *const clap_plugin_factory;
        if factory.is_null() {
            // init() が成功した以上、deinit() を必ず対で呼んでから畳む。
            if let Some(deinit) = entry.deinit {
                unsafe { deinit() };
            }
            anyhow::bail!("clap_plugin_factory is null for {}", path.display());
        }

        tracing::info!(path = %path.display(), "CLAP module loaded (entry.init + factory)");
        Ok(Self {
            path: path.to_path_buf(),
            entry: entry_ptr,
            factory,
            library: Some(library),
        })
    }

    pub fn factory(&self) -> *const clap_plugin_factory {
        self.factory
    }

    /// DSO の静的 entry。ARA factory の問い合わせなど「モジュール全体に効く」拡張の入口。
    /// **`deinit` はここから呼ばない** — 対の呼び出しは [`Drop`] が持つ。
    pub fn entry(&self) -> *const clap_plugin_entry {
        self.entry
    }
}

// `entry` / `factory` は DSO の静的領域を指す生ポインタ。**モジュールを触るのは
// plugin-main スレッドだけ** (`PluginHost` が `ModuleCache` を所有し、インスタンスの
// 生成も `teardown_plugin` もそのスレッドで走る) で、`Arc` がスレッドを跨ぐのは
// `ClapPlugin` (これ自身が同じ理由で `unsafe impl Send`) に連れられるときだけ。
// `Drop` (= `entry.deinit`、CLAP 仕様では main-thread) も同じスレッドで起きる。
unsafe impl Send for ClapModule {}
unsafe impl Sync for ClapModule {}

impl Drop for ClapModule {
    fn drop(&mut self) {
        if let Some(library) = self.library.take() {
            // entry.h: 「for every init() which returns true, one deinit() should be called」。
            unsafe {
                if let Some(deinit) = (*self.entry).deinit {
                    deinit();
                }
            }
            tracing::info!(path = %self.path.display(), "CLAP module unloaded (entry.deinit)");
            drop(library);
        }
    }
}

/// パス → 読み込み済みモジュール。`PluginHost` が 1 つ所有する。
///
/// 値は `Weak` — 生きているインスタンスが 1 本も無くなったらモジュールも畳まれ、次の
/// 読み込みで作り直される。cache が強参照を持つと「使っていない DLL が常駐し続ける」
/// 別の負債になる。
///
/// LV2 は DSO の読み込みを lilv が持つ (`lilv_plugin_instantiate` / `lilv_instance_free`) ので、ここで持つのは
/// lilv の world 1 つ (RDF の読み込みはプロセスに 1 回、`crate::lv2::Lv2World`)。
#[derive(Default)]
pub struct ModuleCache {
    vst3: HashMap<PathBuf, Weak<Vst3Module>>,
    clap: HashMap<PathBuf, Weak<ClapModule>>,
    /// 一度読んだら持ち続ける (instance が 0 本になるたびに全 bundle の manifest を読み直さない。後から入れた
    /// bundle は `Lv2World::find_plugin` がその bundle だけ読み足す)。
    #[cfg(target_os = "linux")]
    lv2: Option<Arc<crate::lv2::Lv2World>>,
}

impl ModuleCache {
    /// `path` (bundle でも DLL でも可) の VST3 モジュールを返す。既に読み込み済みなら
    /// **同じ** モジュール (= 同じ factory) を返す。
    pub fn vst3(&mut self, path: &Path) -> Result<Arc<Vst3Module>> {
        // 旧 DB / 保存済みプロジェクトに残った `\\?\` のパスもここで普通の形にする
        // (プラグインには普通の形で渡す。`plugin_paths::plain_path`)。
        let path = &crate::plugin_paths::plain_path(path);
        let dll_path = resolve_vst3_dll(path)
            .with_context(|| format!("resolving VST3 at {}", path.display()))?;
        if let Some(hit) = self.vst3.get(&dll_path).and_then(Weak::upgrade) {
            return Ok(hit);
        }
        let module = Arc::new(Vst3Module::load(&dll_path)?);
        self.vst3.insert(dll_path, Arc::downgrade(&module));
        Ok(module)
    }

    /// `path` の CLAP モジュールを返す (VST3 版と対称)。
    pub fn clap(&mut self, path: &Path) -> Result<Arc<ClapModule>> {
        let key = crate::plugin_paths::plain_path(path);
        let path = key.as_path();
        if let Some(hit) = self.clap.get(&key).and_then(Weak::upgrade) {
            return Ok(hit);
        }
        let module = Arc::new(ClapModule::load(path)?);
        self.clap.insert(key, Arc::downgrade(&module));
        Ok(module)
    }

    /// LV2 の world (最初の LV2 の読み込みで `LV2_PATH` を読む)。
    #[cfg(target_os = "linux")]
    pub fn lv2_world(&mut self) -> Result<Arc<crate::lv2::Lv2World>> {
        if let Some(w) = &self.lv2 {
            return Ok(Arc::clone(w));
        }
        let w = Arc::new(crate::lv2::Lv2World::load_all()?);
        self.lv2 = Some(Arc::clone(&w));
        Ok(w)
    }

    /// 生存参照を失った項目を落とす。読み込みのたびに呼ぶほどではないので、
    /// プロジェクトを閉じた後など「まとめて消えた」直後に呼ぶ。
    pub fn prune(&mut self) {
        self.vst3.retain(|_, w| w.strong_count() > 0);
        self.clap.retain(|_, w| w.strong_count() > 0);
    }
}
