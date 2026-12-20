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
use crate::shm::{BufRes, ShmGlobal};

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

/// 入れ子の surface ごとに、まだ親へ流していない buffer と damage を預かる。
#[derive(Default)]
struct Stash {
    buffer: Option<WlBuffer>,
    damage: Vec<Damage>,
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
        with_states(surface, |s| {
            let cell = s.data_map.get_or_insert(RefCell::<Stash>::default);
            let mut st = cell.borrow_mut();
            match buffer {
                Some(BufferAssignment::NewBuffer(b)) => {
                    // 親へ流す前に差し替えられた buffer は、ここで返す (Xwayland が使い回せるように)。
                    if let Some(old) = st.buffer.replace(b)
                        && Some(&old) != st.buffer.as_ref()
                        && old.is_alive()
                    {
                        old.release();
                    }
                }
                // null buffer (unmap) は X の unmap と同じ経路で扱う (popup の木の規則、§6.4 の 1)。
                Some(BufferAssignment::Removed) => {
                    if let Some(old) = st.buffer.take()
                        && old.is_alive()
                    {
                        old.release();
                    }
                }
                None => {}
            }
            st.damage.extend(damage);
        });
        self.relay_surface(surface, cbs);
    }
}

impl Shell {
    /// 入れ子の surface の中身を、対応する親の surface へ流す。親側がまだ無い / configure 前なら預かったまま。
    pub(crate) fn relay_surface(
        &mut self,
        surface: &WlSurface,
        cbs: Vec<smithay::reexports::wayland_server::protocol::wl_callback::WlCallback>,
    ) {
        let Some(win) = self
            .wins
            .iter_mut()
            .find(|w| &w.nested == surface && w.configured)
        else {
            self.defer_frames(cbs);
            return;
        };
        let (buffer, damage) = with_states(surface, |s| {
            let cell = s.data_map.get_or_insert(RefCell::<Stash>::default);
            let mut st = cell.borrow_mut();
            (st.buffer.take(), std::mem::take(&mut st.damage))
        });
        let ps = win.parent_surface().clone();
        let full = !win.has_content;
        if let Some(b) = &buffer {
            let Some(data) = b.data::<BufRes>() else {
                warn!("自前の wl_shm / dmabuf 以外の buffer");
                self.defer_frames(cbs);
                return;
            };
            ps.attach(Some(&data.parent), 0, 0);
            win.has_content = true;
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
            ps.frame(&self.p.qh, crate::parent::FrameData(cbs));
        }
        ps.commit();
        if full && buffer.is_some() {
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
        self.p.set_cursor(&image);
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
