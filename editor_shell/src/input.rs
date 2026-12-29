//! 親の pointer / keyboard の event を入れ子の seat へ写す。座標は親の surface の局所座標をそのまま使う
//! (Xwayland の client scale は 1、X の座標 = buffer の px。§6.5)。

use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState};
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode, Keysym};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::utils::SERIAL_COUNTER;
use smithay::xwayland::X11Surface;
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::reexports::client::protocol::{wl_keyboard, wl_pointer, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle, WEnum};
use tracing::warn;

use crate::focus::PtrFocus;
use crate::shell::Shell;

/// keymap の上限 (byte)。xkb の keymap は大きくても数百 KiB。
const KEYMAP_MAX: u64 = 4 << 20;

/// 入れ子の seat へ入力を渡しているのがどちらか。seat は 1 つなので、片方が離れたときに、もう片方の focus を外さない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum InputSource {
    /// エディタの自分の窓 (session の compositor から直接届く)。
    #[default]
    Window,
    /// 本体の中のエディタ (daw_gui が送ってくる。`mirror.rs`)。
    Panel,
}

pub(crate) struct PtrData;

impl Dispatch2<wl_pointer::WlPointer, Shell> for PtrData {
    fn event(
        &self,
        s: &mut Shell,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
        use wl_pointer::Event as E;
        match event {
            E::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                tracing::debug!(serial, surface_x, surface_y, "parent pointer enter");
                s.p.enter_serial = Some(serial);
                let target = s.target_of(&surface);
                s.p.pointer_on.clone_from(&target);
                s.pointer_enter(InputSource::Window, target);
                s.pointer_motion(surface_x, surface_y, 0);
            }
            E::Leave { .. } => {
                tracing::debug!("parent pointer leave");
                s.p.pointer_on = None;
                s.pointer_leave(InputSource::Window);
            }
            E::Motion {
                time,
                surface_x,
                surface_y,
            } => {
                s.pointer_is_on_window();
                s.pointer_motion(surface_x, surface_y, time);
            }
            E::Button {
                serial,
                time,
                button,
                state,
            } => {
                tracing::debug!(button, ?state, "parent pointer button");
                s.p.button_serial = Some(serial);
                s.pointer_is_on_window();
                let state = match state {
                    WEnum::Value(wl_pointer::ButtonState::Pressed) => ButtonState::Pressed,
                    _ => ButtonState::Released,
                };
                s.pointer_button(button, state, time);
            }
            E::Axis { time, axis, value } => {
                let frame = s
                    .axis
                    .take()
                    .unwrap_or_else(|| AxisFrame::new(InputTime::from_millis(time)));
                s.axis = Some(frame.value(map_axis(axis), value));
            }
            E::AxisSource { axis_source } => {
                let src = match axis_source {
                    WEnum::Value(wl_pointer::AxisSource::Finger) => AxisSource::Finger,
                    WEnum::Value(wl_pointer::AxisSource::Continuous) => AxisSource::Continuous,
                    WEnum::Value(wl_pointer::AxisSource::WheelTilt) => AxisSource::WheelTilt,
                    _ => AxisSource::Wheel,
                };
                let frame = s
                    .axis
                    .take()
                    .unwrap_or_else(|| AxisFrame::new(InputTime::from_millis(0)));
                s.axis = Some(frame.source(src));
            }
            E::AxisStop { time, axis } => {
                let frame = s
                    .axis
                    .take()
                    .unwrap_or_else(|| AxisFrame::new(InputTime::from_millis(time)));
                s.axis = Some(frame.stop(map_axis(axis)));
            }
            E::AxisValue120 { axis, value120 } => {
                let frame = s
                    .axis
                    .take()
                    .unwrap_or_else(|| AxisFrame::new(InputTime::from_millis(0)));
                s.axis = Some(frame.v120(map_axis(axis), value120));
            }
            E::Frame => s.pointer_frame(),
            _ => {}
        }
    }
}

fn map_axis(axis: WEnum<wl_pointer::Axis>) -> Axis {
    match axis {
        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Axis::Horizontal,
        _ => Axis::Vertical,
    }
}

