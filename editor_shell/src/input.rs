//! 親の pointer / keyboard の event を入れ子の seat へ写す。座標は親の surface の局所座標をそのまま使う
//! (Xwayland の client scale は 1、X の座標 = buffer の px。§6.5)。

use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState};
use smithay::input::keyboard::{FilterResult, Keycode};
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
                s.pointer_target = s.target_of(&surface);
                if let Some(xid) = s.pointer_target.as_ref().map(|t| t.window_id())
                    && s.is_toplevel(xid)
                {
                    s.last_toplevel = Some(xid);
                }
                s.pointer_motion(surface_x, surface_y, 0);
            }
            E::Leave { .. } => {
                tracing::debug!("parent pointer leave");
                s.pointer_target = None;
                // 親へ受け渡した drag の間は focus を Handoff のまま保つ (外すと `DnDGrab` が offer を捨てて cancel になる)。
                if s.handoff.is_none() {
                    s.pointer_motion(0.0, 0.0, 0);
                    s.pointer_frame();
                }
            }
            E::Motion {
                time,
                surface_x,
                surface_y,
            } => s.pointer_motion(surface_x, surface_y, time),
            E::Button {
                serial,
                time,
                button,
                state,
            } => {
                tracing::debug!(button, ?state, "parent pointer button");
                s.p.button_serial = Some(serial);
                let state = match state {
                    WEnum::Value(wl_pointer::ButtonState::Pressed) => ButtonState::Pressed,
                    _ => ButtonState::Released,
                };
                s.held_button = (state == ButtonState::Pressed).then_some(button);
                if button == 0x110 {
                    s.link.send(crate::ShellEvent::EditorPointer {
                        down: state == ButtonState::Pressed,
                    });
                }
                let ptr = s.seat.get_pointer().expect("入れ子の pointer");
                let ev = ButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: InputTime::from_millis(time),
                    button,
                    state,
                };
                ptr.button(s, &ev);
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
            .find(|w| w.parent_surface() == surface)
            .map(|w| w.x11.clone())
    }

    fn pointer_motion(&mut self, x: f64, y: f64, time: u32) {
        let ptr = self.seat.get_pointer().expect("入れ子の pointer");
        let grabbed = ptr.is_grabbed();
        let focus = self.pointer_target.clone().map(|t| {
            // button を押したまま窓の外へ出た: drag なら親へ受け渡す先 (§8.1)。普通の click の grab は focus を動かさない。
            let size = t.geometry().size;
            let outside = x < 0.0 || y < 0.0 || x >= f64::from(size.w) || y >= f64::from(size.h);
            let focus = if grabbed && outside {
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

    fn pointer_frame(&mut self) {
        let ptr = self.seat.get_pointer().expect("入れ子の pointer");
        if let Some(frame) = self.axis.take() {
            ptr.axis(self, frame);
        }
        ptr.frame(self);
    }
}

pub(crate) struct KbData;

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
        let Some(kb) = s.seat.get_keyboard() else {
            return;
        };
        match event {
            E::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => match read_keymap(fd, size) {
                Ok(map) => {
                    if let Err(e) = kb.set_keymap_from_string(s, map) {
                        warn!(?e, "親の keymap を入れ子に写せない");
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
                if let Some(t) = &target {
                    // X の focus を移す (JUCE のメニューは X の FocusIn / FocusOut で開閉が決まる。§6.4)。
                    let _ = t.set_activated(true);
                    if s.is_toplevel(t.window_id()) {
                        s.last_toplevel = Some(t.window_id());
                    }
                }
                kb.set_focus(s, target, SERIAL_COUNTER.next_serial());
                s.flush_pending_selection();
            }
            E::Leave { .. } => {
                if let Some(t) = kb.current_focus() {
                    let _ = t.set_activated(false);
                }
                kb.set_focus(s, None, SERIAL_COUNTER.next_serial());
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
                // wl_keyboard の key は evdev の code。xkb の keycode は +8。
                let code = Keycode::new(key.saturating_add(8));
                kb.input::<(), _>(
                    s,
                    code,
                    state,
                    SERIAL_COUNTER.next_serial(),
                    InputTime::from_millis(time),
                    |_, _, _| FilterResult::Forward,
                );
            }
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
