use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use clap_sys::ext::audio_ports::{CLAP_EXT_AUDIO_PORTS, clap_host_audio_ports};
use clap_sys::ext::gui::{CLAP_EXT_GUI, clap_host_gui};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_host_latency};
use clap_sys::ext::note_name::{CLAP_EXT_NOTE_NAME, clap_host_note_name};
use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_host_note_ports};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, CLAP_PARAM_RESCAN_ALL, CLAP_PARAM_RESCAN_INFO, CLAP_PARAM_RESCAN_VALUES,
    clap_host_params, clap_param_clear_flags, clap_param_rescan_flags};
use clap_sys::ext::preset_load::{CLAP_EXT_PRESET_LOAD, CLAP_EXT_PRESET_LOAD_COMPAT, clap_host_preset_load};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_host_state};
use clap_sys::ext::thread_check::{CLAP_EXT_THREAD_CHECK, clap_host_thread_check};
use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use clap_sys::version::CLAP_VERSION;

use crate::host_notify::Rescan;
use crate::audio_thread::is_audio_thread;
use crate::plugin_instance::HostCallbacks;
use crate::process_watch::{Gate, ProcessWatch};

/// エディタを埋め込む窓の種類 (CLAP `gui.h`: `CLAP_WINDOW_API_X11` = X11 の Window id)。
/// エディタ窓は daw_plugin_host が作る top-level (`crate::editor_window`)。
pub(crate) const WINDOW_API: &CStr = clap_sys::ext::gui::CLAP_WINDOW_API_X11;

/// `gui.set_parent` に渡す窓 (`window` = X11 の Window id)。
pub(crate) fn host_window(window: u64) -> clap_sys::ext::gui::clap_window {
    clap_sys::ext::gui::clap_window {
        api: WINDOW_API.as_ptr(),
        specific: clap_sys::ext::gui::clap_window_handle { x11: window as clap_sys::ext::gui::clap_xwnd },
    }
}

const NAME: &CStr = c"daw_01";
const VENDOR: &CStr = c"daw_01";
const URL: &CStr = c"";
const VERSION: &CStr = c"0.1.0";

/// CLAP host impl. Pinned via `Box<Host>` so the raw `host_data` pointer the
/// plugin holds remains valid for the plugin's lifetime.
#[repr(C)]
pub struct Host {
    /// Must be first so that a `*const clap_host` pointer into this struct
    /// aliases a `*const Host` — we rely on this for the `host_data` trick
    /// below. `#[repr(C)]` makes the offset deterministic.
    pub clap: clap_host,
    pub clap_gui: clap_host_gui,
    pub clap_thread_check: clap_host_thread_check,
    pub clap_latency: clap_host_latency,
    pub clap_params: clap_host_params,
    pub clap_note_name: clap_host_note_name,
    pub clap_note_ports: clap_host_note_ports,
    pub clap_audio_ports: clap_host_audio_ports,
    pub clap_state: clap_host_state,
    clap_preset_load: clap_host_preset_load,
    /// 最後にプリセットを読み込めなかった理由。
    pub preset_error: RefCell<Option<String>>,
    /// プラグインの GUI の fd / タイマーを plugin-main の run loop に載せる口 (`crate::run_loop`)。
    pub clap_posix_fd: clap_sys::ext::posix_fd_support::clap_host_posix_fd_support,
    pub clap_timer: clap_sys::ext::timer_support::clap_host_timer_support,
    pub callbacks: HostCallbacks,
    /// プラグインが `process()` を頼んだ (`request_process` / `request_flush`)。次の `process()` の頭で降りる。
    pub wants_process: Arc<AtomicBool>,
    /// この host を渡して作った plugin (`create_plugin` の戻りを [`Self::set_plugin`] で入れる)。run loop が
    /// fd / タイマーを配る相手を、持ち主 (= この host の番地) から引くのに使う。
    plugin: Cell<*const clap_plugin>,
    /// plugin の口を数えてから `deactivate` するまで。
    active: AtomicBool,
    pub watch: Arc<ProcessWatch>,
    /// 登録した fd / タイマーを配ってよいか。
    gate: Gate,
    /// この host を作ったスレッド = この plugin の main thread (読み込みも走査も、作ったスレッドが main-thread の関数を呼ぶ)。
    main_thread: libc::pthread_t,
}

