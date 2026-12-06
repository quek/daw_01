//! Linux のプラグインエディタ窓 — daw_plugin_host が作る X11 の top-level。
//!
//! API は Windows 版 (`editor_window.rs`) と同じ形にそろえ、plugin-main の呼び出し側 (`crate::PluginHost::open_gui`
//! 他) を OS で分けない。窓の契約 (`docs/plan_plugin_editor_topwindow.md` §窓契約) の X11 での形:
//!
//! - **窓はこのプロセスが作る top-level** で、プラグインの view はその子 (CLAP `CLAP_WINDOW_API_X11` / VST3
//!   `kPlatformTypeX11EmbedWindowID` に渡す Window id)。owner = daw_gui の本体窓 (`WM_TRANSIENT_FOR`。daw_gui は
//!   Linux では X11 で動く — `daw_gui::view::runner`)。owner 付きは `_NET_WM_WINDOW_TYPE_DIALOG` + taskbar に出さない
//!   (Windows の `WS_EX_TOOLWINDOW` に当たる)。
//! - **ホスト起点リサイズ** = WM が窓を変える → `ConfigureNotify` → sizer で矯正 (`checkSizeConstraint` /
//!   `adjust_size`)、矯正で変われば窓を直し、プラグインへ通知 (`onSize` / `set_size`)。X11 には Win32 の
//!   `WM_SIZING` (変わる前に矯正する口) が無いので、変わった後に直す。固定サイズは `WM_NORMAL_HINTS` の
//!   min = max で WM に伝える。
//! - **プラグイン起点リサイズ** = [`plugin_requested_resize`] が **同じコールスタックで** 窓を直し、プラグインへ
//!   通知まで済ませる (`iplugview.h` "Sizing of a view")。
//! - 閉じる = WM の ✕ (`WM_DELETE_WINDOW`) を閉じる要求として立てる ([`EditorWindow::take_close_request`])。
//! - activation = root の `_NET_ACTIVE_WINDOW` がこのプロセスのエディタ窓か (r.md #49)。
//! - ユーザーの入力 (r.md #160 の `user_edit`) = XInput2 の raw 入力のうち、エディタ窓が active / ポインタが
//!   エディタ窓の上のもの。
//! - 位置の保存 / 復元 (r.md #65) は client 領域の左上 (root 座標)。`win_gravity = Static` で WM に「枠ではなく
//!   client の位置」と伝え、開き直すたびに枠の厚みずつずれないようにする。
//!
//! X11 の接続は plugin-main スレッドに 1 本 ([`X11`]、最初の窓で繋ぐ)。その fd を plugin-main の `poll(2)` に載せ
//! ([`poll_fd`])、読めたら [`dispatch_events`] で配る。プラグインは自分の接続を持つので、ここで配るのは
//! このプロセスが作った top-level の event だけ。
//!
//! **再入**: event を配る (sizer → プラグイン) 最中に、プラグインが [`plugin_requested_resize`] で戻ってくる。
//! thread-local の接続を借りたままプラグインを呼ばない (event は先に全部取り出してから配る)。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::model::EditorWindowGeometry;
use x11rb::connection::Connection;
use x11rb::properties::{WmSizeHints, WmSizeHintsSpecification};
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, Gravity, PropMode,
    Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::plugin_instance::EditorSizer;

const RESIZE_TARGET: &str = "editor_resize";

/// 窓の位置 / サイズの変化をまとめる間。X11 はドラッグ中も `ConfigureNotify` が続くので、これだけ止まったら
/// 「確定した」として daw_gui へ送る (Windows 版は `WM_EXITSIZEMOVE` で確定する)。
const GEOMETRY_SETTLE: Duration = Duration::from_millis(300);

/// 他の窓を指す値 (X11 の Window id)。Windows 版の `HWND` に当たる。
pub type WindowId = u64;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        UTF8_STRING,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_STATE,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_ACTIVE_WINDOW,
    }
}

/// エディタ窓のどれかがアクティブか (r.md #49。Windows 版と同じ意味)。
static WINDOWS_ACTIVE: AtomicBool = AtomicBool::new(false);
static ACTIVATION_DIRTY: AtomicBool = AtomicBool::new(false);

fn store_windows_active(active: bool) {
    if WINDOWS_ACTIVE.swap(active, Ordering::AcqRel) != active {
        ACTIVATION_DIRTY.store(true, Ordering::Release);
    }
}

/// 最後のエディタ窓を閉じた等、activation の変化が来ない経路で非アクティブへ落とす。
pub fn clear_windows_active() {
    store_windows_active(false);
}

