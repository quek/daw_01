//! LV2 のプラグイン UI (`ui:X11UI`) を、daw_plugin_host のエディタ窓 (X11 の top-level) に子窓として埋め込む。
//!
//! 一次情報: LV2 1.18 `ui.h` / `ui.meta.ttl` (instantiate / port_event / write_function / `ui:parent` / `ui:resize` /
//! `ui:idleInterface` / `ui:portMap` / `ui:touch` / `ui:noUserResize`)、`instance-access` / `data-access`、jalv
//! (`jalv.c` の UI の feature と、`write_function` → ring → audio thread / 出力 → `port_event` の配線)。
//!
//! - **埋め込めるのは X11 の UI だけ** (Gtk / Qt の UI は toolkit の main loop が要り、suil は X11 → Gtk / Qt の向きしか
//!   包まない)。Gtk / Qt の UI しか無いプラグインは、エディタ窓の代わりに Par パネルで触る。
//! - UI の関数は全部 plugin-main スレッドで呼ぶ (`ui.meta.ttl`: UI の関数は 1 本の UI スレッドから)。周期の
//!   `idle()` と DSP → UI の通知は plugin-main の host timer (`LoadedPlugin::idle`) から [`UiInstance::tick`]。
//! - UI → DSP: 制御ポートへの書き込み (protocol 0 = float) は写し ([`ControlShared`]) に入れ、次の `process` が取り込む
//!   (daw_gui へも値と gesture を伝える)。atom のメッセージ
//!   (`atom:eventTransfer`) は ring で audio thread へ渡し、atom 入力の頭に積む。
//! - DSP → UI: 制御ポートの値 (atomic の写し) が前に送った値と違えば `port_event`、atom 出力の event は audio thread
//!   が ring に積み (UI が開いている間だけ)、ここで `port_event` に渡す。
//! - `instance-access` / `data-access` も渡す (`ui.meta.ttl` は非推奨とするが、JUCE 製 (Surge XT / Odin2 / Vitalium)
//!   や synthv1 等はこれが無いと UI を出せない — DSP と UI が同じプロセスなので渡せる)。

use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};

use anyhow::{Context, Result};
use lv2_sys::{
    LV2_Atom, LV2_Extension_Data_Feature, LV2_Feature, LV2_Handle, LV2_Options_Option, LV2_URID, LV2UI_Descriptor,
    LV2UI_Handle, LV2UI_Idle_Interface, LV2UI_Port_Map, LV2UI_Resize, LV2UI_Touch, LV2UI_Widget,
};

use crate::editor_window::PluginResizeOutcome;
use crate::plugin_instance::{EditorSizer, HostCallbacks, ResizableProbe, ResizeHints};
use crate::process_scaffold::GestureHold;

use super::audio::ControlShared;
use super::features::{OPTIONS_END, feature, null_terminated, option, uri_in};
use super::ffi::{self, LilvPlugin};
use super::packet;
use super::ports::{PortKind, PortLayout};
use super::world::{Lv2World, dir_with_slash, node_path, node_string};

/// `ui.h` `LV2UI_INVALID_PORT_INDEX`。
const INVALID_PORT_INDEX: u32 = u32::MAX;

/// `ui:makeResident` は LV2 1.18.0 (`lv2-sys`) の header に無い (非推奨のまま `ui.ttl` には残る)。
const UI_MAKE_RESIDENT: &[u8] = b"http://lv2plug.in/ns/extensions/ui#makeResident\0";

/// UI が `lv2:requiredFeature` に挙げてよいもの (このホストが渡す / 守るもの)。
const UI_SUPPORTED: &[&[u8]] = &[
    lv2_sys::LV2_URID__map,
    lv2_sys::LV2_URID__unmap,
    lv2_sys::LV2_UI__parent,
    lv2_sys::LV2_UI__resize,
    lv2_sys::LV2_UI__portMap,
    lv2_sys::LV2_UI__touch,
    lv2_sys::LV2_UI__idleInterface,
    lv2_sys::LV2_UI__noUserResize,
    lv2_sys::LV2_UI__fixedSize,
    // 古い UI が挙げる (非推奨 — 「UI の DSO を閉じない」)。`RTLD_NODELETE` で読むので満たしている。
    UI_MAKE_RESIDENT,
    lv2_sys::LV2_INSTANCE_ACCESS_URI,
    lv2_sys::LV2_DATA_ACCESS_URI,
    lv2_sys::LV2_OPTIONS__options,
    lv2_sys::LV2_LOG__log,
];

