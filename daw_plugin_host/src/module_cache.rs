//! 読み込んだプラグインモジュール (DSO) をパス単位で 1 つだけ持つ。
//!
//! **1 パス = 1 `dlopen` + 1 entry 呼び出し + 1 factory** で、そこから N
//! インスタンスを作る。インスタンスごとに読み直してはいけない。
//!
//! # 一次情報
//!
//! - VST3: SDK の `VST3::Hosting::Module` (`vst3_public_sdk/source/vst/hosting/module_linux.cpp`)
//!   が規範。`load` が `dlopen` → module entry → `GetPluginFactory` を
//!   **1 回** 行い、デストラクタが factory を release → module exit → `dlclose` の順で畳む。
//!   ホストは `Module::Ptr` (shared_ptr) をパス単位で持ち回す。
//! - CLAP 1.2.0: `clap/include/clap/entry.h` —
//!   「hosts will call each once and in matched pairs」「a host should make an absolute
//!   best effort to call `init()` and `deinit()` once」。
//!
//! # なぜ効くか
//!
//! entry (`ModuleEntry` / `clap_entry.init`) はプラグインのグローバル (サンプル / プリセット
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
use std::sync::{Arc, Mutex, PoisonError, Weak};

use anyhow::{Context, Result};
use clap_sys::entry::clap_plugin_entry;
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::version::clap_version_is_compatible;
use libloading::{Library, Symbol};
use vst3::Steinberg::{FUnknown, IPluginFactory, IPluginFactory3, IPluginFactory3Trait, kResultOk};
use vst3::{ComPtr, ComWrapper};

use crate::process_watch::{Gate, ProcessWatch};
use crate::run_loop::Registrations;
use crate::vst3_host::{Vst3HostApp, Vst3PlugFrame};
use crate::vst3_scan::resolve_vst3_dso;

/// module exit (`ModuleExit`) の形。引数なしで `bool` を返す。
type ModuleExitFn = unsafe extern "system" fn() -> bool;

/// module entry を済ませた VST3 の DSO。drop で module exit → `dlclose`
/// (**factory はその前に手放すこと** — SDK のデストラクタの順)。scan ([`crate::vst3_scan`]) と本読み込み
/// ([`Vst3Module`]) の両方がこれで開く (entry / exit の呼び方を 1 か所に置く)。
///
/// `module_linux.cpp` のとおり、`ModuleEntry(dlopen の handle)` / `ModuleExit()` は **必須** (無ければ読まない)。
pub(crate) struct Vst3Dso {
    exit: ModuleExitFn,
    library: Option<Library>,
}

impl Vst3Dso {
    /// `dso_path` を読み、module entry を 1 回呼ぶ。
    pub(crate) fn open(dso_path: &Path) -> Result<Self> {
        use libloading::os::unix::{Library as UnixLibrary, RTLD_LAZY, RTLD_LOCAL};
        // SDK と同じ `dlopen(path, RTLD_LAZY)`。entry には dlopen の handle を渡すので、生の handle を一度取り出す。
        let unix = unsafe { UnixLibrary::open(Some(dso_path), RTLD_LAZY | RTLD_LOCAL) }
            .with_context(|| format!("dlopen {}", dso_path.display()))?;
        let handle = unix.into_raw();
        // SAFETY: いま `into_raw` で取り出した handle を同じ型へ戻すだけ。
        let library: Library = unsafe { UnixLibrary::from_raw(handle) }.into();
        let (entry, exit) = unsafe {
            let entry = *library
                .get::<unsafe extern "C" fn(*mut std::ffi::c_void) -> bool>(b"ModuleEntry\0")
                .context("missing ModuleEntry export")?;
            let exit = *library.get::<ModuleExitFn>(b"ModuleExit\0").context("missing ModuleExit export")?;
            (entry, exit)
        };
        // SAFETY: `handle` は `library` が持つ生きた dlopen の handle。
        anyhow::ensure!(unsafe { entry(handle) }, "ModuleEntry returned false for {}", dso_path.display());
        Ok(Self { exit, library: Some(library) })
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
            // SAFETY: `library` がまだ読み込まれているので、そこから取った関数を呼べる。
            unsafe {
                (self.exit)();
            }
            drop(library);
        }
    }
}