/// 変化があれば新しい値を返して dirty を落とす。plugin-main が毎周回で呼ぶ。
pub fn take_activation_change() -> Option<bool> {
    ACTIVATION_DIRTY.swap(false, Ordering::AcqRel).then(|| WINDOWS_ACTIVE.load(Ordering::Acquire))
}

/// HiDPI の倍率。X11 は窓ごとの DPI を持たず、プラグイン (JUCE 等) は `Xft.dpi` を自分で読むので 1.0 を渡す
/// (CLAP `gui.h` `set_scale`: "the plugin may ... query the OS directly" / VST3 も Linux の倍率交渉は規定しない)。
#[must_use]
pub fn window_dpi_scale(_window: u64) -> f64 {
    1.0
}

/// エディタ窓の owner の束縛 (Windows 版の doc)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerBinding {
    /// daw_gui の本体窓に従属させる (`WM_TRANSIENT_FOR`)。
    OwnedBy(WindowId),
    /// owner が無い (daw_gui の窓がまだ無い / `--editor-selftest`)。taskbar から隠さない。
    Standalone,
}

impl OwnerBinding {
    #[must_use]
    pub fn resolve(owner: Option<common::protocol::PlatformWindowHandle>) -> Self {
        match owner {
            Some(h) => {
                tracing::info!(target: RESIZE_TARGET, owner = format!("{:#x}", h.raw()), "editor container will be owned by the host main window");
                Self::OwnedBy(h.raw())
            }
            None => {
                tracing::warn!(target: RESIZE_TARGET, "no owner window supplied — opening standalone");
                Self::Standalone
            }
        }
    }
}

/// 窓 1 つの状態。`X11::editors` と [`EditorWindow`] が `Rc` で共有する (plugin-main スレッドだけ)。
struct EditorShared {
    window: Window,
    /// プラグインとのサイズ交渉口 (`EditorWindow::sizer` の `Box` を指す。無ければ null)。
    sizer: Cell<Option<*const dyn EditorSizer>>,
    /// 最後に知った client のサイズ。
    size: Cell<(u32, u32)>,
    close_requested: Cell<bool>,
    /// 位置 / サイズが変わった最後の時刻 (送り待ち)。
    geometry_changed_at: Cell<Option<Instant>>,
    /// [`plugin_requested_resize`] の最中 (再入を断る)。
    in_plugin_resize: Cell<bool>,
    resizable: Cell<bool>,
    mapped: Cell<bool>,
    /// `DestroyNotify` を見た (プラグインや WM に壊された)。
    destroyed: Cell<bool>,
    /// 作るときに渡された前回の位置 (client の左上、root 座標)。`WM_NORMAL_HINTS` は丸ごと置き換える
    /// (`set_normal_hints` は `PropMode::REPLACE`) ので、サイズの hint を書き直すたびに位置も入れ直す — 入れないと
    /// map する前に位置と gravity が消え、WM が保存した位置を無視する。
    position: Option<(i32, i32)>,
}

impl EditorShared {
    fn sizer(&self) -> Option<&dyn EditorSizer> {
        // SAFETY: `EditorWindow` が持つ `Box` を指し、`EditorWindow` の drop で先に null へ戻す。
        let sizer = unsafe { &*self.sizer.get()? };
        sizer.is_alive().then_some(sizer)
    }
}

/// plugin-main スレッドの X11 の接続と、そこで作ったエディタ窓。
struct X11 {
    conn: RustConnection,
    root: Window,
    root_visual: u32,
    root_depth: u8,
    background: u32,
    atoms: Atoms,
    /// raw 入力で押されているボタンの数 (押したままの移動 = ノブのドラッグを入力に数える)。
    buttons_down: Cell<u32>,
    /// 最後に見たユーザー入力の X server 時刻 (`_NET_ACTIVE_WINDOW` の要求に添える。0 = まだ無い)。
    user_time: Cell<u32>,
    /// XInput 2 が使える (raw 入力を受けられる)。
    xinput: bool,
    /// root の activation の変化と raw 入力を受けているか ([`X11::watch`])。
    watching: Cell<bool>,
    /// 接続が壊れた (読めない)。以後この接続を poll に載せない (fd が読める / HUP のまま空回りする)。
    broken: Cell<bool>,
    editors: RefCell<Vec<Rc<EditorShared>>>,
}

thread_local! {
    static X11: RefCell<Option<Rc<X11>>> = const { RefCell::new(None) };
}