impl Shell {
    /// 親の surface に対応する X 窓。
    pub(crate) fn target_of(&self, surface: &wl_surface::WlSurface) -> Option<X11Surface> {
        self.wins
            .iter()
            .find(|w| w.parent_surface() == Some(surface))
            .map(|w| w.x11.clone())
    }

    /// pointer が `source` の `target` に乗った。
    pub(crate) fn pointer_enter(&mut self, source: InputSource, target: Option<X11Surface>) {
        if source != InputSource::Panel {
            // 本体の中のエディタで押していた分。離したことは、自分の窓に入った後で届く。
            self.release_panel_buttons();
        }
        self.pointer_source = source;
        self.pointer_target = target;
        let Some(x11) = self.pointer_target.clone() else { return };
        if self.is_toplevel(x11.window_id()) {
            self.last_toplevel = Some(x11.window_id());
        }
        // Xwayland は、pointer の下の X 窓を X の重なり順で選ぶ。エディタはどれも screen の中央に重なっているので、
        // 上げないと別のエディタに届く。
        if let Some(Err(e)) = self.xwm.as_mut().map(|wm| wm.raise_window(&x11)) {
            warn!(%e, "X 窓を上げられない");
        }
    }

    /// 自分の窓の上で動いた。窓に入った後に、本体の中のエディタの分が遅れて届いていたら、取り戻す。
    fn pointer_is_on_window(&mut self) {
        if self.pointer_source != InputSource::Window
            && let Some(target) = self.p.pointer_on.clone()
        {
            self.pointer_enter(InputSource::Window, Some(target));
        }
    }

    /// pointer が `source` のどの窓からも離れた。
    pub(crate) fn pointer_leave(&mut self, source: InputSource) {
        if self.pointer_source != source {
            return;
        }
        self.pointer_target = None;
        // 親へ受け渡した drag の間は focus を Handoff のまま保つ (外すと `DnDGrab` が offer を捨てて cancel になる)。
        if self.handoff.is_none() {
            self.pointer_motion(0.0, 0.0, 0);
            self.pointer_frame();
        }
    }

    pub(crate) fn pointer_button(&mut self, button: u32, state: ButtonState, time: u32) {
        self.held_button = (state == ButtonState::Pressed).then_some(button);
        if state == ButtonState::Pressed {
            self.note_press(button);
        }
        if button == editor_wire::BTN_LEFT {
            let window = self.pointer_target.as_ref().map(|t| t.window_id());
            self.link.send(crate::ShellEvent::EditorPointer { down: state == ButtonState::Pressed, window });
        }
        let ptr = self.seat.get_pointer().expect("入れ子の pointer");
        let ev = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(time),
            button,
            state,
        };
        ptr.button(self, &ev);
    }

    pub(crate) fn pointer_motion(&mut self, x: f64, y: f64, time: u32) {
        let ptr = self.seat.get_pointer().expect("入れ子の pointer");
        let grabbed = ptr.is_grabbed();
        let focus = self.pointer_target.clone().map(|t| {
            // button を押したまま窓の外へ出た: drag なら親へ受け渡す先 (§8.1)。普通の click の grab は focus を動かさない。
            let size = t.geometry().size;
            let outside = x < 0.0 || y < 0.0 || x >= f64::from(size.w) || y >= f64::from(size.h);
            // 本体の中からの受け渡しは無い (親の drag を始める serial が無い)。
            let focus = if grabbed && outside && self.pointer_source == InputSource::Window {
                PtrFocus::Handoff
            } else {
                PtrFocus::X(t)
            };
            (focus, (0.0, 0.0).into())
        });
        let ev = MotionEvent {
            location: (x, y).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(time),
        };
        ptr.motion(self, focus, &ev);
    }

    pub(crate) fn pointer_frame(&mut self) {
        let ptr = self.seat.get_pointer().expect("入れ子の pointer");
        if let Some(frame) = self.axis.take() {
            ptr.axis(self, frame);
        }
        ptr.frame(self);
    }
}

pub(crate) struct KbData;

