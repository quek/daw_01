//! 入れ子の Display (Xwayland だけが繋ぐ server 側)。global は whitelist (§6.2)、commit を親へ写す (§6.1)。

use std::cell::RefCell;

use smithay::input::dnd::DndGrabHandler;
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_shm::WlShm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::Transform;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, Damage,
    SurfaceAttributes, with_states,
};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::pointer_constraints::PointerConstraintsHandler;
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::XwmId;
use smithay::xwayland::{X11Surface, XWaylandClientData};
use tracing::warn;

use crate::shell::Shell;
use crate::shm::{BufRes, ShmGlobal, attach_to_parent, hold, unhold};

smithay::delegate_dispatch2!(Shell);

/// 入れ子の global を作る (§6.2 の whitelist のうち P1 の分)。
pub(crate) fn create_globals(
    dh: &DisplayHandle,
) -> (
    CompositorState,
    XWaylandShellState,
    SeatState<Shell>,
    Seat<Shell>,
    Output,
) {
    let compositor = CompositorState::new::<Shell>(dh);
    let xwl_shell = XWaylandShellState::new::<Shell>(dh);
    dh.create_global::<Shell, WlShm, ShmGlobal>(1, ShmGlobal);
    let mut seat_state = SeatState::new();
    let mut seat = seat_state.new_wl_seat(dh, "seat0");
    seat.add_pointer();
    if let Err(e) = seat.add_keyboard(Default::default(), 200, 25) {
        warn!(%e, "入れ子の keyboard を作れない");
    }
    OutputManagerState::new_with_xdg_output::<Shell>(dh);
    // つまみの無限ドラッグ (カーソルを隠して warp) を Xwayland が lock + relative pointer で再現するために要る (constraints.rs)。
    smithay::wayland::pointer_constraints::PointerConstraintsState::new::<Shell>(dh);
    smithay::wayland::relative_pointer::RelativePointerManagerState::new::<Shell>(dh);
    let output = Output::new(
        "XWL-1".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "daw_01".into(),
            model: "editor_shell".into(),
            serial_number: String::new(),
        },
    );
    let mode = Mode {
        size: (1920, 1080).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(Scale::Integer(1)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    output.create_global::<Shell>(dh);
    (compositor, xwl_shell, seat_state, seat, output)
}

/// 入れ子の surface ごとに預かる中身。
#[derive(Default)]
struct Stash {
    /// 最新の buffer。次の commit まで手放さない ([`hold`]) — 静止した窓は新しい絵を出さないので、出し先が増えた
    /// ときや daw_gui が GPU を作り直したときは、これを出す。
    latest: Option<WlBuffer>,
    /// `latest` を親へまだ流していない。
    fresh: bool,
    damage: Vec<Damage>,
}

fn with_stash<R>(surface: &WlSurface, f: impl FnOnce(&mut Stash) -> R) -> R {
    with_states(surface, |s| f(&mut s.data_map.get_or_insert(RefCell::<Stash>::default).borrow_mut()))
}

/// 入れ子の surface の最新の buffer。
pub(crate) fn latest_buffer(surface: &WlSurface) -> Option<WlBuffer> {
    with_stash(surface, |st| st.latest.clone())
}

impl CompositorHandler for Shell {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // 入れ子に繋ぐのは Xwayland だけ (socket を listen しない)。
        &client
            .get_data::<XWaylandClientData>()
            .expect("Xwayland 以外の client")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        let (buffer, damage, cbs) = with_states(surface, |s| {
            let mut attrs = s.cached_state.get::<SurfaceAttributes>();
            let cur = attrs.current();
            (
                cur.buffer.take(),
                std::mem::take(&mut cur.damage),
                std::mem::take(&mut cur.frame_callbacks),
            )
        });
        if self.panel_cursor_commit(surface, &buffer) {
            self.defer_frames(cbs);
            return;
        }
        if self.p.is_cursor_surface(surface) {
            let b = match &buffer {
                Some(BufferAssignment::NewBuffer(b)) => Some(b.clone()),
                _ => None,
            };
            if let Err(cbs) = self.p.relay_cursor_commit(surface, b.as_ref(), cbs) {
                self.defer_frames(cbs);
            }
            return;
        }
        let old = with_stash(surface, |st| {
            st.damage.extend(damage);
            match buffer {
                Some(BufferAssignment::NewBuffer(b)) => {
                    if b.data::<BufRes>().is_none() {
                        warn!("自前の wl_shm / dmabuf 以外の buffer");
                        return None;
                    }
                    hold(&b);
                    st.fresh = true;
                    st.latest.replace(b)
                }
                // null buffer (unmap) は X の unmap と同じ経路で扱う (popup の木の規則、§6.4 の 1)。
                Some(BufferAssignment::Removed) => {
                    st.fresh = false;
                    st.latest.take()
                }
                None => None,
            }
        });
        if let Some(old) = old {
            unhold(&old);
        }
        self.relay_surface(surface, cbs);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        if let Some(old) = with_stash(surface, |st| st.latest.take()) {
            unhold(&old);
        }
    }
}