/// 大きさを変えられない UI の名乗り。
const UI_FIXED: &[&[u8]] = &[lv2_sys::LV2_UI__noUserResize, lv2_sys::LV2_UI__fixedSize];

// ====================================================================
// discovery
// ====================================================================

/// プラグインの X11 UI (TTL から — UI の DSO は読まない)。
pub struct UiInfo {
    uri: CString,
    /// 末尾 `/` 付き (`ui.h` `instantiate` の `bundle_path`: 「MUST include the trailing directory separator」)。
    bundle: CString,
    binary: PathBuf,
    /// [`UI_FIXED`] を名乗らない。
    pub(super) resizable: bool,
    /// このホストが満たさない `lv2:requiredFeature` (空なら開ける)。
    unsupported: Vec<String>,
}

impl UiInfo {
    /// 埋め込める (X11 の) UI を探す。
    pub fn find(world: &Lv2World, plugin: *const LilvPlugin) -> Option<Self> {
        // JUCE の LV2 は、UI の feature を UI の `rdfs:seeAlso` の先 (`ui.ttl`) に書く。種別やバイナリもそこにありうるので、
        // UI の一覧を引く前に読む。
        world.load_resources(plugin, world.nodes.ui);
        let uis = unsafe { ffi::lilv_plugin_get_uis(plugin) };
        let all = unsafe { ffi::collect(uis.cast_const(), ffi::lilv_uis_begin, ffi::lilv_uis_is_end, ffi::lilv_uis_get, ffi::lilv_uis_next) };
        let found = all.into_iter().find_map(|ui| {
            let mut ui_type = std::ptr::null();
            let ok = unsafe { ffi::lilv_ui_is_supported(ui, x11_only, world.nodes.x11_ui, &raw mut ui_type) } > 0;
            ok.then(|| Self::read(world, ui)).flatten()
        });
        if !uis.is_null() {
            unsafe { ffi::lilv_uis_free(uis) };
        }
        found
    }

    fn read(world: &Lv2World, ui: *const ffi::LilvUI) -> Option<Self> {
        let uri_node = unsafe { ffi::lilv_ui_get_uri(ui) };
        let uri = CString::new(node_string(uri_node)).ok()?;
        let bundle = dir_with_slash(&node_path(unsafe { ffi::lilv_ui_get_bundle_uri(ui) })?);
        let binary = node_path(unsafe { ffi::lilv_ui_get_binary_uri(ui) })?;
        let nodes = &world.nodes;
        let required = world.objects(uri_node, nodes.required_feature);
        let optional = world.objects(uri_node, nodes.optional_feature);
        let resizable = !required.iter().chain(&optional).any(|f| uri_in(UI_FIXED, f));
        let unsupported = required.into_iter().filter(|f| !uri_in(UI_SUPPORTED, f)).collect();
        Some(Self { uri, bundle: CString::new(bundle).ok()?, binary, resizable, unsupported })
    }

    /// 開ける (このホストが満たさない必須 feature が無い)。
    pub fn usable(&self) -> bool {
        self.unsupported.is_empty()
    }
}

/// `LilvUISupportedFunc`: 埋め込めるのは X11 の UI だけ (module doc)。
unsafe extern "C" fn x11_only(container: *const c_char, ui_type: *const c_char) -> u32 {
    if container.is_null() || ui_type.is_null() {
        return 0;
    }
    let (c, u) = unsafe { (CStr::from_ptr(container), CStr::from_ptr(ui_type)) };
    u32::from(c == u)
}

// ====================================================================
// UI ⇄ DSP の口 (UI を持つプラグインだけ、load で作り、インスタンスより長く生きる)
// ====================================================================

/// audio half の側の口。
pub struct DspLink {
    /// UI で掴んでいる param (この間は変調を畳まない — r.md #140)。
    pub gestures: Arc<GestureHold>,
    /// UI → DSP の atom (`packet::write_port_atom` の形)。
    pub from_ui: rtrb::Consumer<u8>,
    /// DSP → UI の atom (同じ形)。UI が開いている間だけ積む。
    pub to_ui: rtrb::Producer<u8>,
    pub ui_open: Arc<AtomicBool>,
    /// 開いているエディタの窓 (`HostCallbacks::editor_window_id`)。
    pub window: Arc<AtomicU64>,
    /// UI が開いている間に、プラグインが `state:StateChanged` を出した。
    pub state_changed: Arc<AtomicBool>,
    /// `from_ui` から取り出した atom を、いまの `run` に渡している。
    pub taking: Arc<AtomicBool>,
}

