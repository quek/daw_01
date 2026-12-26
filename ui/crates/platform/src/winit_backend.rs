//! winit を `WindowBackend` / イベント駆動に橋渡しするバックエンド。

use std::sync::Arc;
use std::time::Instant;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition as WinitPos, PhysicalSize as WinitPhysSize, PhysicalSize as WinitSize};
use winit::window::{
    ImeCapabilities, ImeEnableRequest, ImeHint, ImePurpose, ImeRequest, ImeRequestData,
};
use winit::cursor::CursorIcon as WinitCursor;
use winit::event::{
    ButtonSource, ElementState as WinitElemState, Ime as WinitIme, MouseButton as WinitMouseBtn,
    MouseScrollDelta, WindowEvent,
};
use winit::data_transfer::TypeHint;
use winit::event_loop::{ActiveEventLoop, AsyncRequestSerial, DndAction, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey as WinitPhysKey};
use winit::window::{Window, WindowAttributes, WindowId};

use crate::event::{
    AppEvent, ElementState, KeyEvent, Modifiers, MouseButton, PhysicalKey, PhysicalPosition,
    PhysicalSize, ScrollDelta,
};
use crate::text_document::{ImeTextEdit, TextDocument};
use crate::window::{AppHost, CursorIcon, WindowBackend};

// TSF (`ITextStoreACP`) は STA / UI スレッド専有なので、COM オブジェクトを `WinitWindow`
// (Send 要求あり) に持たせず、イベントループスレッドの thread-local に置く。winit の
// メッセージポンプ・`frame()` flush・msctf からの store 呼び出しはすべてこのスレッド。
//
// 初期化は 1 度きり試行する (失敗時に毎フレーム `CoInitializeEx` を呼ばない)。
// `Failed` は apartment 衝突 (wgpu が先に MTA 化した等) で TSF を諦め winit IMM に fallback した状態。
//
// teardown (Deactivate / CoUninitialize) は `TsfManager::Drop` = この thread-local の destructor 任せ。
// `run_app` (winit) は `event_loop.exit()` で **return** するので、通常の `main` 終了で main スレッドの
// TLS destructor が走り Drop が発火する (= best-effort で成立)。`std::process::exit` / `panic=abort` /
// プラグイン host が thread を再利用する経路では Drop が走らず CoUninitialize が未 balance になる
// (将来 embedded host を実装する際は close 時の明示 teardown を足すこと)。
#[cfg(target_os = "windows")]
enum TsfSlot {
    Untried,
    Failed,
    Active(crate::tsf::TsfManager),
}

#[cfg(target_os = "windows")]
thread_local! {
    static TSF_MANAGER: std::cell::RefCell<TsfSlot> =
        const { std::cell::RefCell::new(TsfSlot::Untried) };
}

/// winit の `Window` を `WindowBackend` 実装でラップしたもの。
#[derive(Clone)]
pub struct WinitWindow {
    inner: Arc<dyn Window>,
    /// Wayland の warp の状態機械 (`WARP_*`)。clone した窓と共有する。
    warp: Arc<std::sync::atomic::AtomicU8>,
}

/// warp していない。
const WARP_IDLE: u8 = 0;
/// lock して hint を積んだ。次の present で commit される。
const WARP_HINTED: u8 = 1;
/// hint を commit した present が済んだ。次の present の前に unlock する。
const WARP_COMMITTED: u8 = 2;
/// 利用者が固定している ([`WindowBackend::lock_pointer`])。
const WARP_HELD: u8 = 3;

impl WinitWindow {
    pub fn new(window: Arc<dyn Window>) -> Self {
        Self { inner: window, warp: Arc::new(std::sync::atomic::AtomicU8::new(WARP_IDLE)) }
    }

    /// 内部の winit `Window` への参照。consumer (例: daw_01 の独自イベントループ)
    /// が title / redraw / minimize / window_state 保存など winit を直接触る必要が
    /// あるときに使う。
    pub fn inner(&self) -> &Arc<dyn Window> {
        &self.inner
    }

    /// 他のプロセスや OS の窓 API に渡す窓の id (Windows: `HWND` / X11: Window id)。
    /// Wayland の窓のように数値の id を持たない窓は `None`。
    pub fn native_window_id(&self) -> Option<u64> {
        use raw_window_handle::RawWindowHandle;
        let handle = self.inner.window_handle().ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as u64),
            RawWindowHandle::Xlib(h) => Some(xlib_window_id(h.window)),
            RawWindowHandle::Xcb(h) => Some(u64::from(h.window.get())),
            _ => None,
        }
    }
}

/// X11 の Window id (`c_ulong`) を u64 へ。
#[allow(clippy::useless_conversion, reason = "c_ulong は 64 bit の Linux では u64 だが、32 bit では u32")]
fn xlib_window_id(window: std::ffi::c_ulong) -> u64 {
    u64::from(window)
}