/// plugin-main の接続 (無ければ繋ぐ)。
fn x11() -> Result<Rc<X11>, String> {
    if let Some(x) = X11.with(|x| x.borrow().clone()) {
        return Ok(x);
    }
    let x = Rc::new(X11::connect()?);
    X11.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&x)));
    Ok(x)
}

/// 既に繋いでいれば、その接続 (繋がない)。
fn x11_if_connected() -> Option<Rc<X11>> {
    X11.with(|x| x.borrow().clone())
}

impl X11 {
    fn connect() -> Result<Self, String> {
        let (conn, screen_num) = RustConnection::connect(None).map_err(|e| format!("X11 connect: {e}"))?;
        let screen = &conn.setup().roots[screen_num];
        let (root, root_visual, root_depth, background) =
            (screen.root, screen.root_visual, screen.root_depth, screen.black_pixel);
        let atoms = Atoms::new(&conn).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
        let xinput = query_xinput(&conn);
        tracing::info!(xinput, "X11 connection for plugin editor windows opened");
        Ok(Self {
            conn,
            root,
            root_visual,
            root_depth,
            background,
            atoms,
            buttons_down: Cell::new(0),
            user_time: Cell::new(0),
            xinput,
            watching: Cell::new(false),
            broken: Cell::new(false),
            editors: RefCell::new(Vec::new()),
        })
    }

    /// root の `_NET_ACTIVE_WINDOW` の変化 (activation) と raw 入力 (user_edit) を受ける / やめる。**エディタが
    /// ある間だけ** 受ける: raw の移動は画面のどこでマウスを動かしても毎秒数百通来て、そのたびに plugin-main を
    /// 起こす。
    fn watch(&self, on: bool) {
        if self.watching.replace(on) == on {
            return;
        }
        let mask = if on { EventMask::PROPERTY_CHANGE } else { EventMask::NO_EVENT };
        let _ = self
            .conn
            .change_window_attributes(self.root, &x11rb::protocol::xproto::ChangeWindowAttributesAux::new().event_mask(mask));
        if self.xinput {
            let mask = if on {
                xinput::XIEventMask::RAW_KEY_PRESS
                    | xinput::XIEventMask::RAW_BUTTON_PRESS
                    | xinput::XIEventMask::RAW_BUTTON_RELEASE
                    | xinput::XIEventMask::RAW_MOTION
            } else {
                xinput::XIEventMask::from(0u32)
            };
            let _ = self.conn.xinput_xi_select_events(
                self.root,
                &[xinput::EventMask { deviceid: xinput::Device::ALL_MASTER.into(), mask: vec![mask] }],
            );
        }
        if !on {
            self.buttons_down.set(0);
        }
        let _ = self.conn.flush();
    }

    fn find(&self, window: Window) -> Option<Rc<EditorShared>> {
        self.editors.borrow().iter().find(|e| e.window == window).cloned()
    }

    fn client_size(&self, window: Window) -> Option<(u32, u32)> {
        let g = self.conn.get_geometry(window).ok()?.reply().ok()?;
        Some((u32::from(g.width), u32::from(g.height)))
    }

    fn resize(&self, window: Window, w: u32, h: u32) {
        let _ = self.conn.configure_window(window, &ConfigureWindowAux::new().width(clamp_dim(w)).height(clamp_dim(h)));
        let _ = self.conn.flush();
    }

