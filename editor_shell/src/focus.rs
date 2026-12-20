//! 入れ子の seat の pointer focus (docs/plan_wayland_native.md §8.1)。普段は X 窓 ([`X11Surface`]) だが、X のプラグインが
//! drag を始めて (XdndSelection)、pointer が入れ子のどの窓の外へも出たら [`PtrFocus::Handoff`] にする。smithay の
//! `DnDGrab` はそれを drop の受け手として `DndFocus::enter` を呼ぶので、そこで親 (session の compositor) の drag を
//! 始めて受け渡す (`dnd.rs` の `ParentHandoff`)。
//!
//! button が押されていないときや、drag ではない普通の implicit grab の間は Handoff を渡しても何も起きない
//! (click の grab は focus を元の窓に固定する)。

use std::borrow::Cow;
use std::sync::Arc;

use smithay::backend::input::InputTime;
use smithay::input::Seat;
use smithay::input::dnd::{DndFocus, OfferData, Source};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
    GestureSwipeUpdateEvent, MotionEvent, PointerTarget, RelativeMotionEvent,
};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Serial};
use smithay::wayland::seat::WaylandFocus;
use smithay::xwayland::X11Surface;
use smithay::xwayland::xwm::XwmOfferData;

use crate::shell::Shell;

// X11Surface (約 430 byte) は seat が 1 つだけ持つ値で、箱にすると smithay の trait を全部手で包み直すことになる。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PtrFocus {
    X(X11Surface),
    /// 入れ子の窓の外 (= 親の drag へ受け渡す先)。
    Handoff,
}

impl IsAlive for PtrFocus {
    fn alive(&self) -> bool {
        match self {
            PtrFocus::X(x) => x.alive(),
            PtrFocus::Handoff => true,
        }
    }
}

impl WaylandFocus for PtrFocus {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            PtrFocus::X(x) => WaylandFocus::wl_surface(x),
            PtrFocus::Handoff => None,
        }
    }
}

macro_rules! delegate_x {
    ($( fn $name:ident(&self, seat: &Seat<Shell>, data: &mut Shell $(, $arg:ident: $ty:ty)* ); )*) => {
        $(
            fn $name(&self, seat: &Seat<Shell>, data: &mut Shell $(, $arg: $ty)*) {
                if let PtrFocus::X(x) = self {
                    PointerTarget::$name(x, seat, data $(, $arg)*);
                }
            }
        )*
    };
}

impl PointerTarget<Shell> for PtrFocus {
    delegate_x! {
        fn enter(&self, seat: &Seat<Shell>, data: &mut Shell, event: &MotionEvent);
        fn motion(&self, seat: &Seat<Shell>, data: &mut Shell, event: &MotionEvent);
        fn relative_motion(&self, seat: &Seat<Shell>, data: &mut Shell, event: &RelativeMotionEvent);
        fn button(&self, seat: &Seat<Shell>, data: &mut Shell, event: &ButtonEvent);
        fn axis(&self, seat: &Seat<Shell>, data: &mut Shell, frame: AxisFrame);
        fn frame(&self, seat: &Seat<Shell>, data: &mut Shell);
        fn gesture_swipe_begin(&self, seat: &Seat<Shell>, data: &mut Shell, event: &GestureSwipeBeginEvent);
        fn gesture_swipe_update(&self, seat: &Seat<Shell>, data: &mut Shell, event: &GestureSwipeUpdateEvent);
        fn gesture_swipe_end(&self, seat: &Seat<Shell>, data: &mut Shell, event: &GestureSwipeEndEvent);
        fn gesture_pinch_begin(&self, seat: &Seat<Shell>, data: &mut Shell, event: &GesturePinchBeginEvent);
        fn gesture_pinch_update(&self, seat: &Seat<Shell>, data: &mut Shell, event: &GesturePinchUpdateEvent);
        fn gesture_pinch_end(&self, seat: &Seat<Shell>, data: &mut Shell, event: &GesturePinchEndEvent);
        fn gesture_hold_begin(&self, seat: &Seat<Shell>, data: &mut Shell, event: &GestureHoldBeginEvent);
        fn gesture_hold_end(&self, seat: &Seat<Shell>, data: &mut Shell, event: &GestureHoldEndEvent);
        fn leave(&self, seat: &Seat<Shell>, data: &mut Shell, serial: Serial, time: InputTime);
    }
}

/// [`PtrFocus`] の offer: X 窓なら XWM のもの、Handoff なら親の drag の状態 (`dnd.rs`)。
#[derive(Debug)]
pub(crate) enum PtrOffer<S: Source> {
    X(XwmOfferData<S>),
    Handoff(crate::dnd::HandoffOffer),
}

impl<S: Source> OfferData for PtrOffer<S> {
    fn disable(&self) {
        match self {
            PtrOffer::X(o) => o.disable(),
            PtrOffer::Handoff(o) => o.disable(),
        }
    }

    fn drop(&self) {
        match self {
            PtrOffer::X(o) => OfferData::drop(o),
            PtrOffer::Handoff(o) => o.drop(),
        }
    }

    fn validated(&self) -> bool {
        match self {
            PtrOffer::X(o) => o.validated(),
            PtrOffer::Handoff(o) => o.validated(),
        }
    }
}

impl DndFocus<Shell> for PtrFocus {
    type OfferData<S>
        = PtrOffer<S>
    where
        S: Source;

    fn enter<S: Source>(
        &self,
        data: &mut Shell,
        dh: &DisplayHandle,
        source: Arc<S>,
        seat: &Seat<Shell>,
        location: Point<f64, Logical>,
        serial: &Serial,
    ) -> Option<PtrOffer<S>> {
        match self {
            PtrFocus::X(x) => {
                DndFocus::enter(x, data, dh, source, seat, location, serial).map(PtrOffer::X)
            }
            PtrFocus::Handoff => data.handoff_enter(source).map(PtrOffer::Handoff),
        }
    }

    fn motion<S: Source>(
        &self,
        data: &mut Shell,
        offer: Option<&mut PtrOffer<S>>,
        seat: &Seat<Shell>,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        if let (PtrFocus::X(x), Some(PtrOffer::X(o))) = (self, offer) {
            DndFocus::motion(x, data, Some(o), seat, location, time);
        } else if let PtrFocus::X(x) = self {
            DndFocus::<Shell>::motion::<S>(x, data, None, seat, location, time);
        }
    }

    fn leave<S: Source>(
        &self,
        data: &mut Shell,
        offer: Option<&mut PtrOffer<S>>,
        seat: &Seat<Shell>,
    ) {
        match (self, offer) {
            (PtrFocus::X(x), Some(PtrOffer::X(o))) => DndFocus::leave(x, data, Some(o), seat),
            (PtrFocus::X(x), _) => DndFocus::<Shell>::leave::<S>(x, data, None, seat),
            (PtrFocus::Handoff, _) => {}
        }
    }

    fn drop<S: Source>(
        &self,
        data: &mut Shell,
        offer: Option<&mut PtrOffer<S>>,
        seat: &Seat<Shell>,
    ) {
        match (self, offer) {
            (PtrFocus::X(x), Some(PtrOffer::X(o))) => DndFocus::drop(x, data, Some(o), seat),
            (PtrFocus::X(x), _) => DndFocus::<Shell>::drop::<S>(x, data, None, seat),
            (PtrFocus::Handoff, _) => {}
        }
    }
}
