// Rust 2024 wants every UB operation inside an unsafe fn to be in an
// explicit `unsafe { }` block. These files cross FFI boundaries on every
// line; wrapping the entire fn body is the pragmatic choice.
#![allow(unsafe_op_in_unsafe_fn)]

//! Host-side VST3 COM objects exposed to plugins.
//!
//! - `Vst3HostApp` — the context (`IHostApplication` + `Linux::IRunLoop`) handed to `IComponent::initialize`
//!   / `IEditController::initialize` and `IPluginFactory3::setHostContext`.
//! - `Vst3ComponentHandler` — receives `beginEdit` / `performEdit` / `endEdit`
//!   / `restartComponent` from the controller. MVP: log-and-return-OK.
//! - `Vst3PlugFrame` — receives `resizeView` from the editor's `IPlugView`
//!   so we can route plugin-initiated resize requests back to daw_gui.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use com_scrape_types::Class;
use vst3::Steinberg::{
    FUnknown,
    FIDString, IPlugFrame, IPlugFrameTrait, IPlugView, TUID, ViewRect, kInvalidArgument,
    kNotImplemented, kResultFalse, kResultOk, kResultTrue, tresult, TBool,
    Vst::{
        IAttributeList, IAttributeListTrait, IComponentHandler, IComponentHandler2,
        IComponentHandler2Trait, IComponentHandlerTrait, IEditController, IEditControllerTrait, IHostApplication, IHostApplicationTrait, IMessage, IMessageTrait, IUnitHandler,
        IUnitHandlerTrait, ParamID, ParamValue, ProgramListID, String128, TChar, UnitID,
    },
};
use vst3::Steinberg::Vst::IAttributeList_::AttrID;
use vst3::{ComPtr, ComWrapper, Interface};

use crate::plugin_instance::HostCallbacks;
use crate::process_watch::Gate;
use crate::gui_param_edits::GuiParamEdits;
use crate::vst3_controller_feed::ControllerFeed;

// --- IHostApplication ------------------------------------------------------

/// ホストの context。`initialize` に渡すもの (instance に 1 つ) と、`IPluginFactory3::setHostContext` に渡すもの (DSO に
/// 1 つ、[`crate::module_cache::Vst3Module`])。
///
/// Linux には共通の event loop が無いので、エディタを閉じている間に main thread で動くには、プラグインはここから
/// `Linux::IRunLoop` を取る。規格の口は `setHostContext` だけだが、Renoise Redux は `initialize` の方しか見ず、そこに無いと
/// 閉じている間に遅れの変更 (`kLatencyChanged`) を知らせてこなかった (2026-12-29、1.4.5)。
pub struct Vst3HostApp {
    /// 登録した fd / タイマーを配ってよいか。
    gate: Gate,
}

impl Vst3HostApp {
    pub fn new(gate: Gate) -> Self {
        Self { gate }
    }

    /// ここから取った run loop に登録された fd / タイマーの持ち主 ([`crate::run_loop::Owner`])。
    pub fn run_loop_owner(&self) -> crate::run_loop::Owner {
        std::ptr::from_ref(self) as usize
    }
}

impl Class for Vst3HostApp {
    type Interfaces = (IHostApplication, vst3::Steinberg::Linux::IRunLoop);
}

impl IHostApplicationTrait for Vst3HostApp {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() {
            return kResultOk;
        }
        let dst = &mut *name;
        // String128 is [TChar; 128] where TChar = char16 = u16. Write our
        // host name as a null-terminated UTF-16 string.
        const HOST_NAME: &str = "daw_01";
        let mut i = 0;
        for u in HOST_NAME.encode_utf16() {
            if i + 1 >= dst.len() {
                break;
            }
            dst[i] = u;
            i += 1;
        }
        if i < dst.len() {
            dst[i] = 0;
        }
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        cid: *mut TUID,
        _iid: *mut TUID,
        obj: *mut *mut c_void,
    ) -> tresult {
        // C2 (r.md #8): processor↔controller messaging を使う VST3 のため host が
        // IMessage / IAttributeList を生成する。 plugin は
        // createInstance(IMessage::IID, IMessage::IID, &obj) で IMessage を要求し、
        // IAttributeList はその IMessage が getAttributes で内包する。 旧実装は
        // kNotImplemented で messaging plugin が状態同期不能だった。 返す pointer は
        // refcount を caller へ transfer (into_raw)。
        if cid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        // TUID ([i8;16]) と Interface::IID ([u8;16]) は同じ 16 byte を表すので byte 比較。
        let cid_bytes: [u8; 16] = std::mem::transmute(*cid);
        if cid_bytes == IMessage::IID
            && let Some(ptr) = ComWrapper::new(Vst3Message::new()).to_com_ptr::<IMessage>()
        {
            *obj = ptr.into_raw().cast::<c_void>();
            return kResultOk;
        }
        if cid_bytes == IAttributeList::IID
            && let Some(ptr) =
                ComWrapper::new(Vst3AttributeList::default()).to_com_ptr::<IAttributeList>()
        {
            *obj = ptr.into_raw().cast::<c_void>();
            return kResultOk;
        }
        kNotImplemented
    }
}