/// main half の側の口 (`write_function` の controller / `ui:resize` 等の handle が指す先。`Box` でアドレスを固定)。
pub struct UiLink {
    layout: Arc<PortLayout>,
    shared: Arc<ControlShared>,
    pub gestures: Arc<GestureHold>,
    to_dsp: UnsafeCell<rtrb::Producer<u8>>,
    from_dsp: UnsafeCell<rtrb::Consumer<u8>>,
    ui_open: Arc<AtomicBool>,
    state_changed: Arc<AtomicBool>,
    taking: Arc<AtomicBool>,
    callbacks: HostCallbacks,
    event_transfer: LV2_URID,
    /// ring の大きさ (UI 側の読み出しの置き場も同じ大きさにする)。
    ring_bytes: usize,
    /// ポートごとに UI へ最後に送った値 (NaN = まだ)。UI が自分で書いた値は送り返さない。
    last_sent: Box<[Cell<f32>]>,
    sizer: RefCell<Option<Arc<SizerState>>>,
}

impl UiLink {
    /// `(main half の口, audio half の口, ring の大きさ)`。ring は atom ポートの最大の容量が入る大きさ。
    pub fn new(
        layout: Arc<PortLayout>,
        shared: Arc<ControlShared>,
        callbacks: HostCallbacks,
        event_transfer: LV2_URID,
    ) -> (Box<Self>, DspLink, usize) {
        let ring_bytes = (layout.max_atom_capacity() * 2 + 64).max(4096);
        let gestures = Arc::new(GestureHold::default());
        let (to_dsp, from_ui) = rtrb::RingBuffer::<u8>::new(ring_bytes);
        let (to_ui, from_dsp) = rtrb::RingBuffer::<u8>::new(ring_bytes);
        let ui_open = Arc::new(AtomicBool::new(false));
        let state_changed = Arc::new(AtomicBool::new(false));
        let taking = Arc::new(AtomicBool::new(false));
        let window = Arc::clone(&callbacks.editor_window_id);
        let last_sent = (0..layout.ports.len()).map(|_| Cell::new(f32::NAN)).collect();
        let link = Box::new(Self {
            layout,
            shared,
            gestures: Arc::clone(&gestures),
            to_dsp: UnsafeCell::new(to_dsp),
            from_dsp: UnsafeCell::new(from_dsp),
            ui_open: Arc::clone(&ui_open),
            state_changed: Arc::clone(&state_changed),
            taking: Arc::clone(&taking),
            callbacks,
            event_transfer,
            ring_bytes,
            last_sent,
            sizer: RefCell::new(None),
        });
        (link, DspLink { gestures, from_ui, to_ui, ui_open, window, state_changed, taking }, ring_bytes)
    }

    /// 読み直したポート構成に替える (UI は開いていない)。
    pub fn set_layout(&mut self, layout: Arc<PortLayout>) {
        self.layout = layout;
    }

    fn handle(&self) -> *mut c_void {
        std::ptr::from_ref(self).cast_mut().cast()
    }

    /// UI が `write_function` で制御ポートへ float を書く (UI の DSO 無しで C の口を叩く)。
    #[cfg(test)]
    pub(super) fn ui_writes_float(&self, port: u32, value: f32) {
        unsafe { write_function(self.handle(), port, 4, 0, std::ptr::from_ref(&value).cast()) };
    }

    /// 窓が開いていることにする (UI の DSO は無い)。
    #[cfg(test)]
    pub(super) fn pretend_open(&self) {
        self.ui_open.store(true, Ordering::Release);
    }

    /// UI が `write_function` で atom のメッセージを送る。
    #[cfg(test)]
    pub(super) fn ui_writes_atom(&self, port: u32, type_: u32, body: &[u8]) {
        let head = [u32::try_from(body.len()).unwrap(), type_].map(u32::to_ne_bytes).concat();
        let atom = [head.as_slice(), body].concat();
        unsafe { write_function(self.handle(), port, atom.len() as u32, self.event_transfer, atom.as_ptr().cast()) };
    }