impl HasWindowHandle for WinitWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.inner.window_handle()
    }
}

impl HasDisplayHandle for WinitWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.inner.display_handle()
    }
}

impl WindowBackend for WinitWindow {
    fn inner_size(&self) -> PhysicalSize {
        let s: WinitPhysSize<u32> = self.inner.surface_size();
        PhysicalSize { width: s.width, height: s.height }
    }

    fn scale_factor(&self) -> f64 {
        self.inner.scale_factor()
    }

    fn request_redraw(&self) {
        self.inner.request_redraw();
    }

    fn pre_present_notify(&self) {
        use std::sync::atomic::Ordering;
        match self.warp.load(Ordering::Acquire) {
            WARP_HINTED => {
                // この present が hint を commit する。unlock は次の present の前 (もう 1 frame 要る)。
                self.warp.store(WARP_COMMITTED, Ordering::Release);
                self.inner.request_redraw();
            }
            WARP_COMMITTED => {
                let _ = self.inner.set_cursor_grab(winit::window::CursorGrabMode::None);
                self.warp.store(WARP_IDLE, Ordering::Release);
            }
            _ => {}
        }
        self.inner.pre_present_notify();
    }

    fn set_cursor(&self, cursor: CursorIcon) {
        // E2 (r.md #8): `Hidden` は winit では cursor 形状でなく visibility の別 API。
        // それ以外は visible に戻してから形状を設定する。
        if cursor == CursorIcon::External {
            return;
        }
        if cursor == CursorIcon::Hidden {
            self.inner.set_cursor_visible(false);
        } else {
            self.inner.set_cursor_visible(true);
            self.inner.set_cursor(map_cursor(cursor).into());
        }
    }

    fn set_cursor_position(&self, x: f32, y: f32) {
        use std::sync::atomic::Ordering;
        use winit::window::CursorGrabMode;
        let wayland = matches!(self.inner.window_handle().map(|h| h.as_raw()), Ok(raw_window_handle::RawWindowHandle::Wayland(_)));
        if self.warp.load(Ordering::Acquire) == WARP_HELD {
            return;
        }
        if wayland {
            // Wayland のアプリはポインタを lock している間しか動かせない (docs/plan_wayland_native.md §7.6)。lock → hint →
            // 次の present で commit → unlock。当たったかは同期では分からない (compositor が hint を当てる)。
            if self.warp.load(Ordering::Acquire) == WARP_IDLE {
                let _ = self.inner.set_cursor_grab(CursorGrabMode::Locked);
            }
            let _ = self.inner.set_cursor_position(WinitPos::new(f64::from(x), f64::from(y)).into());
            self.warp.store(WARP_HINTED, Ordering::Release);
            self.inner.request_redraw();
            return;
        }
        // best-effort: 未対応プラットフォームでは Err になるが致命的でないので握りつぶす。
        let _ = self
            .inner
            .set_cursor_position(WinitPos::new(f64::from(x), f64::from(y)).into());
    }

    fn lock_pointer(&self) -> bool {
        // 前の warp が固定を外すのを待っていたら、先に外す (そのまま使うと、前の位置の hint が残る)。
        if self.warp.swap(WARP_HELD, std::sync::atomic::Ordering::AcqRel) != WARP_IDLE {
            let _ = self.inner.set_cursor_grab(winit::window::CursorGrabMode::None);
        }
        self.inner.set_cursor_grab(winit::window::CursorGrabMode::Locked).is_ok()
    }

    fn unlock_pointer(&self, at: Option<(f32, f32)>) {
        self.warp.store(WARP_IDLE, std::sync::atomic::Ordering::Release);
        match at {
            Some((x, y)) => self.set_cursor_position(x, y),
            None => {
                let _ = self.inner.set_cursor_grab(winit::window::CursorGrabMode::None);
            }
        }
    }

    fn set_ime_allowed(&self, allowed: bool) {
        // 無効化は常に通す。有効化は能力 (cursor area) を宣言して 1 度だけ。
        let request = if allowed {
            let caps = ImeCapabilities::new().with_hint_and_purpose().with_cursor_area();
            let data = ImeRequestData::default()
                .with_hint_and_purpose(ImeHint::NONE, ImePurpose::Normal)
                .with_cursor_area(WinitPos::new(0, 0).into(), WinitSize::new(0, 0).into());
            match ImeEnableRequest::new(caps, data) {
                Some(enable) => ImeRequest::Enable(enable),
                None => return,
            }
        } else {
            ImeRequest::Disable
        };
        // 有効化済みへの再有効化や無効化済みへの無効化は Err (AlreadyEnabled 等) で、
        // どちらも状態は望みの形なので捨てる。
        let _ = self.inner.request_ime_update(request);
    }