impl Host {
    /// plugin の main thread から呼ぶ。
    pub fn new(callbacks: HostCallbacks) -> Box<Self> {
        let watch = Arc::<ProcessWatch>::default();
        let mut host = Box::new(Self {
            clap: clap_host {
                clap_version: CLAP_VERSION,
                host_data: std::ptr::null_mut(),
                name: NAME.as_ptr(),
                vendor: VENDOR.as_ptr(),
                url: URL.as_ptr(),
                version: VERSION.as_ptr(),
                get_extension: Some(get_extension),
                request_restart: Some(request_restart),
                request_process: Some(request_process),
                request_callback: Some(request_callback),
            },
            clap_gui: clap_host_gui {
                resize_hints_changed: Some(gui_resize_hints_changed),
                request_resize: Some(gui_request_resize),
                request_show: Some(gui_request_show),
                request_hide: Some(gui_request_hide),
                closed: Some(gui_closed),
            },
            clap_thread_check: clap_host_thread_check {
                is_main_thread: Some(thread_check_is_main_thread),
                is_audio_thread: Some(thread_check_is_audio_thread),
            },
            clap_latency: clap_host_latency {
                changed: Some(latency_changed),
            },
            clap_params: clap_host_params {
                rescan: Some(params_rescan),
                clear: Some(params_clear),
                request_flush: Some(params_request_flush),
            },
            clap_note_name: clap_host_note_name {
                changed: Some(note_name_changed),
            },
            clap_note_ports: crate::clap_notes::HOST_NOTE_PORTS,
            clap_audio_ports: crate::clap_ports::HOST_AUDIO_PORTS,
            clap_state: clap_host_state {
                mark_dirty: Some(state_mark_dirty),
            },
            clap_preset_load: clap_host_preset_load { on_error: Some(preset_load_error), loaded: Some(preset_loaded) },
            preset_error: RefCell::default(),
            clap_posix_fd: clap_sys::ext::posix_fd_support::clap_host_posix_fd_support {
                register_fd: Some(gui_loop::register_fd),
                modify_fd: Some(gui_loop::modify_fd),
                unregister_fd: Some(gui_loop::unregister_fd),
            },
            clap_timer: clap_sys::ext::timer_support::clap_host_timer_support {
                register_timer: Some(gui_loop::register_timer),
                unregister_timer: Some(gui_loop::unregister_timer),
            },
            callbacks,
            wants_process: Arc::default(),
            plugin: Cell::new(std::ptr::null()),
            active: AtomicBool::new(false),
            gate: Gate::of(&watch),
            watch,
            main_thread: this_thread(),
        });
        // Point host_data at the Box's heap allocation so the extension
        // callbacks can recover `&Host` from `*const clap_host`.
        host.clap.host_data = std::ptr::from_mut(&mut *host) as *mut c_void;
        host
    }

    /// `create_plugin` が返した plugin を覚える (run loop の配り先)。
    pub fn set_plugin(&self, plugin: *const clap_plugin) {
        self.plugin.set(plugin);
    }

    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Release);
    }

    /// 動いている plugin なら、動かし直すよう頼む。
    ///
    /// # Safety
    /// [`Self::from_clap`] と同じ。
    pub(crate) unsafe fn restart_if_active(host: *const clap_host) {
        if let Some(this) = unsafe { Self::from_clap(host) }.filter(|h| h.active.load(Ordering::Acquire)) {
            (this.callbacks.on_request_restart)();
        }
    }

    /// run loop の登録の持ち主 (`crate::run_loop::Owner`) = この host の番地。
    pub fn run_loop_owner(&self) -> crate::run_loop::Owner {
        std::ptr::from_ref(self) as usize
    }

    /// Recovers `&Host` from a CLAP callback's `*const clap_host`. Returns
    /// `None` if the pointer or host_data is null (defensive, shouldn't
    /// happen in practice).
    ///
    /// # Safety
    /// `host` must be a pointer previously returned from `Host::new` (i.e.
    /// the `&self.clap` field of a live `Box<Host>`).
    unsafe fn from_clap<'a>(host: *const clap_host) -> Option<&'a Self> {
        if host.is_null() {
            return None;
        }
        let data = unsafe { (*host).host_data };
        if data.is_null() {
            return None;
        }
        Some(unsafe { &*(data as *const Self) })
    }
}