    /// UI からの制御ポートへの書き込み (`write_function` の protocol 0)。保存する値・UI へ戻す値・次の `run` に渡す値は
    /// 1 つの写し ([`ControlShared`]) なので、`run` が回っていなくても (バイパス中) ここで全部が新しくなる。
    fn write_control(&self, port: u32, value: f32) {
        let Some((min, max)) = self.layout.ui_range(port) else {
            return;
        };
        let v = value.clamp(min, max);
        if let Some(slot) = self.last_sent.get(port as usize) {
            slot.set(v);
        }
        self.shared.set_from_main(port, v);
        if let Some(id) = self.layout.ids.of(port) {
            (self.callbacks.on_param_value)(id, f64::from(v));
        }
        self.callbacks.report_user_change("lv2 ui write");
    }

    /// プラグインが `state:StateChanged` を出していたら伝える。JUCE 製の UI は `write_function` を通さずに状態を変えるので、
    /// これでしか分からない。
    pub(super) fn report_state_changes(&self) {
        if self.state_changed.swap(false, Ordering::Acquire) {
            self.callbacks.report_user_change("lv2 state:StateChanged");
        }
    }

    /// UI からの atom のメッセージが、まだ `run` に渡り切っていないか。
    pub(super) fn has_unprocessed_atoms(&self) -> bool {
        // SAFETY: producer は plugin-main からだけ触る。
        let queued = unsafe { &*self.to_dsp.get() }.slots() < self.ring_bytes;
        // この順で読む: 取り出す側は、取り出す前に `taking` を立てる。
        queued || self.taking.load(Ordering::Acquire)
    }

    /// UI からの atom のメッセージ (`write_function` の `atom:eventTransfer`。`buffer` は `LV2_Atom` + 本体)。
    fn write_atom(&self, port: u32, size: u32, buffer: *const c_void) {
        let is_atom_in = self.layout.ports.get(port as usize).is_some_and(|p| p.input && matches!(p.kind, PortKind::Atom { .. }));
        let header = std::mem::size_of::<LV2_Atom>();
        if !is_atom_in || (size as usize) < header {
            return;
        }
        let atom = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), size as usize) };
        let type_ = u32::from_ne_bytes([atom[4], atom[5], atom[6], atom[7]]);
        // SAFETY: producer は plugin-main からだけ触る。
        let tx = unsafe { &mut *self.to_dsp.get() };
        if packet::write_port_atom(tx, port, type_, &atom[header..]) {
            self.callbacks.report_user_change("lv2 ui message");
        } else {
            tracing::warn!(port, size, "LV2 UI → DSP atom ring full; message dropped");
        }
    }
}

// ====================================================================
// 開いている UI
// ====================================================================

/// エディタ窓の sizer と UI が共有する大きさ (sizer は窓の event の中で plugin-main から呼ばれる)。
struct SizerState {
    alive: AtomicBool,
    resizable: bool,
    w: AtomicU32,
    h: AtomicU32,
    widget: AtomicU64,
    ui_handle: AtomicPtr<c_void>,
    /// UI が extension data で出す `ui:resize` (ホスト起点のリサイズを UI へ知らせる口)。無ければ null。
    ui_resize: AtomicPtr<LV2UI_Resize>,
}

impl SizerState {
    fn size(&self) -> Option<(u32, u32)> {
        let (w, h) = (self.w.load(Ordering::Relaxed), self.h.load(Ordering::Relaxed));
        (w > 0 && h > 0).then_some((w, h))
    }

    fn set_size(&self, w: u32, h: u32) {
        self.w.store(w, Ordering::Relaxed);
        self.h.store(h, Ordering::Relaxed);
    }
}

struct Lv2Sizer(Arc<SizerState>);

impl EditorSizer for Lv2Sizer {
    fn constrain_client_size(&self, w: u32, h: u32) -> (u32, u32) {
        if self.0.resizable { (w, h) } else { self.0.size().unwrap_or((w, h)) }
    }