    fn set_ime_cursor_area(&self, x: f64, y: f64, w: f64, h: f64) {
        // 物理ピクセルで指定 (winit が IME に渡してくれる)。cursor area を宣言していない
        // (IME が有効でない / backend が非対応) ときは何もしない。
        if !self.inner.ime_capabilities().is_some_and(|caps| caps.cursor_area()) {
            return;
        }
        let area = ImeRequestData::default().with_cursor_area(
            WinitPos::new(x, y).into(),
            WinitSize::new(w.max(1.0), h.max(1.0)).into(),
        );
        let _ = self.inner.request_ime_update(ImeRequest::Update(area));
    }

    fn set_text_input_document(&self, doc: Option<&TextDocument>) {
        #[cfg(target_os = "windows")]
        {
            let hwnd = tsf_hwnd(self.inner.as_ref());
            let win = Arc::clone(&self.inner);
            TSF_MANAGER.with(|cell| {
                let mut slot = cell.borrow_mut();
                // text_input が実際に focus した (doc=Some) 初回にだけ TSF を init する。
                // text field を一切持たない app (mixer 等) は COM apartment を起こさない。
                if matches!(*slot, TsfSlot::Untried) && doc.is_some() {
                    // IME が store を編集したら redraw を要求し、次フレームで drain させる。
                    let init = hwnd.map(|h| {
                        let redraw: std::rc::Rc<dyn Fn()> =
                            std::rc::Rc::new(move || win.request_redraw());
                        crate::tsf::TsfManager::new(h, redraw)
                    });
                    *slot = match init {
                        Some(Ok(mgr)) => TsfSlot::Active(mgr),
                        Some(Err(e)) => {
                            // TSF が使えない環境 (apartment 衝突等) は winit IMM に degrade。
                            // 原因究明のため 1 度だけ警告する (library が stderr を汚すのは初期化失敗時のみ)。
                            eprintln!("[daw-ui] TSF 初期化失敗、winit IMM に fallback: {e}");
                            TsfSlot::Failed
                        }
                        None => TsfSlot::Failed,
                    };
                }
                if let TsfSlot::Active(mgr) = &*slot {
                    mgr.set_document(doc);
                }
            });
        }
        #[cfg(not(target_os = "windows"))]
        let _ = doc;
    }

    fn take_ime_text_edits(&self) -> Vec<ImeTextEdit> {
        #[cfg(target_os = "windows")]
        {
            TSF_MANAGER.with(|cell| {
                if let TsfSlot::Active(mgr) = &*cell.borrow() {
                    mgr.take_ime_edits()
                } else {
                    Vec::new()
                }
            })
        }
        #[cfg(not(target_os = "windows"))]
        Vec::new()
    }

    fn set_title(&self, title: &str) {
        self.inner.set_title(title);
    }
}

/// 1 フレーム分の駆動 (`AppEvent::Tick` + `on_render`) を行う。
///
/// winit の `RedrawRequested` ハンドラから直接呼ぶほか、baseview など別の
/// `WindowBackend` 実装からも呼べる (host 駆動の frame push に対応するため)。
///
/// 戻り値: `host.on_render()` が `true` を返した場合は再描画継続のリクエスト。
/// 呼び出し側は必要に応じて `WindowBackend::request_redraw` を呼ぶ。
pub fn drive_one_frame<H: AppHost>(host: &mut H, last_tick: &mut Instant) -> bool {
    let now = Instant::now();
    let dt = now.duration_since(*last_tick);
    *last_tick = now;
    host.on_event(AppEvent::Tick(dt));
    host.on_render()
}

/// アプリ起動エントリ — `AppHost` を渡して winit イベントループを走らせる。
///
/// `factory` は `WindowBackend` を受け取って `AppHost` を組み立てるクロージャ。
/// これによりアプリ側は winit を直接知らずに済む。
///
/// # Errors
/// イベントループ初期化失敗時。
pub fn run_app<H, F>(window_attrs: WindowAttributes, factory: F) -> Result<(), winit::error::EventLoopError>
where
    H: AppHost + 'static,
    F: FnOnce(WinitWindow) -> H + 'static,
{
    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);

    let runner = WinitRunner::<H, F> {
        attrs: Some(window_attrs),
        factory: Some(factory),
        host: None,
        window: None,
        file_drag: FileDragTracker::default(),
        last_tick: Instant::now(),
    };
    event_loop.run_app(Box::new(runner))
}

struct WinitRunner<H: AppHost, F: FnOnce(WinitWindow) -> H> {
    attrs: Option<WindowAttributes>,
    factory: Option<F>,
    host: Option<H>,
    window: Option<WinitWindow>,
    file_drag: FileDragTracker,
    last_tick: Instant,
}