impl Vst3HostApp {
    /// プラグインに渡す context。登録を回す人がいない所 (走査・ベンチ) では、run loop を持たない方を渡す。
    pub fn context(this: &ComWrapper<Self>) -> Option<ComPtr<FUnknown>> {
        if crate::run_loop::is_running() { this.to_com_ptr() } else { ComWrapper::new(Vst3ProbeHostApp).to_com_ptr() }
    }
}

/// `Vst3HostApp` から `Linux::IRunLoop` を除いたもの ([`Vst3HostApp::context`])。取れるのに必ず断る run loop は、無いのと
/// 違う道にプラグインを入れうる。
struct Vst3ProbeHostApp;

impl Class for Vst3ProbeHostApp {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for Vst3ProbeHostApp {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        Vst3HostApp::new(Gate::default()).getName(name)
    }

    unsafe fn createInstance(&self, cid: *mut TUID, iid: *mut TUID, obj: *mut *mut c_void) -> tresult {
        Vst3HostApp::new(Gate::default()).createInstance(cid, iid, obj)
    }
}

// --- IMessage / IAttributeList (C2 / r.md #8) ------------------------------
//
// processor↔controller messaging 用に host が提供する COM オブジェクト。 messaging は
// component / controller 間の単一スレッドなので Mutex contention は無いが、 ComWrapper
// の Send/Sync 境界を満たすため interior mutability に Mutex を使う。

/// `IAttributeList` の 1 attribute。
enum AttrValue {
    Int(i64),
    Float(f64),
    /// UTF-16 (TChar)、 null 終端なしで保持。
    Str(Vec<u16>),
    Bin(Vec<u8>),
}

/// `AttrID` (C string) を所有 key 化する。
unsafe fn attr_key(id: AttrID) -> Vec<u8> {
    if id.is_null() {
        Vec::new()
    } else {
        CStr::from_ptr(id).to_bytes().to_vec()
    }
}

#[derive(Default)]
pub struct Vst3AttributeList {
    attrs: Mutex<HashMap<Vec<u8>, AttrValue>>,
}

impl Class for Vst3AttributeList {
    type Interfaces = (IAttributeList,);
}