    /// ホスト起点のリサイズ: 子窓を直し、UI が `ui:resize` を出していればそれでも知らせる。
    fn notify_client_size(&self, w: u32, h: u32) {
        if !self.is_alive() || self.0.size() == Some((w, h)) {
            return;
        }
        self.0.set_size(w, h);
        let widget = self.0.widget.load(Ordering::Acquire);
        if widget != 0 {
            crate::editor_window::resize_child_window(widget, w, h);
        }
        let r = self.0.ui_resize.load(Ordering::Acquire);
        if let Some(f) = unsafe { r.as_ref() }.and_then(|r| r.ui_resize) {
            let handle = self.0.ui_handle.load(Ordering::Acquire);
            unsafe { f(handle, c_int::try_from(w).unwrap_or(c_int::MAX), c_int::try_from(h).unwrap_or(c_int::MAX)) };
        }
    }

    fn can_resize(&self) -> ResizableProbe {
        ResizableProbe { verdict: self.0.resizable, queried: true, raw: i32::from(self.0.resizable), drag_requires_verdict: true }
    }

    fn resize_hints(&self) -> Option<ResizeHints> {
        None
    }

    fn is_alive(&self) -> bool {
        self.0.alive.load(Ordering::Acquire)
    }
}

/// `gui_create_embedded` で読んだ UI の DSO (instantiate は親窓が分かってから)。
pub struct UiLibrary {
    info_uri: CString,
    bundle: CString,
    /// UI の DSO (持つだけ — `desc` はこの中を指す。UI の cleanup の後に閉じる)。
    _lib: libloading::Library,
    desc: *const LV2UI_Descriptor,
    sizer: Arc<SizerState>,
}

impl UiLibrary {
    /// UI の DSO を読み、URI の一致する descriptor を探す (`ui.h` `lv2ui_descriptor`)。
    pub fn load(info: &UiInfo) -> Result<Self> {
        anyhow::ensure!(info.usable(), "LV2 UI requires unsupported features: {}", info.unsupported.join(", "));
        // `RTLD_NODELETE`: UI を閉じても DSO (と、それが引き込んだ toolkit — pango / cairo / GL 等) を unload しない。
        // toolkit は使ったスレッドに pthread key の destructor を残す (pango の per-thread の font map を
        // `g_object_unref` する GPrivate 等) ので、unload した後にそのスレッド (plugin-main) が終わると、glibc がもう
        // map されていないコードを呼んで落ちる (`__nptl_deallocate_tsd` の中の SIGSEGV — 2026-12-06、x42 fil4 の
        // `ui_gl` を開いて閉じたプロセスの終わりで実測。`LD_DEBUG=files` で `libpango*` の fini が直前に出る)。開き直す
        // ときは同じ map を使う。`RTLD_NOW`: 足りない symbol は読むときに失敗させる (suil と同じ)。
        let flags = libc::RTLD_NOW | libc::RTLD_LOCAL | libc::RTLD_NODELETE;
        let lib = unsafe { libloading::os::unix::Library::open(Some(&info.binary), flags) }
            .map(libloading::Library::from)
            .with_context(|| format!("dlopen LV2 UI {}", info.binary.display()))?;
        let entry: libloading::Symbol<'_, unsafe extern "C" fn(u32) -> *const LV2UI_Descriptor> =
            unsafe { lib.get(b"lv2ui_descriptor\0") }.context("LV2 UI binary has no lv2ui_descriptor")?;
        let desc = (0..u32::MAX)
            .map(|i| unsafe { entry(i) })
            .take_while(|d| !d.is_null())
            .find(|&d| {
                let uri = unsafe { (*d).URI };
                !uri.is_null() && unsafe { CStr::from_ptr(uri) } == info.uri.as_c_str()
            })
            .with_context(|| format!("LV2 UI {:?} not found in {}", info.uri, info.binary.display()))?;
        let sizer = Arc::new(SizerState {
            alive: AtomicBool::new(true),
            resizable: info.resizable,
            w: AtomicU32::new(0),
            h: AtomicU32::new(0),
            widget: AtomicU64::new(0),
            ui_handle: AtomicPtr::new(std::ptr::null_mut()),
            ui_resize: AtomicPtr::new(std::ptr::null_mut()),
        });
        Ok(Self { info_uri: info.uri.clone(), bundle: info.bundle.clone(), _lib: lib, desc, sizer })
    }

    pub fn sizer(&self) -> Box<dyn EditorSizer> {
        Box::new(Lv2Sizer(Arc::clone(&self.sizer)))
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        self.sizer.size()
    }
}