/// OS が持つ実カーソル位置 (client 座標) を `PointerMoved` として流し込む。
/// Windows で、フォーカスを伴うクリックの前に位置が不明なときの補正に使う。
/// 取得できないプラットフォームでは no-op (= 従来どおり直近の cur_pos が使われる)。
fn sync_pointer_from_os<H: AppHost>(window: Option<&WinitWindow>, host: &mut H) {
    if let Some(w) = window
        && let Some(pos) = query_cursor_pos_in_window(&*w.inner)
    {
        host.on_event(AppEvent::PointerMoved(pos));
    }
}

/// OS からの file drag (winit 0.31 の DnD) を中立 `AppEvent::FileDrag*` に変換する。
///
/// winit 0.31 の DnD は「入ったら受け入れる action を宣言し、drop されたら中身を非同期に
/// 取りに行く」形なので、drop の位置と取得の serial をここで覚える。`run_app` と
/// daw_gui の独自イベントループ (`view/runner.rs`) の両方がこれを通す。
#[derive(Default)]
pub struct FileDragTracker {
    /// 直近の drag の位置 (drop event は位置を持たない)。
    pos: Option<WinitPos<f64>>,
    /// drop 後に `fetch_data_transfer` で要求した、まだ届いていない取得。
    pending: Option<(AsyncRequestSerial, Option<WinitPos<f64>>)>,
}

impl FileDragTracker {
    /// DnD に関する `WindowEvent` なら処理して true を返す (中立イベントは `emit` へ)。
    pub fn handle(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        event: &WindowEvent,
        mut emit: impl FnMut(AppEvent),
    ) -> bool {
        match event {
            WindowEvent::DragEntered { id, position } => {
                // 受け入れる action を宣言しないと OS には「拒否」と見える。ファイルを
                // 取り込む (コピー) だけなので Copy。
                let _ = event_loop.set_valid_dnd_actions(*id, &[DndAction::Copy]);
                self.pos = *position;
                emit(AppEvent::FileDragEntered { pos: position.map(map_pos) });
            }
            WindowEvent::DragPosition { position, .. } => {
                self.pos = Some(*position);
                emit(AppEvent::FileDragMoved { pos: map_pos(*position) });
            }
            WindowEvent::DragDropped { id, .. } => {
                let drop_pos = self.pos.take();
                match event_loop.fetch_data_transfer(*id, &TypeHint::UriList) {
                    Ok(serial) => self.pending = Some((serial, drop_pos)),
                    // 取得を要求できなかった drop は、hover の表示だけ消して捨てる。
                    Err(_) => emit(AppEvent::FileDragLeft),
                }
            }
            WindowEvent::DragLeft { .. } => {
                self.pos = None;
                emit(AppEvent::FileDragLeft);
            }
            WindowEvent::DataTransferReceived { serial, value, .. } => {
                let Some((pending, drop_pos)) = self.pending else { return false };
                if pending != *serial {
                    return false;
                }
                self.pending = None;
                let paths = value
                    .try_as_uris()
                    .map(|uris| uris.iter().filter_map(|u| file_uri_to_path(u)).collect())
                    .unwrap_or_default();
                emit(AppEvent::FileDragDropped { paths, pos: drop_pos.map(map_pos) });
            }
            _ => return false,
        }
        true
    }
}

fn map_pos(p: WinitPos<f64>) -> PhysicalPosition {
    PhysicalPosition { x: p.x, y: p.y }
}

/// path を `file://` の URI にする (RFC 3986。unreserved と `/` 以外は百分率符号化)。絶対 path でなければ `None`。
#[must_use]
pub fn path_to_file_uri(path: &std::path::Path) -> Option<String> {
    use std::fmt::Write as _;
    #[cfg(windows)]
    let text = format!("/{}", path.to_str()?.replace('\\', "/"));
    #[cfg(not(windows))]
    let text = path.to_str()?.to_owned();
    if !text.starts_with('/') {
        return None;
    }
    let mut out = String::from("file://");
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~' | b':') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    Some(out)
}

/// `file://` の URI を path にする。`file` 以外 (http など) と path でない URI は `None`。
pub fn file_uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file://host/path` の host は localhost か空だけを受ける。
    let path = match rest.find('/') {
        Some(0) => rest,
        Some(i) if rest[..i].eq_ignore_ascii_case("localhost") => &rest[i..],
        _ => return None,
    };
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = path.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    // Windows: `file:///C:/x` の先頭の `/` は path に含めない。
    #[cfg(windows)]
    let decoded = match decoded.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => decoded[1..].to_owned(),
        _ => decoded,
    };
    Some(std::path::PathBuf::from(decoded))
}

impl<H: AppHost, F: FnOnce(WinitWindow) -> H> ApplicationHandler for WinitRunner<H, F> {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = self.attrs.take().expect("WindowAttributes 既に消費");
        let window = event_loop.create_window(attrs).expect("create_window 失敗");
        let win = WinitWindow::new(Arc::from(window));
        let factory = self.factory.take().expect("factory 既に消費");
        let host = factory(win.clone());
        self.window = Some(win);
        self.host = Some(host);
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(host) = self.host.as_mut() else { return };