    /// `_NET_ACTIVE_WINDOW` (EWMH) の今の値。
    fn active_window(&self) -> Option<Window> {
        let reply = self
            .conn
            .get_property(false, self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        reply.value32()?.next().filter(|&w| w != 0)
    }

    /// アクティブな窓がこのプロセスの窓か (エディタの容れ物、またはプラグインが自分で開いた top-level — 設定の
    /// ダイアログ等)。Windows 版はプロセス単位で見る (`WM_ACTIVATEAPP`) ので、それに揃えて `_NET_WM_PID` で見る。
    fn editor_is_active(&self) -> bool {
        let Some(active) = self.active_window() else { return false };
        if self.find(active).is_some() {
            return true;
        }
        self.conn
            .get_property(false, active, self.atoms._NET_WM_PID, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().and_then(|mut v| v.next()))
            .is_some_and(|pid| pid == std::process::id())
    }

    /// `_NET_ACTIVE_WINDOW` を頼む (EWMH: source 1 = application、timestamp = 最後のユーザー入力の時刻 — 0 だと
    /// focus stealing prevention を持つ WM が断ることがある)。
    fn request_activate(&self, window: Window) {
        let event =
            ClientMessageEvent::new(32, window, self.atoms._NET_ACTIVE_WINDOW, [1, self.user_time.get(), 0, 0, 0]);
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
        let _ = self.conn.flush();
    }

    /// ポインタがどれかの (表示中の) エディタ窓の client 領域の上か。重なり順は見ない (他の窓の下に隠れた部分を
    /// 押しても数える — 押した直後に前へ出るのが普通なので実害は小さい)。
    fn pointer_over_editor(&self) -> bool {
        self.editors.borrow().iter().filter(|e| e.mapped.get()).any(|e| {
            let (w, h) = e.size.get();
            self.conn.query_pointer(e.window).ok().and_then(|c| c.reply().ok()).is_some_and(|p| {
                p.same_screen
                    && (0..i32::try_from(w).unwrap_or(i32::MAX)).contains(&i32::from(p.win_x))
                    && (0..i32::try_from(h).unwrap_or(i32::MAX)).contains(&i32::from(p.win_y))
            })
        })
    }
}

/// XInput2 の raw 入力 (キー / ボタン / 移動) を受けられるか。**2.2 を名乗る**: XI 2.0 のクライアントには、他の
/// クライアントが grab している間の raw event が届かない (XI2proto の "Raw events" — 2.1 で変わった)。ボタンを
/// 押すと押した窓の持ち主に暗黙の grab が付くので、2.0 のままだと押した後の移動と離したことが届かない。
fn query_xinput(conn: &RustConnection) -> bool {
    match conn.xinput_xi_query_version(2, 2).ok().and_then(|c| c.reply().ok()) {
        Some(v) if v.major_version > 2 || (v.major_version == 2 && v.minor_version >= 1) => true,
        Some(v) => {
            tracing::warn!(major = v.major_version, minor = v.minor_version, "X server lacks XInput 2.1; user edits in plugin editors are not detected");
            false
        }
        None => false,
    }
}

/// X11 の窓の寸法 (`u16`) に収める (Windows 版の `clamp_dim` と同じ意図: 0 と折り返しを防ぐ)。
fn clamp_dim(v: u32) -> u32 {
    v.clamp(1, 16_384)
}

/// `WM_NORMAL_HINTS` を入れ直す。ユーザーが変えられないサイズ / 軸は min = max、CLAP のアスペクト比の固定は
/// aspect (`clap_gui_resize_hints` — WM がドラッグ中に守るので、変わった後に直す回数が減る)。位置は前回の位置が
/// あるときだけ (`EditorShared::position`)。
fn set_size_hints(
    x: &X11,
    window: Window,
    size: (u32, u32),
    resizable: bool,
    hints_from_plugin: Option<crate::plugin_instance::ResizeHints>,
    position: Option<(i32, i32)>,
) {
    let mut hints = WmSizeHints::new();
    if let Some((px, py)) = position {
        hints.position = Some((WmSizeHintsSpecification::UserSpecified, px, py));
        // 位置は枠ではなく client の左上 (保存も client の左上 — module doc)。
        hints.win_gravity = Some(Gravity::STATIC);
    }
    let (w, h) = (i32::try_from(size.0).unwrap_or(i32::MAX), i32::try_from(size.1).unwrap_or(i32::MAX));
    let (lock_w, lock_h) = match (resizable, hints_from_plugin) {
        (false, _) => (true, true),
        (true, Some(p)) => (!p.can_resize_horizontally, !p.can_resize_vertically),
        (true, None) => (false, false),
    };
    if lock_w || lock_h {
        hints.min_size = Some((if lock_w { w } else { 1 }, if lock_h { h } else { 1 }));
        hints.max_size = Some((if lock_w { w } else { i32::from(i16::MAX) }, if lock_h { h } else { i32::from(i16::MAX) }));
    }
    // `preserve_aspect_ratio` は両軸リサイズ可のときだけ意味を持つ (`gui.h` のコメント)。
    if let Some(p) = hints_from_plugin.filter(|p| {
        resizable && p.can_resize_horizontally && p.can_resize_vertically && p.preserve_aspect_ratio
    }) && p.aspect_ratio_width > 0
        && p.aspect_ratio_height > 0
    {
        let ratio = x11rb::properties::AspectRatio::new(
            i32::try_from(p.aspect_ratio_width).unwrap_or(i32::MAX),
            i32::try_from(p.aspect_ratio_height).unwrap_or(i32::MAX),
        );
        hints.aspect = Some((ratio, ratio));
    }
    let _ = hints.set_normal_hints(&x.conn, window);
}

impl EditorWindow {
    /// sizer が名乗るリサイズの可否 / 軸 / 比 (CLAP。VST3 は `None`)。
    fn plugin_hints(&self) -> Option<crate::plugin_instance::ResizeHints> {
        self.shared.sizer().and_then(EditorSizer::resize_hints)
    }