/// 読み込み済みの VST3 モジュール。
///
/// 畳む順が契約で、`Drop` とフィールドの順がそれ: run loop の登録 → `factory` → `dso` (module exit → `dlclose`)。後ろの 2 つは SDK の
/// デストラクタと同じ順。ホストの側の物 (`host_app` / `context` / `frames`) は DSO より長く生きる (module exit がまだ触りうる)。
///
/// **エディタの run loop の登録は、外し忘れても、その DSO の最後のエディタが閉じるまで残す** ([`Self::editor_closed`]):
/// VSTGUI は同じ DSO の全 instance の fd を、最初に開いたエディタから取った run loop にまとめて載せる。閉じるたびに
/// 外すと、残ったエディタまで止まる。持ち主は frame ごとに分ける: JUCE 6.1 は全部のエディタの frame に同じ handler を
/// 載せ、閉じる 1 枚の frame からだけ外す。`setHostContext` の context への登録は、エディタと関係なく DSO を畳むまで残る。
pub struct Vst3Module {
    /// `setHostContext` の context への登録を、handler のコードが消える前に外す。
    _run_loop: Registrations,
    /// `GetPluginFactory()` の戻り。
    factory: ComPtr<IPluginFactory>,
    /// テストの factory から作ったときだけ `None`。
    _dso: Option<Vst3Dso>,
    /// `setHostContext` に渡した物。
    host_app: ComWrapper<Vst3HostApp>,
    /// `setHostContext` に渡した context。参照を持たずに覚えるプラグインのため、DSO を畳むまで残す。
    _context: Option<ComPtr<FUnknown>>,
    /// この DSO のエディタに渡した `IPlugFrame`。JUCE 8.0.1 以前は、エディタを閉じた後も、そこから取った `IRunLoop` を参照を
    /// 持たずに覚えていて、次のエディタを開くときに呼ぶ。instance が消えても DSO を畳むまで残す。
    frames: Mutex<Vec<ComWrapper<Vst3PlugFrame>>>,
    /// `host_app` と `frames` から取った run loop への登録を配ってよいか。instance が分け合う ([`Gate`])。
    gate: Gate,
    /// 解決後の DSO 実体のパス (bundle ではない)。cache の鍵と同じ。
    path: PathBuf,
}

impl Vst3Module {
    /// `dso_path` の DSO を読み、module entry と `GetPluginFactory` を 1 回ずつ呼ぶ。
    fn load(dso_path: &Path) -> Result<Self> {
        let dso = Vst3Dso::open(dso_path)?;
        let factory = dso.factory()?;
        tracing::info!(path = %dso_path.display(), "VST3 module loaded (module entry + factory)");
        Ok(Self::new(dso_path, factory, Some(dso)))
    }

    fn new(dso_path: &Path, factory: ComPtr<IPluginFactory>, dso: Option<Vst3Dso>) -> Self {
        let gate = Gate::default();
        let host_app = ComWrapper::new(Vst3HostApp::new(gate.clone()));
        let context = set_host_context(&factory, &host_app);
        Self {
            _run_loop: Registrations::of(host_app.run_loop_owner()),
            factory,
            _dso: dso,
            host_app,
            _context: context,
            frames: Mutex::default(),
            gate,
            path: dso_path.to_path_buf(),
        }
    }

    /// DSO を読まずに、テストの factory から作る。
    #[cfg(test)]
    pub(crate) fn from_factory(factory: ComPtr<IPluginFactory>) -> Arc<Self> {
        Arc::new(Self::new(Path::new("fake.vst3"), factory, None))
    }

    /// この DSO の instance が 1 つ増えた。
    pub fn joined_by(&self, watch: &Arc<ProcessWatch>) {
        self.gate.join(watch);
    }

    /// instance 1 つのエディタに渡す `IPlugFrame`。
    pub fn plug_frame(&self) -> ComWrapper<Vst3PlugFrame> {
        let frame = ComWrapper::new(Vst3PlugFrame::new(self.gate.clone()));
        self.frames.lock().unwrap_or_else(PoisonError::into_inner).push(frame.clone());
        frame
    }

    /// エディタを 1 枚閉じた。その DSO の最後の 1 枚なら、frame から取った run loop に残った登録を外す。view を release する
    /// **前に** 呼ぶ: JUCE 6.1 は handler を、ホストの参照に関係なく最後の view と一緒に消す。
    pub fn editor_closed(&self) {
        if !self.frames().iter().any(|f| f.is_open()) {
            self.purge_frames();
        }
    }

    fn purge_frames(&self) {
        // 外した handler の release がここへ戻ってきうるので、借用を手放してから。
        self.frames().iter().for_each(|f| crate::run_loop::purge(f.run_loop_owner()));
    }