        if self.file_drag.handle(event_loop, &event, |ev| host.on_event(ev)) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                host.on_event(AppEvent::CloseRequested);
                event_loop.exit();
            }
            WindowEvent::SurfaceResized(size) => {
                host.on_event(AppEvent::Resized(PhysicalSize { width: size.width, height: size.height }));
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                host.on_event(AppEvent::ScaleFactorChanged(scale_factor));
            }
            WindowEvent::PointerMoved { position, primary: true, .. } => {
                host.on_event(AppEvent::PointerMoved(map_pos(position)));
            }
            // 0.31 は Entered の後に Moved が来ない。Entered の位置を Moved として流す。
            WindowEvent::PointerEntered { position, primary: true, .. } => {
                host.on_event(AppEvent::PointerEntered);
                host.on_event(AppEvent::PointerMoved(map_pos(position)));
            }
            WindowEvent::PointerLeft { primary: true, .. } => host.on_event(AppEvent::PointerLeft),
            WindowEvent::PointerButton { state, button, primary: true, .. } => {
                let Some(button) = map_button_source(&button) else { return };
                // Windows 対策: フォーカス取得を伴うクリック (例: Alt-Tab で戻った直後)
                // では `WM_MOUSEMOVE` が発火せず `PointerMoved` が来ないため、OS に
                // カーソル位置を問い合わせて synthetic `PointerMoved` を先に流す。
                // これがないとクリック位置が不明 (`cur_pos = None`) のまま widget に
                // 流れて、ボタン等の hit-test が空振りする。
                sync_pointer_from_os(self.window.as_ref(), host);
                host.on_event(AppEvent::PointerInput { button, state: map_state(state) });
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(delta) = map_scroll(delta) {
                    host.on_event(AppEvent::Scroll(delta));
                }
            }
            WindowEvent::Focused(f) => host.on_event(AppEvent::Focus(f)),
            WindowEvent::ModifiersChanged(mods) => {
                host.on_event(AppEvent::ModifiersChanged(map_modifiers(&mods)));
            }
            WindowEvent::Ime(ime) => match ime {
                WinitIme::Preedit(text, cursor) => {
                    host.on_event(AppEvent::ImePreedit { text, cursor });
                }
                WinitIme::Commit(text) => {
                    host.on_event(AppEvent::ImeCommit(text));
                }
                // Enabled / Disabled / DeleteSurrounding は、ライブラリでは状態遷移を別途
                // 管理しているのでここで利用者に通知する必要はない。
                _ => {}
            },
            WindowEvent::KeyboardInput { event, .. } => host.on_event(AppEvent::Keyboard(map_key_event(&event))),
            WindowEvent::RedrawRequested => {
                let request_more = drive_one_frame(host, &mut self.last_tick);
                if request_more
                    && let Some(w) = self.window.as_ref()
                {
                    w.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &dyn ActiveEventLoop) {
        // 連続描画が必要ならここで request_redraw する設計だが、
        // M1 では event-driven 再描画 (RedrawRequested) のみで十分。
    }
}

/// winit のボタン源を中立 `MouseButton` に変換。タッチ・ペンのボタンは `None`
/// (primary の pointer は座標の event で扱い、ボタンとしては mouse だけを通す)。
pub fn map_button_source(b: &ButtonSource) -> Option<MouseButton> {
    match b {
        ButtonSource::Mouse(b) => Some(map_button(*b)),
        ButtonSource::Unknown(n) => Some(MouseButton::Other(*n)),
        _ => None,
    }
}

/// winit のマウスボタンを中立 `MouseButton` に変換。独自イベントループを持つ
/// consumer (daw_01 runner 等) が `run_app` を使わず WindowEvent を直接捌くときに使う。
pub fn map_button(b: WinitMouseBtn) -> MouseButton {
    match b {
        WinitMouseBtn::Left => MouseButton::Left,
        WinitMouseBtn::Right => MouseButton::Right,
        WinitMouseBtn::Middle => MouseButton::Middle,
        // E3 (r.md #8): Back / Forward を専用 variant に (旧実装は両方 Other(0xffff)
        // に畳んで区別不能だった)。
        WinitMouseBtn::Back => MouseButton::Back,
        WinitMouseBtn::Forward => MouseButton::Forward,
        // Button6 以降 (repr(u8) の判別値がそのまま番号。non_exhaustive ではないが数が多い)。
        other => MouseButton::Other(u16::from(other as u8)),
    }
}

/// winit の修飾キー状態を中立 `Modifiers` に変換 ([`map_button`] と同じ用途)。
pub fn map_modifiers(mods: &winit::event::Modifiers) -> Modifiers {
    let st = mods.state();
    Modifiers { ctrl: st.control_key(), shift: st.shift_key(), alt: st.alt_key(), logo: st.meta_key() }
}