    fn update_size_hints(&self, size: (u32, u32)) {
        let shared = &self.shared;
        set_size_hints(&self.x11, shared.window, size, shared.resizable.get(), self.plugin_hints(), shared.position);
    }
}

/// RAII wrapper for a plugin-host-owned editor container window (X11)。plugin-main スレッドで作り、スレッドを跨がない。
pub struct EditorWindow {
    shared: Rc<EditorShared>,
    /// プラグインとのサイズ交渉口の **所有**。`shared.sizer` はこれを指す (drop で先に null へ戻す)。
    sizer: Option<Box<dyn EditorSizer>>,
    owner: OwnerBinding,
    x11: Rc<X11>,
}

// plugin-main スレッドだけで使う (Windows 版と同じ理由で Send を名乗る — `InstanceRecord` の都合)。
unsafe impl Send for EditorWindow {}

impl EditorWindow {
    /// `width × height` の client を持つ top-level を作る (**隠したまま**。表示は [`Self::show_and_focus`] で
    /// プラグインを attach し終えてから — Windows 版の doc)。`position` は前回の client の左上 (root 座標)。
    pub fn create(
        width: u32,
        height: u32,
        title: &str,
        resizable: bool,
        position: Option<(i32, i32)>,
        owner: OwnerBinding,
    ) -> Result<Self, String> {
        let x = x11()?;
        let window = x.conn.generate_id().map_err(|e| e.to_string())?;
        let (w, h) = (clamp_dim(width), clamp_dim(height));
        let (px, py) = position.unwrap_or((0, 0));
        x.conn
            .create_window(
                x.root_depth,
                window,
                x.root,
                i16::try_from(px).unwrap_or(0),
                i16::try_from(py).unwrap_or(0),
                u16::try_from(w).unwrap_or(u16::MAX),
                u16::try_from(h).unwrap_or(u16::MAX),
                0,
                WindowClass::INPUT_OUTPUT,
                x.root_visual,
                &CreateWindowAux::new()
                    .background_pixel(x.background)
                    .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::FOCUS_CHANGE),
            )
            .map_err(|e| e.to_string())?;
        let a = &x.atoms;
        let set = || -> Result<(), x11rb::errors::ConnectionError> {
            x.conn.change_property32(PropMode::REPLACE, window, a.WM_PROTOCOLS, AtomEnum::ATOM, &[a.WM_DELETE_WINDOW])?;
            x.conn.change_property32(PropMode::REPLACE, window, a._NET_WM_PID, AtomEnum::CARDINAL, &[std::process::id()])?;
            x.conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"daw_plugin_host\0daw_01\0")?;
            match owner {
                OwnerBinding::OwnedBy(owner_window) => {
                    let owner_window = u32::try_from(owner_window).unwrap_or(0);
                    x.conn.change_property32(PropMode::REPLACE, window, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW, &[owner_window])?;
                    x.conn.change_property32(PropMode::REPLACE, window, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[a._NET_WM_WINDOW_TYPE_DIALOG])?;
                    // 本体窓と一緒に前へ出るので taskbar / pager の項目は要らない (Windows の `WS_EX_TOOLWINDOW`)。
                    x.conn.change_property32(PropMode::REPLACE, window, a._NET_WM_STATE, AtomEnum::ATOM, &[a._NET_WM_STATE_SKIP_TASKBAR, a._NET_WM_STATE_SKIP_PAGER])?;
                }
                OwnerBinding::Standalone => {
                    x.conn.change_property32(PropMode::REPLACE, window, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[a._NET_WM_WINDOW_TYPE_NORMAL])?;
                }
            }
            Ok(())
        };
        set().map_err(|e| e.to_string())?;
        set_size_hints(&x, window, (w, h), resizable, None, position);
        let shared = Rc::new(EditorShared {
            window,
            sizer: Cell::new(None),
            size: Cell::new((w, h)),
            close_requested: Cell::new(false),
            geometry_changed_at: Cell::new(None),
            in_plugin_resize: Cell::new(false),
            resizable: Cell::new(resizable),
            mapped: Cell::new(false),
            destroyed: Cell::new(false),
            position,
        });
        x.editors.borrow_mut().push(Rc::clone(&shared));
        x.watch(true);
        let this = Self { shared, sizer: None, owner, x11: x };
        this.set_title(title);
        Ok(this)
    }

    pub fn hwnd_u64(&self) -> u64 {
        u64::from(self.shared.window)
    }

    /// プラグインとのサイズ交渉口を差し込む (**attach の前に** — Windows 版の doc)。
    pub fn attach_sizer(&mut self, sizer: Box<dyn EditorSizer>) {
        let ptr: *const dyn EditorSizer = &*sizer;
        self.sizer = Some(sizer);
        self.shared.sizer.set(Some(ptr));
        self.update_size_hints(self.shared.size.get());
    }

    /// Windows 版は「view がコンテナから外れて popup に化けた」を追うための基準を控える (Win32 だけの症状)。
    pub fn record_view_baseline(&self) {}

    /// WM の ✕ が押された (1 回だけ true を返す)。
    pub fn take_close_request(&self) -> bool {
        self.shared.close_requested.replace(false)
    }

    /// この窓が今アクティブなら、閉じた後に前面を戻す先 (owner)。
    pub fn owner_to_restore_if_foreground(&self) -> Option<WindowId> {
        let OwnerBinding::OwnedBy(owner) = self.owner else { return None };
        (self.x11.active_window() == Some(self.shared.window)).then_some(owner)
    }

    pub fn is_window_alive(&self) -> bool {
        !self.shared.destroyed.get()
    }

    /// 位置 / サイズの変化が落ち着いたら (`GEOMETRY_SETTLE`)、その値を 1 回だけ返す。
    pub fn take_geometry_change(&self) -> Option<EditorWindowGeometry> {
        let at = self.shared.geometry_changed_at.get()?;
        if at.elapsed() < GEOMETRY_SETTLE {
            return None;
        }
        self.shared.geometry_changed_at.set(None);
        self.persistable_geometry()
    }

    /// client の左上 (root 座標) とサイズ。
    pub fn geometry(&self) -> EditorWindowGeometry {
        let (width, height) = self.x11.client_size(self.shared.window).unwrap_or_else(|| self.shared.size.get());
        let (x, y) = self
            .x11
            .conn
            .translate_coordinates(self.shared.window, self.x11.root, 0, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((0, 0), |t| (i32::from(t.dst_x), i32::from(t.dst_y)));
        EditorWindowGeometry { x, y, width, height }
    }

    /// 保存してよいジオメトリ (表示中だけ)。
    pub fn persistable_geometry(&self) -> Option<EditorWindowGeometry> {
        (self.shared.mapped.get() && !self.shared.destroyed.get()).then(|| self.geometry())
    }

    pub fn set_resizable(&self, resizable: bool) {
        self.shared.resizable.set(resizable);
        self.update_size_hints(self.shared.size.get());
        let _ = self.x11.conn.flush();
    }

    pub fn set_title(&self, title: &str) {
        let (conn, a, window) = (&self.x11.conn, &self.x11.atoms, self.shared.window);
        let _ = conn.change_property8(PropMode::REPLACE, window, a._NET_WM_NAME, a.UTF8_STRING, title.as_bytes());
        // EWMH を読まない WM 向け (ICCCM の WM_NAME は Latin-1 だが、読めない文字は WM が化かすだけ)。
        let _ = conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes());
        let _ = conn.flush();
    }

    /// client を `width × height` にする (ホスト起点 — `ConfigureNotify` でプラグインへ通知が届く)。
    pub fn set_client_size(&self, width: u32, height: u32) {
        let size = (clamp_dim(width), clamp_dim(height));
        // 固定の軸の min = max を新しいサイズへ移してから変える (先に変えると WM が古い hints で戻す)。
        self.update_size_hints(size);
        self.x11.resize(self.shared.window, size.0, size.1);
    }

    pub fn show_and_focus(&self) {
        let _ = self.x11.conn.map_window(self.shared.window);
        self.shared.mapped.set(true);
        self.x11.request_activate(self.shared.window);
    }

    pub fn hide(&self) {
        let _ = self.x11.conn.unmap_window(self.shared.window);
        let _ = self.x11.conn.flush();
        self.shared.mapped.set(false);
    }
}