    fn frames(&self) -> Vec<ComWrapper<Vst3PlugFrame>> {
        self.frames.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// このモジュールの唯一の factory。全インスタンスがこれを共有する。
    pub fn factory(&self) -> &ComPtr<IPluginFactory> {
        &self.factory
    }

    /// この DSO が run loop に載せている fd とタイマーの数 (エディタが外し忘れた物を、ログで見るため)。
    pub fn registrations(&self) -> usize {
        let frames = self.frames();
        let owners = frames.iter().map(|f| f.run_loop_owner()).chain([self.host_app.run_loop_owner()]);
        owners.map(crate::run_loop::count).sum()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// エディタを閉じている間も使える run loop を、class を作る前に渡す (`IPluginFactory3`、VST3 SDK 3.7.9 から。
/// `iplugview.h` の "Linux specific")。
///
/// 渡さないと、VSTGUI 4.15 はエディタを開いた所で落ち、JUCE はエディタを 1 度開いて閉じると全 instance の裏の仕事が
/// 止まる。代わりに JUCE は、始めから全 instance の仕事を plugin-main に載せる (自前の message thread を止める) ので、
/// 1 本の重い処理がほかへ及ぶ。エディタを 1 度開いた後は、渡さなくても同じ。
///
/// 戻り値 = 渡した context。
fn set_host_context(factory: &ComPtr<IPluginFactory>, host_app: &ComWrapper<Vst3HostApp>) -> Option<ComPtr<FUnknown>> {
    let factory = factory.cast::<IPluginFactory3>()?;
    let context = Vst3HostApp::context(host_app)?;
    // SAFETY: 生きた context。残すプラグインは参照を持つ。
    let res = unsafe { factory.setHostContext(context.as_ptr()) };
    if res != kResultOk {
        tracing::debug!(res = format!("{res:#x}"), "IPluginFactory3::setHostContext non-OK (continuing)");
    }
    Some(context)
}

impl Drop for Vst3Module {
    fn drop(&mut self) {
        self.purge_frames();
        tracing::info!(path = %self.path.display(), "VST3 module unloading (module exit + unload)");
    }
}

/// 読み込み済みの CLAP モジュール。
///
/// `entry` / `factory` は DSO の静的領域を指す (host 側で所有しない)。`library` が
/// 生きている間だけ有効で、`Drop` が `deinit()` → `dlclose` の順で畳む。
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

    /// DSO を読まずに、テストの factory から作る。
    #[cfg(test)]
    pub(crate) fn from_factory(entry: *const clap_plugin_entry, factory: *const clap_plugin_factory) -> Arc<Self> {
        Arc::new(Self { path: PathBuf::from("fake.clap"), entry, factory, library: None })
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
/// 読み込みで作り直される。cache が強参照を持つと「使っていない DSO が常駐し続ける」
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
    lv2: Option<Arc<crate::lv2::Lv2World>>,
}

impl ModuleCache {
    /// `path` (bundle でも DSO でも可) の VST3 モジュールを返す。既に読み込み済みなら
    /// **同じ** モジュール (= 同じ factory) を返す。
    pub fn vst3(&mut self, path: &Path) -> Result<Arc<Vst3Module>> {
        let dso_path = resolve_vst3_dso(path)
            .with_context(|| format!("resolving VST3 at {}", path.display()))?;
        if let Some(hit) = self.vst3.get(&dso_path).and_then(Weak::upgrade) {
            return Ok(hit);
        }
        let module = Arc::new(Vst3Module::load(&dso_path)?);
        self.vst3.insert(dso_path, Arc::downgrade(&module));
        Ok(module)
    }

    /// `path` の CLAP モジュールを返す (VST3 版と対称)。
    pub fn clap(&mut self, path: &Path) -> Result<Arc<ClapModule>> {
        if let Some(hit) = self.clap.get(path).and_then(Weak::upgrade) {
            return Ok(hit);
        }
        let module = Arc::new(ClapModule::load(path)?);
        self.clap.insert(path.to_path_buf(), Arc::downgrade(&module));
        Ok(module)
    }

    /// DSO を読まずに作ったモジュールを、`path` から読んだ物として返させる (生きている間)。
    #[cfg(test)]
    pub(crate) fn seed(&mut self, path: &Path, vst3: Option<&Arc<Vst3Module>>, clap: Option<&Arc<ClapModule>>) {
        self.vst3.extend(vst3.map(|m| (path.to_path_buf(), Arc::downgrade(m))));
        self.clap.extend(clap.map(|m| (path.to_path_buf(), Arc::downgrade(m))));
    }

    /// LV2 の world (最初の LV2 の読み込みで `LV2_PATH` を読む)。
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
