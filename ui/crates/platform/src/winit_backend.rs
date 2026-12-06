//! winit を `WindowBackend` / イベント駆動に橋渡しするバックエンド。

use std::sync::Arc;
use std::time::Instant;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition as WinitPhysPos, PhysicalSize as WinitPhysSize};
use winit::event::{ElementState as WinitElemState, Ime as WinitIme, MouseButton as WinitMouseBtn, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey as WinitPhysKey};
use winit::window::{CursorIcon as WinitCursor, Window, WindowAttributes, WindowId};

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
    inner: Arc<Window>,
}

impl WinitWindow {
    pub fn new(window: Arc<Window>) -> Self {
        Self { inner: window }
    }

    /// 内部の winit `Window` への参照。consumer (例: daw_01 の独自イベントループ)
    /// が title / redraw / minimize / window_state 保存など winit を直接触る必要が
    /// あるときに使う。
    pub fn inner(&self) -> &Arc<Window> {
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
        let s: WinitPhysSize<u32> = self.inner.inner_size();
        PhysicalSize { width: s.width, height: s.height }
    }

    fn scale_factor(&self) -> f64 {
        self.inner.scale_factor()
    }

    fn request_redraw(&self) {
        self.inner.request_redraw();
    }

    fn set_cursor(&self, cursor: CursorIcon) {
        // E2 (r.md #8): `Hidden` は winit では cursor 形状でなく visibility の別 API。
        // それ以外は visible に戻してから形状を設定する。
        if cursor == CursorIcon::Hidden {
            self.inner.set_cursor_visible(false);
        } else {
            self.inner.set_cursor_visible(true);
            self.inner.set_cursor(map_cursor(cursor));
        }
    }

    fn set_cursor_position(&self, x: f32, y: f32) {
        use winit::dpi::PhysicalPosition as WinitPos;
        // best-effort: 未対応プラットフォームでは Err になるが致命的でないので握りつぶす。
        let _ = self
            .inner
            .set_cursor_position(WinitPos::new(f64::from(x), f64::from(y)));
    }

    fn set_ime_allowed(&self, allowed: bool) {
        self.inner.set_ime_allowed(allowed);
    }

    fn set_ime_cursor_area(&self, x: f64, y: f64, w: f64, h: f64) {
        use winit::dpi::PhysicalPosition as WinitPos;
        use winit::dpi::PhysicalSize as WinitSize;
        // 物理ピクセルで指定 (winit が IME に渡してくれる)。
        self.inner.set_ime_cursor_area(
            WinitPos::new(x, y),
            WinitSize::new(w.max(1.0), h.max(1.0)),
        );
    }