/// winit のキー入力を中立 `KeyEvent` に変換 ([`map_button`] と同じ用途)。
///
/// OS の auto-repeat (`repeat`) は落とさずに渡す — shortcut 層 (`Ui::frame`) が落とし、
/// text_input の Backspace / 矢印の長押しはそれで動く。
pub fn map_key_event(event: &winit::event::KeyEvent) -> KeyEvent {
    KeyEvent {
        state: map_state(event.state),
        text: event.text.as_ref().map(ToString::to_string),
        physical_key: map_phys_key(event.physical_key),
        repeat: event.repeat,
    }
}

/// winit のホイール量を中立 `ScrollDelta` に変換 ([`map_button`] と同じ用途)。
///
/// winit の `MouseScrollDelta` は non_exhaustive なので、知らない種類は `None` (無視)。
pub fn map_scroll(delta: MouseScrollDelta) -> Option<ScrollDelta> {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => Some(ScrollDelta::Lines { x, y }),
        MouseScrollDelta::PixelDelta(p) => Some(ScrollDelta::Pixels { x: p.x, y: p.y }),
        _ => None,
    }
}

/// winit の押下状態を中立 `ElementState` に変換 ([`map_button`] と同じ用途)。
pub fn map_state(s: WinitElemState) -> ElementState {
    match s {
        WinitElemState::Pressed => ElementState::Pressed,
        WinitElemState::Released => ElementState::Released,
    }
}