/// 入れ子の seat だけのキーの記録を変える (X の窓に focus が無い間に呼ぶので、どの窓にも届かない)。
fn set_key_state(s: &mut Shell, kb: &KeyboardHandle<Shell>, code: Keycode, state: KeyState) {
    let serial = SERIAL_COUNTER.next_serial();
    kb.input::<(), _>(s, code, state, serial, InputTime::from_millis(0), |_, _, _| FilterResult::Forward);
}

impl Shell {
    /// 親の focus が離れた (親の leave / focus のある窓を下ろした)。以後のキーの release はこちらへ来ないので、全部
    /// 離したことにする。押されたままと覚えていると、次に focus が来たときにそのキーの押下が「もう押されている」として
    /// 捨てられ、Ctrl などは押していないのに効き続ける。
    pub(crate) fn drop_key_focus(&mut self) {
        let Some(kb) = self.seat.get_keyboard() else { return };
        if let Some(t) = kb.current_focus() {
            let _ = t.set_activated(false);
        }
        kb.set_focus(self, None, SERIAL_COUNTER.next_serial());
        for code in kb.pressed_keys() {
            set_key_state(self, &kb, code, KeyState::Released);
        }
    }

    /// `source` の `target` が keyboard focus を受けた。`held` は押されているキー (evdev の番号)。
    pub(crate) fn key_enter(&mut self, source: InputSource, target: Option<X11Surface>, held: &[u32]) {
        let Some(kb) = self.seat.get_keyboard() else { return };
        // 前の focus の leave が来なかったとき (壊れた surface への leave は compositor によって届かない) の保険。
        self.drop_key_focus();
        self.key_source = source;
        if let Some(t) = &target {
            // X の focus を移す (JUCE のメニューは X の FocusIn / FocusOut で開閉が決まる。§6.4)。
            let _ = t.set_activated(true);
            if self.is_toplevel(t.window_id()) {
                self.last_toplevel = Some(t.window_id());
            }
        }
        press_held_modifiers(self, &kb, held);
        kb.set_focus(self, target, SERIAL_COUNTER.next_serial());
    }

    /// 自分の窓にキーが届いた。窓が focus を受けた後に、本体の中のエディタの分が遅れて届いていたら、取り戻す。
    fn keyboard_is_on_window(&mut self) {
        if self.key_source != InputSource::Window
            && let Some(target) = self.p.keyboard_on.clone()
        {
            self.key_enter(InputSource::Window, Some(target), &[]);
        }
    }

    /// `source` が keyboard focus を失った。
    pub(crate) fn key_leave(&mut self, source: InputSource) {
        if self.key_source == source {
            self.drop_key_focus();
        }
    }

    /// ロックと配列を、親の compositor に合わせる。キーを受けていない間に変わった分 (起動前から点いている NumLock など) は、
    /// キーを流すだけでは入れ子へ伝わらない。
    pub(crate) fn key_locks(&mut self, locked: u32, group: u32) {
        self.key_locks = Some((locked, group));
        let Some(kb) = self.seat.get_keyboard() else { return };
        let now = kb.modifier_state().serialized;
        kb.with_xkb_state(self, |mut ctx| ctx.set_modifier_mask(now.depressed, now.latched, locked, group));
    }

    pub(crate) fn key(&mut self, code: u32, state: KeyState, time: u32) {
        let Some(kb) = self.seat.get_keyboard() else { return };
        // wl_keyboard の key は evdev の code。xkb の keycode は +8。
        let code = Keycode::new(code.saturating_add(8));
        let serial = SERIAL_COUNTER.next_serial();
        kb.input::<(), _>(self, code, state, serial, InputTime::from_millis(time), |_, _, _| FilterResult::Forward);
    }

    /// `xids` のどれかが keyboard focus を持っているか。
    pub(crate) fn key_focus_in(&self, xids: &[u32]) -> bool {
        let focus = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        focus.is_some_and(|t| xids.contains(&t.window_id()))
    }
}

/// 押している間だけ効く修飾キー (CapsLock や配列の切り替えのように、押し直すと状態が変わるものは含めない)。
fn is_held_modifier(sym: Keysym) -> bool {
    matches!(
        sym,
        Keysym::Shift_L | Keysym::Shift_R | Keysym::Control_L | Keysym::Control_R | Keysym::Alt_L | Keysym::Alt_R
            | Keysym::Meta_L | Keysym::Meta_R | Keysym::Super_L | Keysym::Super_R | Keysym::Hyper_L | Keysym::Hyper_R
            | Keysym::ISO_Level3_Shift | Keysym::ISO_Level5_Shift | Keysym::Mode_switch
    )
}

