//! pointer-constraints と relative-pointer の素通し (§6.2)。
//!
//! 「つまみを掴んで無限にドラッグする」プラグイン (VCV Rack / JUCE の一部) は、カーソルを隠して X の `XWarpPointer` で
//! 位置を戻し続ける。Xwayland はこれを pointer-constraints の lock + relative-pointer で再現するので、入れ子にこの 2 つの
//! global が無いと warp が空振りして、つまみが動かない / 急に最大・最小へ飛ぶ。
//!
//! 流れ: Xwayland が入れ子の surface に lock を作る → 同じ窓の親の surface に lock を張る → 親の relative motion を入れ子へ
//! 写す。client が lock を壊したら親の lock も壊す。confine は入れ子の中だけで有効にする (親へは張らない)。
//! 入力元が本体の中のエディタなら、親へは張らず、daw_gui に固定を頼んで動きの量も daw_gui から受ける (`mirror.rs`)。

use smithay::input::pointer::{PointerHandle, RelativeMotionEvent as NestedRel};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::pointer_constraints::{ConstraintRemove, PointerConstraint, with_pointer_constraint};
use smithay_client_toolkit::reexports::client::protocol::{wl_pointer, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::ZwpConfinedPointerV1,
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    zwp_pointer_constraints_v1::Lifetime,
};
use smithay_client_toolkit::reexports::protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_v1::ZwpRelativePointerV1;
use smithay_client_toolkit::seat::pointer_constraints::PointerConstraintsHandler as ParentConstraints;
use smithay_client_toolkit::seat::relative_pointer::{RelativeMotionEvent, RelativePointerHandler};
use tracing::{debug, warn};

use crate::focus::PtrFocus;
use crate::input::InputSource;
use crate::shell::Shell;

/// 親に張っている lock (いまは 1 つだけ: 掴んでいるのは 1 つの窓)。
pub(crate) struct ParentLock {
    nested: WlSurface,
    lock: ZwpLockedPointerV1,
}

impl Shell {
    pub(crate) fn win_of_nested(&self, surface: &WlSurface) -> Option<&crate::popup::Win> {
        use smithay::reexports::wayland_server::Resource as _;
        self.wins
            .iter()
            .find(|w| w.x11.wl_surface().is_some_and(|s| s.id() == surface.id()))
    }

    /// Xwayland が入れ子の surface に constraint を作った。lock なら親の surface にも張る。
    pub(crate) fn constraint_added(&mut self, surface: &WlSurface, pointer: &PointerHandle<Shell>) {
        let is_lock = with_pointer_constraint(surface, pointer, |c| {
            c.map(|c| {
                c.activate();
                matches!(&*c, PointerConstraint::Locked(_))
            })
        });
        if is_lock != Some(true) {
            return;
        }
        if self.pointer_source == InputSource::Panel {
            self.panel_lock(surface);
            return;
        }
        let parent_surface = self.win_of_nested(surface).and_then(|w| w.parent_surface()).cloned();
        let (Some(parent_surface), Some(wl_pointer)) = (parent_surface, self.p.pointer.clone()) else {
            warn!("lock の宛先の窓 / 親の pointer が無い");
            return;
        };
        self.drop_parent_lock();
        match self.p.constraints.lock_pointer(
            &parent_surface,
            &wl_pointer,
            None,
            Lifetime::Persistent,
            &self.p.qh,
        ) {
            Ok(lock) => {
                debug!("親へ pointer lock を張った");
                self.p.lock = Some(ParentLock {
                    nested: surface.clone(),
                    lock,
                });
            }
            Err(e) => {
                warn!(%e, "親へ pointer lock を張れない (親が pointer-constraints を持たない)")
            }
        }
    }

    /// client が constraint を壊した。
    pub(crate) fn constraint_removed(&mut self, surface: &WlSurface, _why: &ConstraintRemove) {
        use smithay::reexports::wayland_server::Resource as _;
        self.panel_unlock(surface);
        if self
            .p
            .lock
            .as_ref()
            .is_some_and(|l| l.nested.id() == surface.id())
        {
            self.drop_parent_lock();
        }
    }

    /// 解除するときに client が出した位置の hint を親へ。
    pub(crate) fn constraint_hint(&mut self, surface: &WlSurface, location: Point<f64, Logical>) {
        use smithay::reexports::wayland_server::Resource as _;
        self.panel_warp(surface, location);
        if let Some(l) = self
            .p
            .lock
            .as_ref()
            .filter(|l| l.nested.id() == surface.id())
        {
            l.lock.set_cursor_position_hint(location.x, location.y);
            if let Some(s) = self.win_of_nested(surface).and_then(|w| w.parent_surface()) {
                s.commit();
            }
        }
    }

    fn drop_parent_lock(&mut self) {
        if let Some(l) = self.p.lock.take() {
            l.lock.destroy();
        }
    }

    pub(crate) fn pointer_relative(&mut self, delta: (f64, f64), unaccel: (f64, f64), utime: u64) {
        let Some(ptr) = self.seat.get_pointer() else { return };
        let focus = self.pointer_target.clone().map(|t| (PtrFocus::X(t), (0.0, 0.0).into()));
        let ev = NestedRel {
            delta: delta.into(),
            delta_unaccel: unaccel.into(),
            time: smithay::backend::input::InputTime::from_micros(utime),
        };
        ptr.relative_motion(self, focus, &ev);
        ptr.frame(self);
    }
}

/// 親の relative-pointer の proxy (保持するだけ)。
pub(crate) type RelativePtr = ZwpRelativePointerV1;

impl ParentConstraints for Shell {
    fn confined(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ZwpConfinedPointerV1,
        _: &wl_surface::WlSurface,
        _: &wl_pointer::WlPointer,
    ) {
    }
    fn unconfined(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ZwpConfinedPointerV1,
        _: &wl_surface::WlSurface,
        _: &wl_pointer::WlPointer,
    ) {
    }
    fn locked(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ZwpLockedPointerV1,
        _: &wl_surface::WlSurface,
        _: &wl_pointer::WlPointer,
    ) {
        debug!("親が pointer lock を有効にした");
    }
    fn unlocked(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ZwpLockedPointerV1,
        _: &wl_surface::WlSurface,
        _: &wl_pointer::WlPointer,
    ) {
        debug!("親が pointer lock を外した");
    }
}

impl RelativePointerHandler for Shell {
    fn relative_pointer_motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &ZwpRelativePointerV1,
        _: &wl_pointer::WlPointer,
        event: RelativeMotionEvent,
    ) {
        if self.pointer_source == InputSource::Window {
            self.pointer_relative(event.delta, event.delta_unaccel, event.utime);
        }
    }
}
