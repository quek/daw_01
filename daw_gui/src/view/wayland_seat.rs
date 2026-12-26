//! winit が渡さない入力を、自分で受ける (本体の中のエディタ用)。
//!
//! - マウスの動きの量を、加速を掛けた後と前の両方で (つまみの無限ドラッグ)。winit は加速を掛ける前しか渡さない
//!   (`DeviceEvent::PointerMotion`)。それで X のカーソルを動かすと、手元のカーソルや別の窓のエディタと速さが違ってしまう。
//! - NumLock・CapsLock と配列の状態。キー番号だけを渡すと、テンキーの数字が矢印や End になる。
//!
//! `wayland_activation` と同じく、winit の `wl_display` の上に自分専用の
//! EventQueue を張る。socket を読むのは winit で、ここの queue に溜まった分は [`GuestSeat::dispatch`] が処理する。

use std::collections::VecDeque;

use raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
use wayland_protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_v1::{self, ZwpRelativePointerV1};

/// 溜まった動き (窓の論理 px)。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Motion {
    pub delta: (f64, f64),
    pub unaccel: (f64, f64),
}

impl Motion {
    pub fn add(&mut self, other: Self) {
        self.delta = (self.delta.0 + other.delta.0, self.delta.1 + other.delta.1);
        self.unaccel = (self.unaccel.0 + other.unaccel.0, self.unaccel.1 + other.unaccel.1);
    }
}

/// キーボードのロックの mask と、配列の番号 (compositor の keymap での値)。
pub type Locks = (u32, u32);

struct Seat {
    manager: Option<ZwpRelativePointerManagerV1>,
    keyboard: Option<WlKeyboard>,
    locks: Option<Locks>,
    pointer: Option<(WlPointer, Option<ZwpRelativePointerV1>)>,
    /// まだ渡していない動き。ボタンが変わるたびに区切る (最後の要素が、いま足している分)。
    motions: VecDeque<Motion>,
    /// 最後に focus を得たときに、もう押されていたキー (evdev の番号)。
    entered: Vec<u32>,
}

impl Seat {
    fn release_keyboard(&mut self) {
        if let Some(keyboard) = self.keyboard.take()
            && keyboard.version() >= wl_keyboard::REQ_RELEASE_SINCE
        {
            keyboard.release();
        }
    }

    fn release_pointer(&mut self) {
        if let Some((pointer, relative)) = self.pointer.take() {
            if let Some(relative) = relative {
                relative.destroy();
            }
            if pointer.version() >= wl_pointer::REQ_RELEASE_SINCE {
                pointer.release();
            }
        }
    }
}

pub struct GuestSeat {
    queue: EventQueue<Seat>,
    seat: Seat,
    /// winit の接続を生かしておく (上の 2 つより後に落ちるよう、最後に置く)。
    _window: daw_ui_platform::WinitWindow,
}

impl GuestSeat {
    /// Wayland でないか、繋げなければ `None`。
    pub fn attach(window: &daw_ui_platform::WinitWindow) -> Option<Self> {
        let RawDisplayHandle::Wayland(d) = window.display_handle().ok()?.as_raw() else { return None };
        match Self::new(d.display.as_ptr(), window.clone()) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::warn!(%e, "入力を自分で受けられない: 本体の中のエディタで、つまみの無限ドラッグとテンキーが使えない");
                None
            }
        }
    }

    /// `display` は `window` のもの。
    fn new(display: *mut std::ffi::c_void, window: daw_ui_platform::WinitWindow) -> Result<Self, String> {
        // SAFETY: winit の窓は `wl_display` の持ち主を参照していて、返す値はその窓を最後まで持つ。
        let (conn, globals, queue) = unsafe { super::wayland_activation::connect::<Seat>(display) }?;
        let qh = queue.handle();
        let manager = globals.bind(&qh, 1..=1, ());
        if let Err(e) = &manager {
            tracing::warn!(%e, "zwp_relative_pointer_manager_v1 が無い: 本体の中のエディタで、つまみの無限ドラッグが使えない");
        }
        let manager = manager.ok();
        // pointer と keyboard は capabilities が来てから作る。
        let _: WlSeat = globals.bind(&qh, 1..=5, ()).map_err(|e| format!("wl_seat: {e}"))?;
        conn.flush().map_err(|e| format!("flush: {e}"))?;
        let seat = Seat { manager, keyboard: None, locks: None, pointer: None, motions: VecDeque::new(), entered: Vec::new() };
        Ok(Self { queue, seat, _window: window })
    }

    /// 届いている event を処理する。使わないときも、溜めないよう毎回呼ぶ。
    pub fn dispatch(&mut self) {
        if let Err(e) = self.queue.dispatch_pending(&mut self.seat) {
            tracing::debug!(%e, "自分で受ける入力の event を処理できない");
        }
        let _ = self.queue.flush();
    }

    /// 次にボタンが変わるまでの動き。
    pub fn motion_before_button(&mut self) -> Motion {
        self.seat.motions.pop_front().unwrap_or_default()
    }

    /// 残りの動き全部。
    pub fn motion(&mut self) -> Motion {
        let mut all = Motion::default();
        self.seat.motions.drain(..).for_each(|m| all.add(m));
        all
    }

    /// 最後に focus を得たときに、もう押されていたキー。
    pub fn entered(&self) -> &[u32] {
        &self.seat.entered
    }

    /// ロックの状態 (まだ知らされていなければ `None`)。
    pub fn locks(&self) -> Option<Locks> {
        self.seat.locks
    }
}

impl Drop for GuestSeat {
    fn drop(&mut self) {
        self.seat.release_pointer();
        self.seat.release_keyboard();
        if let Some(manager) = &self.seat.manager {
            manager.destroy();
        }
        let _ = self.queue.flush();
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Seat {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpRelativePointerManagerV1, ()> for Seat {
    fn event(
        _: &mut Self,
        _: &ZwpRelativePointerManagerV1,
        _: <ZwpRelativePointerManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for Seat {
    fn event(seat: &mut Self, proxy: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event else { return };
        if !caps.contains(wl_seat::Capability::Pointer) {
            seat.release_pointer();
        } else if seat.pointer.is_none() {
            let pointer = proxy.get_pointer(qh, ());
            let relative = seat.manager.as_ref().map(|m| m.get_relative_pointer(&pointer, qh, ()));
            seat.pointer = Some((pointer, relative));
        }
        if !caps.contains(wl_seat::Capability::Keyboard) {
            seat.release_keyboard();
        } else if seat.keyboard.is_none() {
            seat.keyboard = Some(proxy.get_keyboard(qh, ()));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Seat {
    fn event(seat: &mut Self, _: &WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Modifiers { mods_locked, group, .. } => seat.locks = Some((mods_locked, group)),
            wl_keyboard::Event::Enter { keys, .. } => {
                seat.entered = keys.as_chunks::<4>().0.iter().map(|k| u32::from_ne_bytes(*k)).collect();
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for Seat {
    fn event(seat: &mut Self, _: &WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button { .. } = event {
            if seat.motions.is_empty() {
                seat.motions.push_back(Motion::default());
            }
            seat.motions.push_back(Motion::default());
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for Seat {
    fn event(
        seat: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, dx_unaccel, dy_unaccel, .. } = event {
            let moved = Motion { delta: (dx, dy), unaccel: (dx_unaccel, dy_unaccel) };
            match seat.motions.back_mut() {
                Some(m) => m.add(moved),
                None => seat.motions.push_back(moved),
            }
        }
    }
}