impl Drop for EditorWindow {
    fn drop(&mut self) {
        // sizer を外してから窓を壊す (壊す途中の event がプラグインを呼ばない)。
        self.shared.sizer.set(None);
        self.sizer = None;
        self.x11.editors.borrow_mut().retain(|e| !Rc::ptr_eq(e, &self.shared));
        if self.x11.editors.borrow().is_empty() {
            self.x11.watch(false);
        }
        if !self.shared.destroyed.get() {
            let _ = self.x11.conn.destroy_window(self.shared.window);
        }
        let _ = self.x11.conn.flush();
    }
}

/// エディタを閉じた後、前面を本体窓へ戻す (Windows 版の doc: アクティブな窓を壊すと前面は owner ではない窓へ移る)。
pub fn restore_foreground_to_owner(owner: WindowId) {
    if let (Some(x), Ok(owner)) = (x11_if_connected(), Window::try_from(owner)) {
        x.request_activate(owner);
    }
}

/// [`plugin_requested_resize`] の結果 (Windows 版と同じ)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginResizeOutcome {
    /// 窓を直し、`onSize` / `set_size` まで済ませた。
    Applied,
    /// **再入中なので拒否した** (非同期経路へ積み直さない)。
    Rejected,
    /// この窓では処理できない (GUI 未 open / plugin-main 以外のスレッド / sizer 未 attach)。
    NotApplicable,
}