    fn set_text_input_document(&self, doc: Option<&TextDocument>) {
        #[cfg(target_os = "windows")]
        {
            let hwnd = tsf_hwnd(&self.inner);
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

    let mut runner = WinitRunner::<H, F> {
        attrs: Some(window_attrs),
        factory: Some(factory),
        host: None,
        window: None,
        last_tick: Instant::now(),
    };
    event_loop.run_app(&mut runner)
}

struct WinitRunner<H: AppHost, F: FnOnce(WinitWindow) -> H> {
    attrs: Option<WindowAttributes>,
    factory: Option<F>,
    host: Option<H>,
    window: Option<WinitWindow>,
    last_tick: Instant,
}

/// OS が持つ実カーソル位置 (client 座標) を `PointerMoved` として流し込む。
/// winit が座標を持たないイベント (file drop) の直前に呼ぶ。取得できない
/// プラットフォームでは no-op (= 従来どおり直近の cur_pos が使われる)。
fn sync_pointer_from_os<H: AppHost>(window: Option<&WinitWindow>, host: &mut H) {
    if let Some(w) = window
        && let Some(pos) = query_cursor_pos_in_window(&w.inner)
    {
        host.on_event(AppEvent::PointerMoved(pos));
    }
}

impl<H: AppHost, F: FnOnce(WinitWindow) -> H> ApplicationHandler for WinitRunner<H, F> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = self.attrs.take().expect("WindowAttributes 既に消費");
        let window = event_loop.create_window(attrs).expect("create_window 失敗");
        let win = WinitWindow::new(Arc::new(window));
        let factory = self.factory.take().expect("factory 既に消費");
        let host = factory(win.clone());
        self.window = Some(win);
        self.host = Some(host);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(host) = self.host.as_mut() else { return };

        match event {
            WindowEvent::CloseRequested => {
                host.on_event(AppEvent::CloseRequested);
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                host.on_event(AppEvent::Resized(PhysicalSize { width: size.width, height: size.height }));
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                host.on_event(AppEvent::ScaleFactorChanged(scale_factor));
            }
            WindowEvent::CursorMoved { position, .. } => {
                let WinitPhysPos { x, y } = position;
                host.on_event(AppEvent::PointerMoved(PhysicalPosition { x, y }));
            }
            WindowEvent::CursorEntered { .. } => host.on_event(AppEvent::PointerEntered),
            WindowEvent::CursorLeft { .. } => host.on_event(AppEvent::PointerLeft),
            WindowEvent::MouseInput { state, button, .. } => {
                // Windows 対策: フォーカス取得を伴うクリック (例: Alt-Tab で戻った直後)
                // では `WM_MOUSEMOVE` が発火せず `CursorMoved` が来ないため、OS に
                // カーソル位置を問い合わせて synthetic `PointerMoved` を先に流す。
                // これがないとクリック位置が不明 (`cur_pos = None`) のまま widget に
                // 流れて、ボタン等の hit-test が空振りする。
                if let Some(window) = self.window.as_ref()
                    && let Some(pos) = query_cursor_pos_in_window(&window.inner)
                {
                    host.on_event(AppEvent::PointerMoved(pos));
                }
                host.on_event(AppEvent::PointerInput {
                    button: map_button(button),
                    state: map_state(state),
                });
            }
            WindowEvent::MouseWheel { delta, .. } => host.on_event(AppEvent::Scroll(map_scroll(delta))),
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
                // Enabled / Disabled は set_ime_allowed の応答でしかなく、ライブラリでは
                // 状態遷移を別途管理しているのでここで利用者に通知する必要はない。
                WinitIme::Enabled | WinitIme::Disabled => {}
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
            // M8 Phase 32: OS file drag&drop。winit が file を 1 つずつ通知する。
            // **winit の file drop 系イベントは座標を持たない**ので、`InputAccumulator` は
            // 直近の cur_pos で代用する。ところが Windows のドラッグ中は OLE の
            // ドラッグループがマウスを握るため `CursorMoved` が一切来ず、cur_pos は
            // ドラッグ開始前の古い値 (窓に一度もカーソルが入っていなければ `None`) の
            // まま。そのまま使うと drop 位置が実際の投下点と無関係になり、位置で
            // 受け口を決めるアプリ (`take_file_drop_in_rect`) では drop が黙って
            // 捨てられる。ここで OS に実カーソル位置を問い合わせて先に同期する。
            WindowEvent::HoveredFile(path) => {
                sync_pointer_from_os(self.window.as_ref(), host);
                host.on_event(AppEvent::FileHovered(path));
            }
            WindowEvent::HoveredFileCancelled => {
                host.on_event(AppEvent::FileHoverCancelled);
            }
            WindowEvent::DroppedFile(path) => {
                sync_pointer_from_os(self.window.as_ref(), host);
                host.on_event(AppEvent::FileDropped(path));
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        // 連続描画が必要ならここで request_redraw する設計だが、
        // M1 では event-driven 再描画 (RedrawRequested) のみで十分。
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
        // に畳んで区別不能だった)。 winit 0.30 の MouseButton は Other(u16) が
        // catch-all なのでこの match は exhaustive。
        WinitMouseBtn::Back => MouseButton::Back,
        WinitMouseBtn::Forward => MouseButton::Forward,
        WinitMouseBtn::Other(n) => MouseButton::Other(n),
    }
}

/// winit の修飾キー状態を中立 `Modifiers` に変換 ([`map_button`] と同じ用途)。
pub fn map_modifiers(mods: &winit::event::Modifiers) -> Modifiers {
    let st = mods.state();
    Modifiers { ctrl: st.control_key(), shift: st.shift_key(), alt: st.alt_key(), logo: st.super_key() }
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
pub fn map_scroll(delta: MouseScrollDelta) -> ScrollDelta {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => ScrollDelta::Lines { x, y },
        MouseScrollDelta::PixelDelta(p) => ScrollDelta::Pixels { x: p.x, y: p.y },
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
pub fn query_cursor_pos_in_window(window: &Window) -> Option<PhysicalPosition> {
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
pub fn query_cursor_pos_in_window(_window: &Window) -> Option<PhysicalPosition> {
    None
}

/// winit `Window` から TSF 用の `windows` crate `HWND` を取り出す (Windows のみ)。
#[cfg(target_os = "windows")]
fn tsf_hwnd(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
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
        CursorIcon::Default | CursorIcon::Hidden => WinitCursor::Default,
        CursorIcon::Pointer => WinitCursor::Pointer,
        CursorIcon::Text => WinitCursor::Text,
        CursorIcon::Crosshair => WinitCursor::Crosshair,
        CursorIcon::EwResize => WinitCursor::EwResize,
        CursorIcon::NsResize => WinitCursor::NsResize,
        CursorIcon::Move => WinitCursor::Move,
    }
}