/// 解除し忘れた fd / タイマーを run loop から外す (消えた plugin へ配らない)。host は plugin の
/// `destroy` の後に落ちる (`ClapPlugin` の field) — `init` に失敗して plugin を作り損ねた経路も含めて。
impl Drop for Host {
    fn drop(&mut self) {
        crate::run_loop::purge(self.run_loop_owner());
    }
}

// --- clap_host entries ----------------------------------------------------

unsafe extern "C" fn get_extension(
    host: *const clap_host,
    id: *const c_char,
) -> *const c_void {
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return std::ptr::null();
    };
    if id.is_null() {
        return std::ptr::null();
    }
    let id_cstr = unsafe { CStr::from_ptr(id) };
    if id_cstr == CLAP_EXT_GUI {
        return std::ptr::from_ref(&this.clap_gui) as *const c_void;
    }
    if id_cstr == CLAP_EXT_THREAD_CHECK {
        return std::ptr::from_ref(&this.clap_thread_check) as *const c_void;
    }
    if id_cstr == CLAP_EXT_LATENCY {
        return std::ptr::from_ref(&this.clap_latency) as *const c_void;
    }
    if id_cstr == CLAP_EXT_PARAMS {
        return std::ptr::from_ref(&this.clap_params) as *const c_void;
    }
    if id_cstr == CLAP_EXT_NOTE_NAME {
        return std::ptr::from_ref(&this.clap_note_name) as *const c_void;
    }
    if id_cstr == CLAP_EXT_NOTE_PORTS {
        return std::ptr::from_ref(&this.clap_note_ports) as *const c_void;
    }
    if id_cstr == CLAP_EXT_AUDIO_PORTS {
        return std::ptr::from_ref(&this.clap_audio_ports) as *const c_void;
    }
    if id_cstr == CLAP_EXT_STATE {
        return std::ptr::from_ref(&this.clap_state) as *const c_void;
    }
    if id_cstr == CLAP_EXT_PRESET_LOAD || id_cstr == CLAP_EXT_PRESET_LOAD_COMPAT {
        return std::ptr::from_ref(&this.clap_preset_load) as *const c_void;
    }
    if id_cstr == clap_sys::ext::posix_fd_support::CLAP_EXT_POSIX_FD_SUPPORT {
        return std::ptr::from_ref(&this.clap_posix_fd) as *const c_void;
    }
    if id_cstr == clap_sys::ext::timer_support::CLAP_EXT_TIMER_SUPPORT {
        return std::ptr::from_ref(&this.clap_timer) as *const c_void;
    }
    std::ptr::null()
}

/// `ext/preset-load.h` の `on_error`。理由は [`Host::preset_error`] に控え、頼んだ側が読む。
unsafe extern "C" fn preset_load_error(
    host: *const clap_host,
    _kind: u32,
    _location: *const c_char,
    _load_key: *const c_char,
    os_error: i32,
    msg: *const c_char,
) {
    // SAFETY: CLAP が渡した host と、この呼び出しの間だけ生きている文字列。
    let Some(this) = (unsafe { Host::from_clap(host) }) else { return };
    let msg = crate::clap_plugin::c_str_to_string(msg);
    this.preset_error.replace(Some(if os_error == 0 { msg } else { format!("{msg} (OS error {os_error})") }));
}

/// `ext/preset-load.h` の `loaded`。プラグインの窓の中で選んだプリセットを、こちらの一覧に映すことはしていない。
unsafe extern "C" fn preset_loaded(_host: *const clap_host, _kind: u32, _location: *const c_char, _load_key: *const c_char) {}

/// `ext/posix-fd-support.h` / `ext/timer-support.h` の host 側 (`[main-thread]`)。登録簿は
/// [`crate::run_loop`]、持ち主はこの host の番地。plugin-main 以外のスレッドからの登録は run loop が断る。
mod gui_loop {
    use clap_sys::ext::posix_fd_support::clap_posix_fd_flags;
    use clap_sys::host::clap_host;
    use clap_sys::id::clap_id;
    use clap_sys::plugin::clap_plugin;