/// winit の物理キーを中立 `PhysicalKey` に変換 ([`map_button`] と同じ用途)。
#[allow(clippy::too_many_lines)]
pub fn map_phys_key(k: WinitPhysKey) -> PhysicalKey {
    match k {
        WinitPhysKey::Code(KeyCode::Escape) => PhysicalKey::Escape,
        WinitPhysKey::Code(KeyCode::Enter) => PhysicalKey::Enter,
        WinitPhysKey::Code(KeyCode::NumpadEnter) => PhysicalKey::NumpadEnter,
        WinitPhysKey::Code(KeyCode::Space) => PhysicalKey::Space,
        WinitPhysKey::Code(KeyCode::Tab) => PhysicalKey::Tab,
        WinitPhysKey::Code(KeyCode::Backspace) => PhysicalKey::Backspace,
        WinitPhysKey::Code(KeyCode::Delete) => PhysicalKey::Delete,
        WinitPhysKey::Code(KeyCode::Home) => PhysicalKey::Home,
        WinitPhysKey::Code(KeyCode::End) => PhysicalKey::End,
        WinitPhysKey::Code(KeyCode::PageUp) => PhysicalKey::PageUp,
        WinitPhysKey::Code(KeyCode::PageDown) => PhysicalKey::PageDown,
        WinitPhysKey::Code(KeyCode::Insert) => PhysicalKey::Insert,
        WinitPhysKey::Code(KeyCode::ArrowUp) => PhysicalKey::ArrowUp,
        WinitPhysKey::Code(KeyCode::ArrowDown) => PhysicalKey::ArrowDown,
        WinitPhysKey::Code(KeyCode::ArrowLeft) => PhysicalKey::ArrowLeft,
        WinitPhysKey::Code(KeyCode::ArrowRight) => PhysicalKey::ArrowRight,
        // Latin alphabet (大文字に正規化)
        WinitPhysKey::Code(KeyCode::KeyA) => PhysicalKey::Char('A'),
        WinitPhysKey::Code(KeyCode::KeyB) => PhysicalKey::Char('B'),
        WinitPhysKey::Code(KeyCode::KeyC) => PhysicalKey::Char('C'),
        WinitPhysKey::Code(KeyCode::KeyD) => PhysicalKey::Char('D'),
        WinitPhysKey::Code(KeyCode::KeyE) => PhysicalKey::Char('E'),
        WinitPhysKey::Code(KeyCode::KeyF) => PhysicalKey::Char('F'),
        WinitPhysKey::Code(KeyCode::KeyG) => PhysicalKey::Char('G'),
        WinitPhysKey::Code(KeyCode::KeyH) => PhysicalKey::Char('H'),
        WinitPhysKey::Code(KeyCode::KeyI) => PhysicalKey::Char('I'),
        WinitPhysKey::Code(KeyCode::KeyJ) => PhysicalKey::Char('J'),
        WinitPhysKey::Code(KeyCode::KeyK) => PhysicalKey::Char('K'),
        WinitPhysKey::Code(KeyCode::KeyL) => PhysicalKey::Char('L'),
        WinitPhysKey::Code(KeyCode::KeyM) => PhysicalKey::Char('M'),
        WinitPhysKey::Code(KeyCode::KeyN) => PhysicalKey::Char('N'),
        WinitPhysKey::Code(KeyCode::KeyO) => PhysicalKey::Char('O'),
        WinitPhysKey::Code(KeyCode::KeyP) => PhysicalKey::Char('P'),
        WinitPhysKey::Code(KeyCode::KeyQ) => PhysicalKey::Char('Q'),
        WinitPhysKey::Code(KeyCode::KeyR) => PhysicalKey::Char('R'),
        WinitPhysKey::Code(KeyCode::KeyS) => PhysicalKey::Char('S'),
        WinitPhysKey::Code(KeyCode::KeyT) => PhysicalKey::Char('T'),
        WinitPhysKey::Code(KeyCode::KeyU) => PhysicalKey::Char('U'),
        WinitPhysKey::Code(KeyCode::KeyV) => PhysicalKey::Char('V'),
        WinitPhysKey::Code(KeyCode::KeyW) => PhysicalKey::Char('W'),
        WinitPhysKey::Code(KeyCode::KeyX) => PhysicalKey::Char('X'),
        WinitPhysKey::Code(KeyCode::KeyY) => PhysicalKey::Char('Y'),
        WinitPhysKey::Code(KeyCode::KeyZ) => PhysicalKey::Char('Z'),
        // 数字キー (上段、Digit0..Digit9)
        WinitPhysKey::Code(KeyCode::Digit0) => PhysicalKey::Digit(0),
        WinitPhysKey::Code(KeyCode::Digit1) => PhysicalKey::Digit(1),
        WinitPhysKey::Code(KeyCode::Digit2) => PhysicalKey::Digit(2),
        WinitPhysKey::Code(KeyCode::Digit3) => PhysicalKey::Digit(3),
        WinitPhysKey::Code(KeyCode::Digit4) => PhysicalKey::Digit(4),
        WinitPhysKey::Code(KeyCode::Digit5) => PhysicalKey::Digit(5),
        WinitPhysKey::Code(KeyCode::Digit6) => PhysicalKey::Digit(6),
        WinitPhysKey::Code(KeyCode::Digit7) => PhysicalKey::Digit(7),
        WinitPhysKey::Code(KeyCode::Digit8) => PhysicalKey::Digit(8),
        WinitPhysKey::Code(KeyCode::Digit9) => PhysicalKey::Digit(9),
        // ファンクションキー
        WinitPhysKey::Code(KeyCode::F1) => PhysicalKey::F(1),
        WinitPhysKey::Code(KeyCode::F2) => PhysicalKey::F(2),
        WinitPhysKey::Code(KeyCode::F3) => PhysicalKey::F(3),
        WinitPhysKey::Code(KeyCode::F4) => PhysicalKey::F(4),
        WinitPhysKey::Code(KeyCode::F5) => PhysicalKey::F(5),
        WinitPhysKey::Code(KeyCode::F6) => PhysicalKey::F(6),
        WinitPhysKey::Code(KeyCode::F7) => PhysicalKey::F(7),
        WinitPhysKey::Code(KeyCode::F8) => PhysicalKey::F(8),
        WinitPhysKey::Code(KeyCode::F9) => PhysicalKey::F(9),
        WinitPhysKey::Code(KeyCode::F10) => PhysicalKey::F(10),
        WinitPhysKey::Code(KeyCode::F11) => PhysicalKey::F(11),
        WinitPhysKey::Code(KeyCode::F12) => PhysicalKey::F(12),
        WinitPhysKey::Code(KeyCode::F13) => PhysicalKey::F(13),
        WinitPhysKey::Code(KeyCode::F14) => PhysicalKey::F(14),
        WinitPhysKey::Code(KeyCode::F15) => PhysicalKey::F(15),
        WinitPhysKey::Code(KeyCode::F16) => PhysicalKey::F(16),
        WinitPhysKey::Code(KeyCode::F17) => PhysicalKey::F(17),
        WinitPhysKey::Code(KeyCode::F18) => PhysicalKey::F(18),
        WinitPhysKey::Code(KeyCode::F19) => PhysicalKey::F(19),
        WinitPhysKey::Code(KeyCode::F20) => PhysicalKey::F(20),
        WinitPhysKey::Code(KeyCode::F21) => PhysicalKey::F(21),
        WinitPhysKey::Code(KeyCode::F22) => PhysicalKey::F(22),
        WinitPhysKey::Code(KeyCode::F23) => PhysicalKey::F(23),
        WinitPhysKey::Code(KeyCode::F24) => PhysicalKey::F(24),
        // M9 P0-1: ASCII 印字可能記号 11 種 (US 配列、shift なし時の char)
        WinitPhysKey::Code(KeyCode::Slash) => PhysicalKey::Char('/'),
        WinitPhysKey::Code(KeyCode::Semicolon) => PhysicalKey::Char(';'),
        WinitPhysKey::Code(KeyCode::Comma) => PhysicalKey::Char(','),
        WinitPhysKey::Code(KeyCode::Period) => PhysicalKey::Char('.'),
        WinitPhysKey::Code(KeyCode::Minus) => PhysicalKey::Char('-'),
        WinitPhysKey::Code(KeyCode::Equal) => PhysicalKey::Char('='),
        WinitPhysKey::Code(KeyCode::BracketLeft) => PhysicalKey::Char('['),
        WinitPhysKey::Code(KeyCode::BracketRight) => PhysicalKey::Char(']'),
        WinitPhysKey::Code(KeyCode::Backslash) => PhysicalKey::Char('\\'),
        WinitPhysKey::Code(KeyCode::Quote) => PhysicalKey::Char('\''),
        WinitPhysKey::Code(KeyCode::Backquote) => PhysicalKey::Char('`'),
        WinitPhysKey::Code(c) => PhysicalKey::Other(c as u32),
        WinitPhysKey::Unidentified(_) => PhysicalKey::Other(0),
    }
}