/// instantiate に要る、DSP 側の情報。
pub struct InstantiateArgs<'a> {
    pub world: &'a Lv2World,
    pub plugin_uri: &'a CStr,
    pub instance: LV2_Handle,
    pub extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
    pub log: *mut c_void,
    pub sample_rate: f64,
    pub scale: f64,
}

/// UI に渡す feature の中身 (`Box` でアドレスを固定。UI の寿命の間有効)。
struct UiFeatures {
    resize: LV2UI_Resize,
    port_map: LV2UI_Port_Map,
    touch: LV2UI_Touch,
    data_access: LV2_Extension_Data_Feature,
    sample_rate: f32,
    update_rate: f32,
    scale: f32,
    options: Vec<LV2_Options_Option>,
    features: Vec<LV2_Feature>,
    ptrs: Vec<*const LV2_Feature>,
}

impl UiFeatures {
    fn new(link: &UiLink, parent: u64, args: &InstantiateArgs<'_>) -> Box<Self> {
        let urid = args.world.urid();
        #[allow(clippy::cast_possible_truncation)]
        let mut f = Box::new(Self {
            resize: LV2UI_Resize { handle: link.handle(), ui_resize: Some(host_ui_resize) },
            port_map: LV2UI_Port_Map { handle: link.handle(), port_index: Some(port_index) },
            touch: LV2UI_Touch { handle: link.handle(), touch: Some(touch) },
            data_access: LV2_Extension_Data_Feature { data_access: args.extension_data },
            sample_rate: args.sample_rate as f32,
            update_rate: 1000.0 / crate::os_loop::HostTimers::IDLE_FAST_MS as f32,
            scale: args.scale as f32,
            options: Vec::new(),
            features: Vec::new(),
            ptrs: Vec::new(),
        });
        let float = args.world.urids.atom_float;
        let key = |k: &[u8]| urid.map_bytes(k);
        f.options = vec![
            option(key(lv2_sys::LV2_PARAMETERS__sampleRate), float, &raw const f.sample_rate),
            option(key(lv2_sys::LV2_UI__updateRate), float, &raw const f.update_rate),
            option(key(lv2_sys::LV2_UI__scaleFactor), float, &raw const f.scale),
            OPTIONS_END,
        ];
        let options = f.options.as_mut_ptr().cast();
        let (resize, port_map, touch, data_access) =
            ((&raw mut f.resize).cast(), (&raw mut f.port_map).cast(), (&raw mut f.touch).cast(), (&raw mut f.data_access).cast());
        f.features = vec![
            feature(lv2_sys::LV2_URID__map, urid.map_ptr().cast()),
            feature(lv2_sys::LV2_URID__unmap, urid.unmap_ptr().cast()),
            // `ui:parent` の data は親窓そのもの (X11 の Window id をポインタの幅で)。
            feature(lv2_sys::LV2_UI__parent, parent as *mut c_void),
            feature(lv2_sys::LV2_UI__resize, resize),
            feature(lv2_sys::LV2_UI__portMap, port_map),
            feature(lv2_sys::LV2_UI__touch, touch),
            // ホストが `idle()` を呼ぶ印 (data は無い — `ui.h` `LV2UI_Idle_Interface`)。
            feature(lv2_sys::LV2_UI__idleInterface, std::ptr::null_mut()),
            feature(lv2_sys::LV2_INSTANCE_ACCESS_URI, args.instance),
            feature(lv2_sys::LV2_DATA_ACCESS_URI, data_access),
            feature(lv2_sys::LV2_OPTIONS__options, options),
            feature(lv2_sys::LV2_LOG__log, args.log),
        ];
        f.ptrs = null_terminated(&f.features);
        f
    }
}

/// 開いている UI。drop で cleanup (DSO は `RTLD_NODELETE` で残る)。
pub struct UiInstance {
    lib: UiLibrary,
    handle: LV2UI_Handle,
    widget: u64,
    idle: *const LV2UI_Idle_Interface,
    /// UI が閉じたいと言った (`idle` が 0 以外を返した — 以後 `idle` を呼ばない。`ui.h`: 「the host should stop
    /// calling idle()」)。
    closed: bool,
    link: *const UiLink,
    /// DSP → UI の atom を 1 つ読み出す置き場 (ring と同じ大きさ + 8 byte — `packet::read_port_atom`)。
    scratch: Vec<u64>,
    _features: Box<UiFeatures>,
}