    use super::Host;
    use crate::run_loop::{self, FdTarget, Owner, TimerTarget};

    /// 持ち主 (host の番地) から、その host で作った plugin を引く (run loop が配るときに呼ぶ)。
    fn plugin_of(owner: Owner) -> *const clap_plugin {
        // SAFETY: 持ち主の host はその登録より長く生きる (plugin を消した後に `run_loop::purge` する)。
        unsafe { (*(owner as *const Host)).plugin.get() }
    }

    fn owner(host: *const clap_host) -> Option<Owner> {
        // SAFETY: CLAP が渡した host (このプロセスの `Host::new` が作ったもの)。
        unsafe { Host::from_clap(host) }.map(Host::run_loop_owner)
    }

    pub(super) unsafe extern "C" fn register_fd(host: *const clap_host, fd: i32, flags: clap_posix_fd_flags) -> bool {
        // SAFETY: 同上。
        let Some(host) = (unsafe { Host::from_clap(host) }) else { return false };
        let target = FdTarget::Clap { plugin: plugin_of };
        run_loop::register_fd(host.run_loop_owner(), &host.gate, fd, flags, target) == run_loop::Registered::Yes
    }

    pub(super) unsafe extern "C" fn modify_fd(host: *const clap_host, fd: i32, flags: clap_posix_fd_flags) -> bool {
        owner(host).is_some_and(|o| run_loop::modify_fd(o, fd, flags))
    }

    pub(super) unsafe extern "C" fn unregister_fd(host: *const clap_host, fd: i32) -> bool {
        owner(host).is_some_and(|o| run_loop::unregister_fd(o, fd))
    }

    pub(super) unsafe extern "C" fn register_timer(host: *const clap_host, period_ms: u32, timer_id: *mut clap_id) -> bool {
        // SAFETY: 同上。
        let Some(host) = (unsafe { Host::from_clap(host) }) else { return false };
        let o = host.run_loop_owner();
        if timer_id.is_null() {
            return false;
        }
        let Some(id) = run_loop::register_timer(o, &host.gate, u64::from(period_ms), TimerTarget::Clap { plugin: plugin_of }) else {
            return false;
        };
        let Ok(id) = clap_id::try_from(id) else {
            run_loop::unregister_timer(o, id);
            return false;
        };
        // SAFETY: null は上で弾いた。plugin が渡した出力先。
        unsafe { *timer_id = id };
        true
    }

    pub(super) unsafe extern "C" fn unregister_timer(host: *const clap_host, timer_id: clap_id) -> bool {
        owner(host).is_some_and(|o| run_loop::unregister_timer(o, u64::from(timer_id)))
    }
}

// --- clap_host_thread_check entries --------------------------------------

/// いまのスレッド。`std::thread::current()` は、プラグインが起こしたスレッドから初めて呼ばれると確保する。
fn this_thread() -> libc::pthread_t {
    // SAFETY: 引数の無い問い合わせ。
    unsafe { libc::pthread_self() }
}

/// main thread が audio-thread の役をしている間 ([`crate::audio_thread::as_audio_thread`]) は `false`。
unsafe extern "C" fn thread_check_is_main_thread(host: *const clap_host) -> bool {
    let Some(this) = (unsafe { Host::from_clap(host) }) else { return false };
    // SAFETY: どちらも生きたスレッドの id (main thread は plugin より長く生きる)。
    unsafe { libc::pthread_equal(this.main_thread, this_thread()) != 0 && !is_audio_thread() }
}

unsafe extern "C" fn thread_check_is_audio_thread(_host: *const clap_host) -> bool {
    is_audio_thread()
}

/// CLAP `clap_host.request_restart` — plugin が deactivate → activate の
/// full reinit を要求。plugin-main の quiesced-reinit 経路 (per-plugin
/// cooldown 付き — reinit 無限ループの構造的防御) へ配線する。
unsafe extern "C" fn request_restart(host: *const clap_host) {
    tracing::info!("host callback: request_restart");
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return;
    };
    (this.callbacks.on_request_restart)();
}