/// OS にカーソル位置を問い合わせて、ウィンドウ局所座標 (物理ピクセル) で返す。
///
/// **Windows のみ実装**: フォーカス取得を伴うクリックでは `WM_MOUSEMOVE` が
/// 来ない場合があり、winit の `cur_pos` が `None` のまま `MouseInput` が届くため、
/// `MouseInput` 直前に `GetCursorPos` で位置を補う必要がある。
/// 他プラットフォームは `None` を返す (該当の問題が同じ形で出るかは未検証)。
#[cfg(target_os = "windows")]
pub fn query_cursor_pos_in_window(window: &dyn Window) -> Option<PhysicalPosition> {
    use std::ffi::c_void;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let handle = window.window_handle().ok()?;
    let hwnd: HWND = match handle.as_raw() {
        RawWindowHandle::Win32(h) => h.hwnd.get() as *mut c_void,
        _ => return None,
    };
    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&raw mut pt) } == 0 {
        return None;
    }
    if unsafe { ScreenToClient(hwnd, &raw mut pt) } == 0 {
        return None;
    }
    Some(PhysicalPosition { x: f64::from(pt.x), y: f64::from(pt.y) })
}

#[cfg(not(target_os = "windows"))]
pub fn query_cursor_pos_in_window(_window: &dyn Window) -> Option<PhysicalPosition> {
    None
}

/// winit `Window` から TSF 用の `windows` crate `HWND` を取り出す (Windows のみ)。
#[cfg(target_os = "windows")]
fn tsf_hwnd(window: &dyn Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Some(windows::Win32::Foundation::HWND(
            h.hwnd.get() as *mut core::ffi::c_void,
        )),
        _ => None,
    }
}

fn map_cursor(c: CursorIcon) -> WinitCursor {
    match c {
        // Hidden は set_cursor 側で set_cursor_visible(false) として処理する (E2)。
        // ここへ来るのは visible path なので Default 形状にしておく。
        CursorIcon::Default | CursorIcon::Hidden | CursorIcon::External => WinitCursor::Default,
        CursorIcon::Pointer => WinitCursor::Pointer,
        CursorIcon::Text => WinitCursor::Text,
        CursorIcon::Crosshair => WinitCursor::Crosshair,
        CursorIcon::EwResize => WinitCursor::EwResize,
        CursorIcon::NsResize => WinitCursor::NsResize,
        CursorIcon::NwseResize => WinitCursor::NwseResize,
        CursorIcon::Move => WinitCursor::Move,
    }
}

#[cfg(test)]
mod file_uri_tests {
    #[cfg(not(windows))]
    #[test]
    fn path_round_trips_through_uri() {
        let p = std::path::Path::new("/tmp/dnd test/日本語 #1.wav");
        let uri = super::path_to_file_uri(p).unwrap();
        assert_eq!(uri, "file:///tmp/dnd%20test/%E6%97%A5%E6%9C%AC%E8%AA%9E%20%231.wav");
        assert_eq!(super::file_uri_to_path(&uri).as_deref(), Some(p));
        assert!(super::path_to_file_uri(std::path::Path::new("relative.wav")).is_none());
    }

    use super::file_uri_to_path;
    use std::path::PathBuf;

    #[test]
    fn decodes_percent_escapes_and_utf8() {
        assert_eq!(
            file_uri_to_path("file:///tmp/a%20b/%E6%97%A5.wav"),
            Some(PathBuf::from("/tmp/a b/日.wav"))
        );
    }

    #[test]
    fn accepts_localhost_only() {
        assert_eq!(file_uri_to_path("file://localhost/x.wav"), Some(PathBuf::from("/x.wav")));
        assert_eq!(file_uri_to_path("file://otherhost/x.wav"), None);
    }

    #[test]
    fn rejects_non_file_and_malformed() {
        assert_eq!(file_uri_to_path("http://example.com/x.wav"), None);
        assert_eq!(file_uri_to_path("file:///x%2"), None);
        assert_eq!(file_uri_to_path("file:///x%zz"), None);
        assert_eq!(file_uri_to_path("file:///%FF"), None);
    }
}