impl IAttributeListTrait for Vst3AttributeList {
    unsafe fn setInt(&self, id: AttrID, value: i64) -> tresult {
        self.attrs.lock().unwrap().insert(attr_key(id), AttrValue::Int(value));
        kResultOk
    }
    unsafe fn getInt(&self, id: AttrID, value: *mut i64) -> tresult {
        if value.is_null() {
            return kInvalidArgument;
        }
        match self.attrs.lock().unwrap().get(&attr_key(id)) {
            Some(AttrValue::Int(v)) => {
                *value = *v;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setFloat(&self, id: AttrID, value: f64) -> tresult {
        self.attrs.lock().unwrap().insert(attr_key(id), AttrValue::Float(value));
        kResultOk
    }
    unsafe fn getFloat(&self, id: AttrID, value: *mut f64) -> tresult {
        if value.is_null() {
            return kInvalidArgument;
        }
        match self.attrs.lock().unwrap().get(&attr_key(id)) {
            Some(AttrValue::Float(v)) => {
                *value = *v;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setString(&self, id: AttrID, string: *const TChar) -> tresult {
        let mut v = Vec::new();
        if !string.is_null() {
            let mut p = string;
            while *p != 0 {
                v.push(*p);
                p = p.add(1);
            }
        }
        self.attrs.lock().unwrap().insert(attr_key(id), AttrValue::Str(v));
        kResultOk
    }
    unsafe fn getString(&self, id: AttrID, string: *mut TChar, size_in_bytes: u32) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let map = self.attrs.lock().unwrap();
        let Some(AttrValue::Str(v)) = map.get(&attr_key(id)) else {
            return kResultFalse;
        };
        // 末尾 null (1 TChar = 2 bytes) すら入らない buffer には書かない
        // (`*string.add(0) = 0` が 0/1-byte buffer で OOB になるのを防ぐ)。
        if (size_in_bytes as usize) < 2 {
            return kInvalidArgument;
        }
        // size_in_bytes / 2 = TChar 容量、 末尾 null 用に 1 残す。
        let cap = (size_in_bytes as usize / 2).saturating_sub(1);
        let n = v.len().min(cap);
        for (i, &ch) in v.iter().take(n).enumerate() {
            *string.add(i) = ch;
        }
        *string.add(n) = 0;
        kResultOk
    }
    unsafe fn setBinary(&self, id: AttrID, data: *const c_void, size_in_bytes: u32) -> tresult {
        let bytes = if data.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(data.cast::<u8>(), size_in_bytes as usize).to_vec()
        };
        self.attrs.lock().unwrap().insert(attr_key(id), AttrValue::Bin(bytes));
        kResultOk
    }
    unsafe fn getBinary(
        &self,
        id: AttrID,
        data: *mut *const c_void,
        size_in_bytes: *mut u32,
    ) -> tresult {
        if data.is_null() || size_in_bytes.is_null() {
            return kInvalidArgument;
        }
        let map = self.attrs.lock().unwrap();
        let Some(AttrValue::Bin(v)) = map.get(&attr_key(id)) else {
            return kResultFalse;
        };
        // messaging は単一スレッドで caller は即座に読むので、 lock 解放後も HashMap
        // が所有する Vec への pointer は次の mutate まで有効。
        *data = v.as_ptr().cast::<c_void>();
        *size_in_bytes = v.len() as u32;
        kResultOk
    }
}

/// `IMessage` — message id + 内包する `IAttributeList`。
pub struct Vst3Message {
    id: Mutex<Vec<u8>>,
    attrs: ComWrapper<Vst3AttributeList>,
}

impl Vst3Message {
    fn new() -> Self {
        Self {
            id: Mutex::new(vec![0]),
            attrs: ComWrapper::new(Vst3AttributeList::default()),
        }
    }
}

impl Class for Vst3Message {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for Vst3Message {
    unsafe fn getMessageID(&self) -> FIDString {
        // 内部 buffer への non-owning pointer (setMessageID まで有効)。
        self.id.lock().unwrap().as_ptr().cast::<c_char>()
    }
    unsafe fn setMessageID(&self, id: FIDString) {
        let bytes = if id.is_null() {
            vec![0]
        } else {
            let mut b = CStr::from_ptr(id).to_bytes().to_vec();
            b.push(0);
            b
        };
        *self.id.lock().unwrap() = bytes;
    }
    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        // VST3 convention: non-owning (message が attr list を所有)。
        match self.attrs.as_com_ref::<IAttributeList>() {
            Some(r) => r.as_ptr(),
            None => std::ptr::null_mut(),
        }
    }
}

// --- IComponentHandler -----------------------------------------------------

/// [`Vst3ComponentHandler::from_host`] の「渡していない」(`ParamID` は 32bit なので重ならない)。
const NO_PARAM: u64 = u64::MAX;

pub struct Vst3ComponentHandler {
    callbacks: HostCallbacks,
    /// Bridges GUI parameter edits to the audio processor (r.md #4). The VST3
    /// edit controller (this handler's caller) and the audio processor are
    /// decoupled, so `performEdit` must hand the value to the processor via the
    /// next `process()`'s `inputParameterChanges` — this table carries it
    /// across to the audio thread. Shared (`Arc`) with the owning `Vst3Plugin`,
    /// which takes from it in `process()`.
    gui_param_edits: Arc<GuiParamEdits>,
    /// 発音側から controller へ返す値 (param の表を引いた後に [`Self::bind`]、引き直したら [`Self::set_feed`] が入れる)。
    feed: Mutex<Option<Arc<ControllerFeed>>>,
    /// controller もこの handler を握るので、[`Self::unbind`] で切る。
    controller: Mutex<Option<ComPtr<IEditController>>>,
    /// ホストが controller に値を渡している間、その param ([`NO_PARAM`] = 渡していない)。その中から届く通知は、ユーザーの
    /// 操作ではない。
    from_host: AtomicU64,
}

impl Vst3ComponentHandler {
    pub fn new(callbacks: HostCallbacks, gui_param_edits: Arc<GuiParamEdits>) -> Self {
        Self {
            callbacks,
            gui_param_edits,
            feed: Mutex::default(),
            controller: Mutex::default(),
            from_host: AtomicU64::new(NO_PARAM),
        }
    }

    /// controller の param を引き終えた。
    pub fn bind(&self, feed: Arc<ControllerFeed>, controller: ComPtr<IEditController>) {
        self.set_feed(feed);
        *self.controller.lock().unwrap_or_else(PoisonError::into_inner) = Some(controller);
    }

    pub fn set_feed(&self, feed: Arc<ControllerFeed>) {
        *self.feed.lock().unwrap_or_else(PoisonError::into_inner) = Some(feed);
    }

    /// instance を畳む。
    pub fn unbind(&self) {
        self.controller.lock().unwrap_or_else(PoisonError::into_inner).take();
    }

    /// ホストが controller に param `id` の値を渡す (plugin-main)。
    pub fn as_host(&self, id: ParamID, f: impl FnOnce()) {
        self.from_host.store(id.into(), Ordering::Relaxed);
        f();
        self.from_host.store(NO_PARAM, Ordering::Relaxed);
    }

    fn by_user(&self) -> bool {
        self.from_host.load(Ordering::Relaxed) == NO_PARAM
    }
}

impl Class for Vst3ComponentHandler {
    // r.md #138: `IUnitHandler` は `ivstunits.h` で「Retrieve via queryInterface from
    // IComponentHandler」なので同じ object に載せる。`IComponentHandler2` も同じ (`ivsteditcontroller.h`:
    // "Extended host callback interface … One part handles: Setting dirty state of the plug-in")。
    type Interfaces = (IComponentHandler, IComponentHandler2, IUnitHandler);
}

impl IComponentHandler2Trait for Vst3ComponentHandler {
    /// `ivsteditcontroller.h`: "Tells host that the plug-in is dirty (something besides parameters has
    /// changed since last save), if true the host should apply a save before quitting." — r.md #160。
    unsafe fn setDirty(&self, state: TBool) -> tresult {
        if state != 0 {
            self.callbacks.report_user_change("vst3 setDirty(true)");
        }
        kResultOk
    }

    /// エディタ窓を開く要求。daw_01 は plugin からの要求で窓を開かない。
    unsafe fn requestOpenEditor(&self, _name: FIDString) -> tresult {
        kNotImplemented
    }

    /// 複数 param の編集をまとめる印 (undo のまとめ用)。plugin の値は Song の undo に載らないので何もしない。
    unsafe fn startGroupEdit(&self) -> tresult {
        kResultOk
    }

    unsafe fn finishGroupEdit(&self) -> tresult {
        kResultOk
    }
}

impl IUnitHandlerTrait for Vst3ComponentHandler {
    unsafe fn notifyUnitSelection(&self, _unit_id: UnitID) -> tresult {
        kResultOk
    }

    /// `ivstunits.h`: "Tell host that the plug-in controller changed a program list
    /// (rename, load, PitchName changes)." — 鍵盤の名前を取り直す (r.md #138)。
    /// どの list / program が変わったかは区別せず全部取り直す (128 鍵を引くだけで安い)。
    unsafe fn notifyProgramListChange(&self, list_id: ProgramListID, program_index: i32) -> tresult {
        tracing::info!(list_id, program_index, "VST3 notifyProgramListChange");
        (self.callbacks.on_key_names_changed)();
        kResultOk
    }
}

impl IComponentHandlerTrait for Vst3ComponentHandler {
    unsafe fn beginEdit(&self, id: ParamID) -> tresult {
        // plugin GUI で knob を触り始めた。 daw_gui の last-touched param を
        // 更新する (= `A` キーで automation lane を作る起点)。 callback は
        // main/GUI thread から呼ばれ、 evt_tx (channel) 送信のみなので
        // audio thread とは無関係 (ロックなし)。
        // r.md #140: 掴んでいる間はこの param の変調を止める (audio thread が読む)。
        if self.by_user() {
            self.gui_param_edits.gestures.grab(&self.callbacks, id);
        }
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, value_normalized: ParamValue) -> tresult {
        // plugin GUI 内での param 値変更。 VST3 の値は常に normalized [0,1]。daw_gui の cache / audio processor への
        // 橋渡し (r.md #4 — VST3 は edit controller (この GUI) と audio processor (DSP) が分離していて互いに通信しない
        // ので、host が次の process() の inputParameterChanges に載せない限り音は変わらない) / 未保存の報告。
        if self.from_host.load(Ordering::Relaxed) == u64::from(id) {
            // 渡した値のこだま。元は発音側の値なので、戻すと、先へ進んだ発音側を古い値へ引き戻す。
            return kResultOk;
        }
        if self.by_user() {
            self.gui_param_edits.perform_edit(&self.callbacks, id, value_normalized, "vst3 performEdit");
        } else {
            // 渡した値に連れて動いた別の param (プログラムの切り替え等)。値は要るが、ユーザーの変更ではない。
            (self.callbacks.on_param_value)(id, value_normalized);
            self.gui_param_edits.set(id, value_normalized);
        }
        // 発音側の古い値が、いまの手の値を戻さないように。
        if let Some(feed) = &*self.feed.lock().unwrap_or_else(PoisonError::into_inner) {
            feed.forget(id);
        }
        kResultOk
    }

    unsafe fn endEdit(&self, id: ParamID) -> tresult {
        if self.by_user() {
            self.gui_param_edits.gestures.release(&self.callbacks, id);
        }
        kResultOk
    }

    unsafe fn restartComponent(&self, flags: i32) -> tresult {
        // C3 (r.md #8): plugin が bus / parameter / latency topology の変更を通知。
        // raw int だけ無視していたのを named bit に分解して診断ログ化する (どの
        // topology が変わったか分かる)。 deactivate→activate / latency 再 query /
        // param 再列挙の実 reaction は既存の `ReinitAllPlugins` 経路 (host→audio
        // thread の安全な reinit coordination + re-emit) で行う follow-up。 現状の
        // clean 再 activate は user の plugin toggle (= ReinitAllPlugins) で得られる。
        use vst3::Steinberg::Vst::RestartFlags_;
        let f = flags as u32;
        let mut kinds: Vec<&str> = Vec::new();
        for (bit, name) in [
            (RestartFlags_::kReloadComponent as u32, "ReloadComponent"),
            (RestartFlags_::kIoChanged as u32, "IoChanged"),
            (RestartFlags_::kParamValuesChanged as u32, "ParamValuesChanged"),
            (RestartFlags_::kLatencyChanged as u32, "LatencyChanged"),
            (RestartFlags_::kParamTitlesChanged as u32, "ParamTitlesChanged"),
            (RestartFlags_::kIoTitlesChanged as u32, "IoTitlesChanged"),
            (RestartFlags_::kRoutingInfoChanged as u32, "RoutingInfoChanged"),
        ] {
            if bit != 0 && f & bit != 0 {
                kinds.push(name);
            }
        }
        tracing::info!(flags, ?kinds, "VST3 plugin requested restartComponent");
        // 発音側へまだ渡していない編集を、切り替わる前の値のまま流さない。
        if f & RestartFlags_::kParamValuesChanged as u32 != 0 {
            let controller = self.controller.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(controller) = controller {
                self.gui_param_edits.refresh(|id| unsafe { controller.getParamNormalized(id) });
            }
        }
        // C3 (r.md #8): re-activate / I/O / latency 変更を plugin-main loop に通知し、
        // 該当 plugin を安全に reinit + latency 再 query させる。
        (self.callbacks.on_restart_component)(flags);
        // r.md #160: 窓の中のプリセット切替 (`ivsteditcontroller.h` の kParamValuesChanged: "Multiple parameter
        // values have changed (as result of a program change for example)")。読み込みの state 復元で呼ぶ plugin も
        // あるが、そのときは窓が開いていないので数えない (`crate::user_edit`)。
        if self.by_user() && f & RestartFlags_::kParamValuesChanged as u32 != 0 {
            self.callbacks.report_user_change("vst3 restartComponent(kParamValuesChanged)");
        }
        kResultOk
    }
}

// --- IPlugFrame ------------------------------------------------------------

#[derive(Default)]
pub struct Vst3PlugFrame {
    /// エディタが開いている間だけ `Some` ([`Self::open`])。
    callbacks: Mutex<Option<Arc<HostCallbacks>>>,
    gate: Gate,
}

impl Vst3PlugFrame {
    pub fn new(gate: Gate) -> Self {
        Self { gate, ..Self::default() }
    }

    /// エディタを開く。`resizeView` を `callbacks` の窓へ届ける。
    pub fn open(&self, callbacks: &Arc<HostCallbacks>) {
        *self.callbacks.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(callbacks));
    }

    /// エディタを閉じ始める。この物はプラグインが覚えていて残るが、以後の `resizeView` は断る (閉じる途中の頼みも、
    /// 同じ場所に載り直した別のプラグインの窓へ届かない)。
    pub fn close(&self) {
        self.callbacks.lock().unwrap_or_else(PoisonError::into_inner).take();
    }

    pub fn is_open(&self) -> bool {
        self.callbacks.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// ここから取った run loop に登録された fd / タイマーの持ち主 ([`crate::run_loop::Owner`])。
    pub fn run_loop_owner(&self) -> crate::run_loop::Owner {
        std::ptr::from_ref(self) as usize
    }
}

/// `IPlugFrame` の queryInterface で `Linux::IRunLoop` も渡す (`iplugview.h`: "On Linux the host has to
/// provide this interface to the plug-in as additional interface on the IPlugFrame")。
impl Class for Vst3PlugFrame {
    type Interfaces = (IPlugFrame, vst3::Steinberg::Linux::IRunLoop);
}

/// `Linux::IRunLoop` (SDK editorhost の `platform/linux/runloop.cpp` と同じ役)。登録簿は [`crate::run_loop`]。
/// plugin-main (= UI スレッド) 以外からの登録は run loop が断る。登録の持ち主は `$host::run_loop_owner`。
macro_rules! impl_run_loop {
    ($host:ty) => {
        impl vst3::Steinberg::Linux::IRunLoopTrait for $host {
            unsafe fn registerEventHandler(
                &self,
                handler: *mut vst3::Steinberg::Linux::IEventHandler,
                fd: vst3::Steinberg::Linux::FileDescriptor,
            ) -> tresult {
                // SAFETY: plugin が渡した生きた handler。登録の間は参照を持つ (AddRef)。
                let Some(handler) = (unsafe { vst3::ComRef::from_raw(handler) }).map(|h| h.to_com_ptr()) else {
                    return kInvalidArgument;
                };
                let read = clap_sys::ext::posix_fd_support::CLAP_POSIX_FD_READ;
                // SDK editorhost (`runloop.cpp`) と同じ返し分け: 負の fd / 二重登録は kInvalidArgument。
                match crate::run_loop::register_fd(self.run_loop_owner(), &self.gate, fd, read, crate::run_loop::FdTarget::Vst3(handler)) {
                    crate::run_loop::Registered::Yes => kResultTrue,
                    crate::run_loop::Registered::InvalidArgument => kInvalidArgument,
                    crate::run_loop::Registered::Refused => kResultFalse,
                }
            }

            unsafe fn unregisterEventHandler(&self, handler: *mut vst3::Steinberg::Linux::IEventHandler) -> tresult {
                if handler.is_null() {
                    return kInvalidArgument;
                }
                if crate::run_loop::unregister_fd_handler(self.run_loop_owner(), handler) { kResultTrue } else { kResultFalse }
            }

            unsafe fn registerTimer(
                &self,
                handler: *mut vst3::Steinberg::Linux::ITimerHandler,
                milliseconds: vst3::Steinberg::Linux::TimerInterval,
            ) -> tresult {
                // 0 ms は SDK editorhost (`runloop.cpp`) も kInvalidArgument (poll を空回りさせるだけ)。
                if milliseconds == 0 {
                    return kInvalidArgument;
                }
                // SAFETY: 同上。
                let Some(handler) = (unsafe { vst3::ComRef::from_raw(handler) }).map(|h| h.to_com_ptr()) else {
                    return kInvalidArgument;
                };
                match crate::run_loop::register_timer(self.run_loop_owner(), &self.gate, milliseconds, crate::run_loop::TimerTarget::Vst3(handler)) {
                    Some(_) => kResultTrue,
                    None => kResultFalse,
                }
            }

            unsafe fn unregisterTimer(&self, handler: *mut vst3::Steinberg::Linux::ITimerHandler) -> tresult {
                if handler.is_null() {
                    return kInvalidArgument;
                }
                if crate::run_loop::unregister_timer_handler(self.run_loop_owner(), handler) { kResultTrue } else { kResultFalse }
            }
        }
    };
}
impl_run_loop!(Vst3PlugFrame);
impl_run_loop!(Vst3HostApp);

impl IPlugFrameTrait for Vst3PlugFrame {
    /// r.md #65: **同じコールスタックで** 窓をリサイズして `onSize` まで済ませる。
    ///
    /// `iplugview.h` の "Sizing of a view" が正本:
    /// > *"The plug-in can call IPlugFrame::resizeView () and cause the host to resize
    /// > the window. Afterwards, **in the same callstack**, the host has to call
    /// > IPlugView::onSize () if a resize is needed... Note that if the host calls
    /// > IPlugView::getSize () before calling IPlugView::onSize (), it will get the
    /// > current (old) size not the wanted one!!"*
    ///
    /// 旧実装は channel に投げて即 `kResultOk` を返すだけで、窓も直さず `onSize` も
    /// 呼んでいなかった (仕様違反)。
    ///
    /// 戻り値はヘッダ未規定なので editorhost / JUCE の実装合意に合わせる:
    /// 成功 = `kResultTrue`、引数不正 = `kInvalidArgument`、再入中 = `kResultFalse`。
    /// 窓が無い / 別スレッドは plugin-main の非同期経路 (`on_request_resize`) へ積んで
    /// `kResultTrue` を返す (2026-08-22 の 3147089e から)。
    unsafe fn resizeView(&self, _view: *mut IPlugView, new_size: *mut ViewRect) -> tresult {
        if new_size.is_null() {
            return kInvalidArgument;
        }
        let rect = *new_size;
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        if w == 0 || h == 0 {
            return kInvalidArgument;
        }
        use crate::editor_window::PluginResizeOutcome;
        // 借用を手放してから使う (`plugin_resize` の中から、もう一度ここへ来うる)。
        let callbacks = self.callbacks.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let Some(callbacks) = callbacks else { return kResultFalse };
        let window = callbacks.editor_window_id.load(Ordering::Acquire);
        // r.md #65: **この経路が無記録だったせいで**、実ログから「Redux が
        // `resizeView` を呼んでいない」のか「呼んだがホストが握りつぶした」のかを
        // 区別できなかった。常設の info ログにする (発火はユーザーの resize 操作時だけ)。
        tracing::info!(
            target: "editor_resize",
            want_w = w,
            want_h = h,
            editor_window_id = format!("{window:#x}"),
            "VST3 IPlugFrame::resizeView"
        );
        let outcome = callbacks.plugin_resize(w, h);
        let res = match outcome {
            PluginResizeOutcome::Applied => kResultTrue,
            // 再入拒否 (非同期経路へは積まれていない — `HostCallbacks::plugin_resize`)。
            PluginResizeOutcome::Rejected => kResultFalse,
            // GUI 未 open / 窓が別スレッド所有。plugin-main の周回で同じ関数へ合流させる (積んだ)。
            PluginResizeOutcome::NotApplicable => kResultTrue,
        };
        tracing::info!(
            target: "editor_resize",
            want_w = w,
            want_h = h,
            ?outcome,
            returned = format!("{res:#x}"),
            "VST3 IPlugFrame::resizeView returned"
        );
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ホストが渡した値のこだまは DSP へ戻さない。連れて動いた別の param と、ユーザーの操作は渡す。
    #[test]
    fn the_echo_of_a_host_value_does_not_reach_the_processor() {
        let edits = Arc::new(GuiParamEdits::new());
        let handler = Vst3ComponentHandler::new(HostCallbacks::noop(), Arc::clone(&edits));
        // SAFETY: ポインタを受け取らない callback。
        let edit = |id, value| unsafe { handler.performEdit(id, value) };
        handler.as_host(1, || {
            edit(1, 0.25);
            edit(2, 0.5);
        });
        edit(1, 0.75);
        let mut got = Vec::with_capacity(4);
        edits.take_into(&mut got);
        assert_eq!(got, [(2, 0.5), (1, 0.75)]);
    }
}