/// CLAP `clap_host.request_process`。処理の並びに居る間は毎 buffer 回っているので、次の buffer が応える。居なければ
/// `crate::unprocessed_edits` が 1 回処理させる。どのスレッドからでも呼ばれる。
unsafe extern "C" fn request_process(host: *const clap_host) {
    if let Some(this) = unsafe { Host::from_clap(host) } {
        this.wants_process.store(true, Ordering::Release);
    }
}

/// CLAP `clap_host.request_callback` — plugin-main thread で
/// `clap_plugin.on_main_thread()` を 1 回呼ぶ予約 (JUCE 系 plugin の
/// main-thread task 駆動)。旧実装はログのみで、task が永遠に走らなかった。
unsafe extern "C" fn request_callback(host: *const clap_host) {
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return;
    };
    (this.callbacks.on_request_callback)();
}

// --- clap_host_latency / clap_host_params entries --------------------------

/// CLAP `clap_host_latency.changed` — [main-thread] で latency を再 query
/// して `PluginLatencyChanged` を再 emit させる (VST3 kLatencyChanged と対称)。
unsafe extern "C" fn latency_changed(host: *const clap_host) {
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return;
    };
    (this.callbacks.on_latency_changed)();
}

/// CLAP `clap_host_params.rescan`: 値だけ (`VALUES` / `TEXT`) か、一覧ごと (`INFO` / `ALL`)。
unsafe extern "C" fn params_rescan(host: *const clap_host, flags: clap_param_rescan_flags) {
    tracing::info!(flags, "host callback: params.rescan");
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return;
    };
    let whole = flags & (CLAP_PARAM_RESCAN_INFO | CLAP_PARAM_RESCAN_ALL) != 0;
    (this.callbacks.on_params_rescan)(if whole { Rescan::List } else { Rescan::Values });
    // r.md #160: 値が変わった rescan は plugin の中のプリセット切替の報告でもある (`ext/params.h` の
    // scenario I: "Loading a preset … call clap_host_params.rescan() if anything changed")。
    if flags & (CLAP_PARAM_RESCAN_VALUES | CLAP_PARAM_RESCAN_ALL) != 0 {
        this.callbacks.report_user_change("clap params.rescan(values)");
    }
}

/// CLAP `clap_host_state.mark_dirty` (`ext/state.h`: "Tell the host that the plugin state has changed and
/// should be saved again. [main-thread]") — r.md #160。param に載らない中身 (読み込んだサンプル / パッチ …) の
/// 変更はこの口でしか分からない。
unsafe extern "C" fn state_mark_dirty(host: *const clap_host) {
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return;
    };
    this.callbacks.report_user_change("clap state.mark_dirty");
}

/// CLAP `clap_host_note_name.changed` (`ext/note-name.h`: "Informs the host that the note
/// names have changed. [main-thread]") — 鍵盤の名前を取り直して再送させる (r.md #138)。
unsafe extern "C" fn note_name_changed(host: *const clap_host) {
    tracing::info!("host callback: note_name.changed");
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return;
    };
    (this.callbacks.on_key_names_changed)();
}

/// CLAP `clap_host_params.clear` — daw_gui 側の automation は param id で
/// 疎結合 (存在しない id のイベントは plugin が無視) なので、host 側の
/// per-param 状態クリアは不要。受理のみ。
unsafe extern "C" fn params_clear(
    _host: *const clap_host,
    param_id: u32,
    flags: clap_param_clear_flags,
) {
    tracing::debug!(param_id, flags, "host callback: params.clear (no host-side state)");
}

/// CLAP `clap_host_params.request_flush`。`params.h` は `process()` と `flush()` のどちらで応えてもよいとする。いつも
/// `process()` で応える ([`request_process`] と同じ): LSP は `flush` では窓の値を本体へ移さない。
unsafe extern "C" fn params_request_flush(host: *const clap_host) {
    unsafe { request_process(host) };
}

// --- clap_host_gui entries ------------------------------------------------

unsafe extern "C" fn gui_resize_hints_changed(_host: *const clap_host) {
    tracing::info!("host callback: resize_hints_changed");
}