impl Shell {
    /// 入れ子の surface の中身を、出し先 (親の surface・本体) へ流す。親側がまだ無い / configure 前なら預かったまま。
    pub(crate) fn relay_surface(
        &mut self,
        surface: &WlSurface,
        cbs: Vec<smithay::reexports::wayland_server::protocol::wl_callback::WlCallback>,
    ) {
        let Some(i) = self.wins.iter().position(|w| &w.nested == surface && w.configured) else {
            self.defer_frames(cbs);
            return;
        };
        let win = &mut self.wins[i];
        // 出し直した窓 (`has_content` がまだ無い) には、新しくなくても最新の絵を出す。
        let full = !win.has_content;
        let (buffer, damage) = with_stash(surface, |st| {
            let fresh = std::mem::take(&mut st.fresh);
            (st.latest.clone().filter(|_| fresh || full), std::mem::take(&mut st.damage))
        });
        win.has_content |= buffer.is_some();
        let mapped = full && buffer.is_some();
        let parent = win.parent_surface().cloned();
        let panel = win.panel;
        if panel && buffer.is_some() {
            self.lend_latest(i);
        }
        let Some(ps) = parent else {
            if panel {
                self.wait_drawn(i, cbs);
            } else {
                self.defer_frames(cbs);
            }
            if mapped {
                self.retry_pending_popups();
            }
            return;
        };
        if let Some(b) = &buffer {
            attach_to_parent(b, &ps);
        }
        if full || damage.is_empty() {
            ps.damage_buffer(0, 0, i32::MAX, i32::MAX);
        } else {
            for d in damage {
                match d {
                    Damage::Buffer(r) => ps.damage_buffer(r.loc.x, r.loc.y, r.size.w, r.size.h),
                    Damage::Surface(r) => ps.damage(r.loc.x, r.loc.y, r.size.w, r.size.h),
                }
            }
        }
        if !cbs.is_empty() {
            ps.frame(&self.p.qh, crate::parent::FrameData::Window(self.wins[i].xid));
            self.wins[i].frames.extend(cbs);
        }
        ps.commit();
        if mapped {
            self.retry_pending_popups();
        }
    }

    /// 親の窓が configure されたとき、預かっている中身を流す。
    pub(crate) fn flush_win(&mut self, xid: u32) {
        let Some(surface) = self
            .wins
            .iter()
            .find(|w| w.xid == xid)
            .map(|w| w.nested.clone())
        else {
            return;
        };
        self.relay_surface(&surface, Vec::new());
    }
}

impl XWaylandShellHandler for Shell {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwl_shell
    }

    fn surface_associated(&mut self, _xwm: XwmId, _wl_surface: WlSurface, window: X11Surface) {
        self.try_show(&window);
    }
}

impl SeatHandler for Shell {
    type KeyboardFocus = X11Surface;
    type PointerFocus = crate::focus::PtrFocus;
    type TouchFocus = X11Surface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        if self.pointer_source == crate::input::InputSource::Panel {
            self.panel_cursor_image(image);
        } else {
            let cbs = self.p.set_cursor(&image);
            self.defer_frames(cbs);
        }
    }
}

impl PointerConstraintsHandler for Shell {
    fn new_constraint(
        &mut self,
        surface: &WlSurface,
        pointer: &smithay::input::pointer::PointerHandle<Self>,
    ) {
        self.constraint_added(surface, pointer);
    }

    fn remove_constraint(
        &mut self,
        surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
        why: smithay::wayland::pointer_constraints::ConstraintRemove,
    ) {
        self.constraint_removed(surface, &why);
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
        location: smithay::utils::Point<f64, smithay::utils::Logical>,
    ) {
        self.constraint_hint(surface, location);
    }
}

impl DndGrabHandler for Shell {}

impl OutputHandler for Shell {}

impl Shell {
    /// 親の最初の output の大きさを、入れ子の output (= :N の X の screen) に写す。
    pub(crate) fn sync_output_from_parent(&mut self) {
        let Some((w, h, refresh)) = self.p.first_output_mode() else {
            return;
        };
        let mode = Mode {
            size: (w, h).into(),
            refresh,
        };
        self.output
            .change_current_state(Some(mode), None, None, None);
        self.output.set_preferred(mode);
    }

    /// :N の screen の大きさ (エディタの X 窓をこの中央に置く。§6.5)。
    pub(crate) fn screen_size(&self) -> (i32, i32) {
        self.output
            .current_mode()
            .map(|m| (m.size.w, m.size.h))
            .unwrap_or((1920, 1080))
    }
}