impl UiInstance {
    /// `parent` (エディタ窓) の子として UI を作る。`link` は UI より長く生きる。
    pub fn instantiate(lib: UiLibrary, link: &UiLink, parent: u64, args: &InstantiateArgs<'_>) -> Result<Box<Self>> {
        let f = UiFeatures::new(link, parent, args);
        let desc = unsafe { &*lib.desc };
        let instantiate = desc.instantiate.context("LV2 UI descriptor has no instantiate")?;
        // 前に開いていた UI 宛ての、まだ配っていない DSP → UI の atom を捨てる (別の UI に届けない)。
        let mut scratch = vec![0u64; link.ring_bytes.div_ceil(8) + 1];
        while packet::read_port_atom(unsafe { &mut *link.from_dsp.get() }, &mut scratch).is_some() {}
        *link.sizer.borrow_mut() = Some(Arc::clone(&lib.sizer));
        let mut widget: LV2UI_Widget = std::ptr::null_mut();
        let handle = unsafe {
            instantiate(lib.desc, args.plugin_uri.as_ptr(), lib.bundle.as_ptr(), Some(write_function), link.handle(), &raw mut widget, f.ptrs.as_ptr())
        };
        if handle.is_null() {
            *link.sizer.borrow_mut() = None;
            anyhow::bail!("LV2 UI instantiate returned NULL ({:?})", lib.info_uri);
        }
        let widget = widget as u64;
        let ext = |uri: &[u8]| desc.extension_data.map_or(std::ptr::null(), |e| unsafe { e(uri.as_ptr().cast()) });
        let idle = ext(lv2_sys::LV2_UI__idleInterface).cast::<LV2UI_Idle_Interface>();
        lib.sizer.widget.store(widget, Ordering::Release);
        lib.sizer.ui_handle.store(handle, Ordering::Release);
        lib.sizer.ui_resize.store(ext(lv2_sys::LV2_UI__resize).cast::<LV2UI_Resize>().cast_mut(), Ordering::Release);
        if lib.sizer.size().is_none()
            && let Some((w, h)) = crate::editor_window::child_window_size(widget)
        {
            lib.sizer.set_size(w, h);
        }
        let ui = Box::new(Self { lib, handle, widget, idle, closed: false, link, scratch, _features: f });
        // 開いた直後に全ての制御ポートの値を送る (jalv も instantiate の直後に全ポートの初期値を送る)。
        for c in &link.last_sent {
            c.set(f32::NAN);
        }
        ui.notify_controls();
        link.state_changed.store(false, Ordering::Relaxed);
        link.ui_open.store(true, Ordering::Release);
        tracing::info!(
            ui = ?ui.lib.info_uri,
            widget = format!("{widget:#x}"),
            size = ?ui.lib.sizer.size(),
            resizable = ui.lib.sizer.resizable,
            idle = !idle.is_null(),
            "LV2 UI instantiated"
        );
        Ok(ui)
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        self.lib.sizer.size()
    }

    pub fn sizer(&self) -> Box<dyn EditorSizer> {
        self.lib.sizer()
    }

    fn link(&self) -> &UiLink {
        // SAFETY: link は UI より長く生きる (`Lv2Plugin` が UI を先に畳む)。
        unsafe { &*self.link }
    }

    /// 周期の仕事: DSP → UI の通知と `idle()`。UI が閉じたいと言えば (`idle` が 0 以外) ホストに閉じさせる。
    pub fn tick(&mut self) {
        self.forward_atoms();
        self.notify_controls();
        self.link().report_state_changes();
        if self.closed {
            return;
        }
        if let Some(idle) = unsafe { self.idle.as_ref() }.and_then(|i| i.idle)
            && unsafe { idle(self.handle) } != 0
        {
            self.closed = true;
            (self.link().callbacks.on_closed)();
        }
    }

    fn port_event(&self, port: u32, size: u32, format: u32, buffer: *const c_void) {
        if let Some(f) = unsafe { (*self.lib.desc).port_event } {
            unsafe { f(self.handle, port, size, format, buffer) };
        }
    }