/// CLAP `clap_host_gui.request_resize` (`gui.h` L219-227)。
///
/// > *"Return true if the new size is accepted... **The host doesn't have to call
/// > set_size().** Note: if not called from the main thread, then a return value
/// > simply means that the host acknowledged the request and will process it
/// > asynchronously."*
///
/// r.md #65: main-thread から来たものは **同じコールスタックで**窓をリサイズする
/// (VST3 と違い `set_size` の呼び返し義務は無い — 窓を直せば完了)。窓がまだ無い /
/// 別スレッドからの呼び出しは非同期経路へ落として ack だけ返す (ヘッダが明示的に
/// 許している唯一の非同期ケース)。`adjust_size` は掛けない — ヘッダの手順にも
/// clap-host / clap-wrapper の実装にも無く、プラグイン自身が出した希望値なので既に valid。
unsafe extern "C" fn gui_request_resize(
    host: *const clap_host,
    width: u32,
    height: u32,
) -> bool {
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return false;
    };
    if width == 0 || height == 0 {
        return false;
    }
    use crate::editor_window::PluginResizeOutcome;
    let window = this.callbacks.editor_window_id.load(Ordering::Acquire);
    // r.md #65: VST3 の `resizeView` と同じく **常設の info ログ**。この経路も
    // 無記録だったので、「プラグインが要求していない」のか「握りつぶした」のかを
    // ログから区別できなかった。
    tracing::info!(
        target: "editor_resize",
        want_w = width,
        want_h = height,
        editor_window_id = format!("{window:#x}"),
        "CLAP clap_host_gui.request_resize"
    );
    let outcome = this.callbacks.plugin_resize(width, height);
    let accepted = match outcome {
        PluginResizeOutcome::Applied => true,
        // ヘッダ: *"If the host returns false, the new size is rejected."*
        PluginResizeOutcome::Rejected => false,
        // GUI 未 open / main-thread 以外からの呼び出し (非同期経路へ積んだ)。ヘッダが明示的に許す非同期 ack:
        // *"if not called from the main thread, then a return value simply means that the
        // host acknowledged the request and will process it asynchronously."*
        PluginResizeOutcome::NotApplicable => true,
    };
    tracing::info!(
        target: "editor_resize",
        want_w = width,
        want_h = height,
        ?outcome,
        returned = accepted,
        "CLAP clap_host_gui.request_resize returned"
    );
    accepted
}

unsafe extern "C" fn gui_request_show(host: *const clap_host) -> bool {
    // C6 (r.md #8): plugin が GUI を前面化要求。 host 所有の editor 窓を
    // 前に出す (callback → channel → plugin-main loop)。
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return false;
    };
    (this.callbacks.on_request_show)();
    true
}

unsafe extern "C" fn gui_request_hide(host: *const clap_host) -> bool {
    // C6 (r.md #8): plugin が GUI を隠す要求。 host 所有の editor 窓を hide する。
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return false;
    };
    (this.callbacks.on_request_hide)();
    true
}

unsafe extern "C" fn gui_closed(host: *const clap_host, was_destroyed: bool) {
    tracing::info!(was_destroyed, "host callback: gui closed");
    let Some(this) = (unsafe { Host::from_clap(host) }) else {
        return;
    };
    (this.callbacks.on_closed)();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// main thread は host を作ったスレッドだけ。プラグインが起こしたスレッドには「main」と答えない。
    #[test]
    fn only_the_creating_thread_is_the_main_thread() {
        struct Shared(*const clap_host);
        unsafe impl Sync for Shared {}
        impl Shared {
            fn ask(&self) -> (bool, bool) {
                unsafe { (thread_check_is_main_thread(self.0), thread_check_is_audio_thread(self.0)) }
            }
        }
        let host = Host::new(HostCallbacks::noop());
        let shared = Shared(&raw const host.clap);
        assert_eq!(shared.ask(), (true, false));
        assert_eq!(crate::audio_thread::as_audio_thread(|| shared.ask()), (false, true));
        let other = std::thread::scope(|s| s.spawn(|| shared.ask()).join().unwrap());
        assert_eq!(other, (false, false));
    }
}