/// focus が来た時点で押されているキーのうち、修飾キーだけを引き継ぐ (Ctrl を押したまま移ってきて W、が効く)。
/// 他のキーは引き継がない — Xwayland はそれを新しい押下として X の窓へ流すので、Ctrl+W で閉じた次のエディタまで
/// 閉じる。
fn press_held_modifiers(s: &mut Shell, kb: &KeyboardHandle<Shell>, keys: &[u32]) {
    let held: Vec<Keycode> = keys.iter().map(|k| Keycode::new(k.saturating_add(8))).collect();
    let modifiers: Vec<Keycode> = kb.with_xkb_state(s, |ctx| {
        let Ok(xkb) = ctx.xkb().lock() else { return Vec::new() };
        let layout = xkb.active_layout();
        let is_modifier = |code: &Keycode| {
            xkb.raw_syms_for_key_in_layout(*code, layout).iter().any(|&sym| is_held_modifier(sym))
        };
        held.iter().copied().filter(is_modifier).collect()
    });
    for code in modifiers {
        set_key_state(s, kb, code, KeyState::Pressed);
    }
}

impl Dispatch2<wl_keyboard::WlKeyboard, Shell> for KbData {
    fn event(
        &self,
        s: &mut Shell,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
        use wl_keyboard::Event as E;
        match event {
            E::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => match read_keymap(fd, size) {
                Ok(map) => {
                    let Some(kb) = s.seat.get_keyboard() else { return };
                    if let Err(e) = kb.set_keymap_from_string(s, map) {
                        warn!(?e, "親の keymap を入れ子に写せない");
                    }
                    // keymap を替えると、状態は最初に戻る。
                    if let Some((locked, group)) = s.key_locks {
                        s.key_locks(locked, group);
                    }
                }
                Err(e) => warn!(%e, "親の keymap を読めない"),
            },
            E::Enter {
                serial,
                surface,
                keys,
            } => {
                tracing::trace!(?keys, "parent keyboard enter");
                s.p.kb_serial = Some(serial);
                let target = s.target_of(&surface);
                s.p.keyboard_on.clone_from(&target);
                let held: Vec<u32> = keys.as_chunks::<4>().0.iter().map(|k| u32::from_ne_bytes(*k)).collect();
                s.key_enter(InputSource::Window, target, &held);
                s.flush_pending_selection();
            }
            E::Leave { .. } => {
                s.p.keyboard_on = None;
                if s.key_source == InputSource::Window {
                    s.key_leave(InputSource::Window);
                    s.return_keys_to_panel();
                }
            }
            E::Key {
                serial,
                time,
                key,
                state,
            } => {
                s.p.kb_serial = Some(serial);
                tracing::trace!(key, ?state, "parent key");
                let state = match state {
                    WEnum::Value(wl_keyboard::KeyState::Pressed) => KeyState::Pressed,
                    _ => KeyState::Released,
                };
                s.keyboard_is_on_window();
                s.key(key, state, time);
            }
            E::Modifiers { mods_locked, group, .. } => s.key_locks(mods_locked, group),
            _ => {}
        }
    }
}

/// 先頭から pread で読む。wlroots は keyboard ごとに 1 つの fd を全 client へ何度も渡すので、file offset は共有
/// されている (read() だと 2 回目以降が空になり BadKeymap)。仕様も v7 から「受け手は MAP_PRIVATE で mmap」で、
/// offset に依存する読み方を禁じている。
fn read_keymap(fd: std::os::fd::OwnedFd, size: u32) -> std::io::Result<String> {
    use std::os::unix::fs::FileExt as _;
    let len = usize::try_from(u64::from(size).min(KEYMAP_MAX)).unwrap_or(usize::MAX);
    let mut buf = vec![0; len];
    std::fs::File::from(fd).read_exact_at(&mut buf, 0)?;
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}