    /// 制御ポートの値 (入力 = automation / 復元で変わった値、出力 = メーター等) が前に送った値と違えば送る。
    fn notify_controls(&self) {
        let link = self.link();
        for &i in link.layout.control_inputs.iter().chain(&link.layout.control_outputs) {
            let (Some(v), Some(last)) = (link.shared.get(i), link.last_sent.get(i as usize)) else {
                continue;
            };
            if last.replace(v).to_bits() != v.to_bits() {
                self.port_event(i, std::mem::size_of::<f32>() as u32, 0, std::ptr::from_ref(&v).cast());
            }
        }
    }

    /// DSP の atom 出力の event を UI へ (`port_event` の format = `atom:eventTransfer`、buffer = `LV2_Atom` + 本体)。
    fn forward_atoms(&mut self) {
        // SAFETY: link は UI より長く生きる。consumer は plugin-main からだけ触る。
        let link = unsafe { &*self.link };
        let rx = unsafe { &mut *link.from_dsp.get() };
        let mut scratch = std::mem::take(&mut self.scratch);
        while let Some((port, atom)) = packet::read_port_atom(rx, &mut scratch) {
            self.port_event(port, atom.len() as u32, link.event_transfer, atom.as_ptr().cast());
        }
        self.scratch = scratch;
    }
}

impl Drop for UiInstance {
    fn drop(&mut self) {
        // SAFETY: link は UI より長く生きる (`Lv2Plugin` が UI を先に畳む)。
        let link = unsafe { &*self.link };
        link.ui_open.store(false, Ordering::Release);
        self.lib.sizer.alive.store(false, Ordering::Release);
        if let Some(cleanup) = unsafe { (*self.lib.desc).cleanup } {
            unsafe { cleanup(self.handle) };
        }
        *link.sizer.borrow_mut() = None;
        tracing::info!(ui = ?self.lib.info_uri, widget = format!("{:#x}", self.widget), "LV2 UI cleaned up");
    }
}

// ====================================================================
// UI が呼ぶ口 (plugin-main スレッド)
// ====================================================================

fn link_from<'a>(handle: *mut c_void) -> Option<&'a UiLink> {
    unsafe { handle.cast::<UiLink>().as_ref() }
}

/// `LV2UI_Write_Function`。
unsafe extern "C" fn write_function(controller: *mut c_void, port: u32, size: u32, protocol: u32, buffer: *const c_void) {
    let Some(link) = link_from(controller) else { return };
    if buffer.is_null() {
        return;
    }
    if protocol == 0 {
        if size as usize == std::mem::size_of::<f32>() {
            link.write_control(port, unsafe { buffer.cast::<f32>().read_unaligned() });
        }
    } else if protocol == link.event_transfer {
        link.write_atom(port, size, buffer);
    }
}

/// `ui:resize` (UI → ホスト): エディタ窓をその大きさに (CLAP / VST3 と同じ口 — `HostCallbacks::plugin_resize`)。
/// `ui.h`: 0 = 成功。
unsafe extern "C" fn host_ui_resize(handle: *mut c_void, w: c_int, h: c_int) -> c_int {
    let Some(link) = link_from(handle) else { return 1 };
    let (Ok(w), Ok(h)) = (u32::try_from(w), u32::try_from(h)) else { return 1 };
    if w == 0 || h == 0 {
        return 1;
    }
    if let Some(s) = link.sizer.borrow().as_ref() {
        s.set_size(w, h);
    }
    c_int::from(link.callbacks.plugin_resize(w, h) == PluginResizeOutcome::Rejected)
}

/// `ui:portMap`: symbol → index。
unsafe extern "C" fn port_index(handle: *mut c_void, symbol: *const c_char) -> u32 {
    match (link_from(handle), symbol.is_null()) {
        (Some(link), false) => link.layout.index_of_symbol(unsafe { CStr::from_ptr(symbol) }).unwrap_or(INVALID_PORT_INDEX),
        _ => INVALID_PORT_INDEX,
    }
}

/// `ui:touch`: ユーザーがその param を掴んだ / 離した (VST3 の beginEdit / endEdit と同じ口)。
unsafe extern "C" fn touch(handle: *mut c_void, port: u32, grabbed: bool) {
    let Some(link) = link_from(handle) else { return };
    let Some(id) = link.layout.ids.of(port) else { return };
    if grabbed {
        link.gestures.grab(&link.callbacks, id);
    } else {
        link.gestures.release(&link.callbacks, id);
    }
}