/// プラグイン起点のリサイズ: **同じコールスタックで** 窓を直し、プラグインへ通知まで済ませる (module doc)。
/// plugin-main 以外のスレッド (CLAP の `request_resize` は `[thread-safe]`) からは接続が見えないので
/// `NotApplicable` (呼び側が plugin-main の非同期経路へ回す)。
pub fn plugin_requested_resize(window: u64, width: u32, height: u32) -> PluginResizeOutcome {
    let log = |outcome: PluginResizeOutcome, reason: &str| {
        tracing::info!(target: RESIZE_TARGET, window = format!("{window:#x}"), want_w = width, want_h = height, ?outcome, reason, "plugin requested resize");
        outcome
    };
    let Some(x) = x11_if_connected() else {
        return log(PluginResizeOutcome::NotApplicable, "no X11 connection on this thread");
    };
    let Some(shared) = Window::try_from(window).ok().and_then(|w| x.find(w)) else {
        return log(PluginResizeOutcome::NotApplicable, "no editor window");
    };
    if shared.in_plugin_resize.get() {
        return log(PluginResizeOutcome::Rejected, "re-entrant (already resizing)");
    }
    let Some(sizer) = shared.sizer() else {
        return log(PluginResizeOutcome::NotApplicable, "no live sizer (gui not attached)");
    };
    let want = (clamp_dim(width), clamp_dim(height));
    // 判定はコンテナ窓のサイズで (プラグインの view サイズではない — Windows 版の doc の r.md #65)。
    if shared.size.get() == want {
        return log(PluginResizeOutcome::Applied, "container already at the requested size");
    }
    shared.in_plugin_resize.set(true);
    set_size_hints(&x, shared.window, want, shared.resizable.get(), sizer.resize_hints(), None);
    x.resize(shared.window, want.0, want.1);
    shared.size.set(want);
    shared.geometry_changed_at.set(Some(Instant::now()));
    if sizer.plugin_view_size() != Some(want) {
        sizer.notify_client_size(want.0, want.1);
    }
    shared.in_plugin_resize.set(false);
    log(PluginResizeOutcome::Applied, "resized")
}

/// plugin-main の `poll` に載せる X11 の接続の fd (まだ繋いでいなければ `None`)。
pub fn poll_fd() -> Option<std::os::fd::RawFd> {
    use std::os::fd::AsRawFd;
    x11_if_connected().filter(|x| !x.broken.get()).map(|x| x.conn.stream().as_raw_fd())
}

/// 位置 / サイズの送り待ちが落ち着く時刻 (plugin-main がその時刻に起きて [`EditorWindow::take_geometry_change`] を
/// 見る)。
pub fn next_deadline() -> Option<Instant> {
    let x = x11_if_connected()?;
    x.editors.borrow().iter().filter_map(|e| e.geometry_changed_at.get()).map(|at| at + GEOMETRY_SETTLE).min()
}

/// 届いている X11 の event を全部配る (読めるようになった fd / プラグインの GUI 呼び出しの合間)。
/// 戻り値 = 何か配ったか。
pub fn dispatch_events() -> bool {
    let Some(x) = x11_if_connected().filter(|x| !x.broken.get()) else { return false };
    // 先に全部取り出す (配る途中でプラグインがこのモジュールへ戻ってくるので、接続を借りたまま配らない)。
    let mut events = Vec::new();
    loop {
        match x.conn.poll_for_event() {
            Ok(Some(event)) => events.push(event),
            Ok(None) => break,
            Err(e) => {
                // X server が居なくなった等。fd は読める / HUP のまま残るので、poll から外す (空回りしない)。
                tracing::error!(error = %e, "X11 connection for plugin editor windows broke; editors stop responding");
                x.broken.set(true);
                break;
            }
        }
    }
    let any = !events.is_empty();
    for event in events {
        handle_event(&x, event);
    }
    let _ = x.conn.flush();
    any
}

fn handle_event(x: &X11, event: Event) {
    match event {
        Event::ConfigureNotify(e) => {
            if let Some(shared) = x.find(e.window) {
                on_configure(x, &shared, (u32::from(e.width), u32::from(e.height)));
            }
        }
        Event::ClientMessage(e) => {
            if e.type_ == x.atoms.WM_PROTOCOLS
                && e.data.as_data32()[0] == x.atoms.WM_DELETE_WINDOW
                && let Some(shared) = x.find(e.window)
            {
                shared.close_requested.set(true);
            }
        }
        Event::MapNotify(e) => {
            if let Some(shared) = x.find(e.window) {
                shared.mapped.set(true);
            }
        }
        Event::UnmapNotify(e) => {
            if let Some(shared) = x.find(e.window) {
                shared.mapped.set(false);
            }
        }
        Event::DestroyNotify(e) => {
            if let Some(shared) = x.find(e.window) {
                shared.destroyed.set(true);
                shared.close_requested.set(true);
            }
        }
        Event::PropertyNotify(e) if e.window == x.root && e.atom == x.atoms._NET_ACTIVE_WINDOW => {
            store_windows_active(x.editor_is_active());
        }
        // raw 入力は毎秒数百通来うる (押したままの移動) ので、ここでは X server に問い合わせない。active かは
        // `_NET_ACTIVE_WINDOW` の PropertyNotify で追っている値 (`WINDOWS_ACTIVE`) を読む。
        Event::XinputRawKeyPress(e) => {
            x.user_time.set(e.time);
            if WINDOWS_ACTIVE.load(Ordering::Acquire) {
                crate::user_edit::note_key_input(e.detail as usize);
            }
        }
        Event::XinputRawButtonPress(e) => {
            x.user_time.set(e.time);
            x.buttons_down.set(x.buttons_down.get() + 1);
            if x.pointer_over_editor() {
                crate::user_edit::note_mouse_input();
            }
        }
        Event::XinputRawButtonRelease(_) => {
            x.buttons_down.set(x.buttons_down.get().saturating_sub(1));
        }
        Event::XinputRawMotion(_) => {
            // ボタンを押したままの移動 (ノブのドラッグ) だけ。素の移動は入力に数えない。
            if x.buttons_down.get() > 0 && WINDOWS_ACTIVE.load(Ordering::Acquire) {
                crate::user_edit::note_mouse_input();
            }
        }
        // 要求は返事を待たない (unchecked) ので、失敗はここに来る。エディタの窓が先に壊された後の要求 (BadWindow)
        // など、起きても続けられるものばかりだが、跡は残す。
        Event::Error(e) => {
            tracing::warn!(error = ?e.error_kind, bad_value = e.bad_value, major = e.major_opcode, "X11 request for a plugin editor window failed");
        }
        _ => {}
    }
}

/// 窓のサイズが変わった (WM のドラッグ / こちらの `configure`)。矯正して、プラグインへ通知する。
fn on_configure(x: &X11, shared: &EditorShared, now: (u32, u32)) {
    shared.geometry_changed_at.set(Some(Instant::now()));
    if now == shared.size.get() {
        // 位置だけ変わった。
        return;
    }
    shared.size.set(now);
    if shared.in_plugin_resize.get() {
        // プラグイン起点 (`plugin_requested_resize` が通知まで済ませる)。
        return;
    }
    let Some(sizer) = shared.sizer() else { return };
    let constrained = sizer.constrain_client_size(now.0, now.1);
    if constrained != now {
        // 矯正で変わった: 窓を直す (戻ってくる `ConfigureNotify` は上の「同じサイズ」で止まる)。
        tracing::debug!(target: RESIZE_TARGET, from = ?now, to = ?constrained, "editor resize constrained by the plugin");
        x.resize(shared.window, constrained.0, constrained.1);
        shared.size.set(constrained);
    }
    if sizer.plugin_view_size() != Some(constrained) {
        sizer.notify_client_size(constrained.0, constrained.1);
    }
}
