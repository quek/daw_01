//! D&D の橋渡し (docs/plan_wayland_native.md §8.1)。
//!
//! **親 → 入れ子の X 窓** (外部アプリ / daw_gui → エディタ): 親 (session の compositor) が toplevel / popup の surface に
//! `wl_data_device.enter` を送ってきたら、その offer を smithay の [`Source`] として包み ([`IncomingSource`])、入れ子の
//! X 窓に `DndFocus` を直に呼ぶ (enter / motion / leave / drop)。親が drag している間は入れ子に button が来ないので、
//! smithay の `DnDGrab` は使わない。X11Surface の `DndFocus` が XdndEnter / Position / Drop を送り、X の受け手が
//! `XConvertSelection` すると XWM が [`Source::send`] を呼ぶ → 親の offer の `receive` へ fd をそのまま渡す。
//!
//! finish の条件 (外すと親の compositor が致命的なエラーで接続 B ごと切る — smithay の `InvalidFinish` など):
//! offer の version ≥ 3、親の drop を受けた後、最後の accept が non-null、最後に受けた action が none 以外。
//! 条件を満たさなければ finish せずに destroy する (ドラッグ元には `cancelled` が届く)。
//!
//! **本体の中のエディタ**の上では、親の drag は daw_gui に届く。daw_gui がファイルの URI と位置を専用の口で送ってくるので
//! ([`Shell::panel_files_entered`])、同じ X 窓への受け渡しに、親の offer の代わりにその URI を載せる。
//!
//! **穴**: smithay の XWM は X の `XdndStatus` の accept bit を [`Source::accepted`] へ流さない
//! (`xwm/dnd.rs` の `handle_status`)。親へは enter の時点で accept を返し、それを変えない (エディタのどこの上でも accept の
//! カーソルが出る)。受け手が拒んだかは分からず、拒まれても上の条件を満たせば finish する。upstream に直しを出す (§14 P2)。

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use smithay::backend::input::InputTime;
use smithay::input::dnd::{DndAction, DndFocus, Source, SourceMetadata};
use smithay::utils::{IsAlive, Logical, Point, SERIAL_COUNTER};
use smithay::xwayland::X11Surface;
use smithay::xwayland::xwm::XwmOfferData;
use smithay_client_toolkit::data_device_manager::WritePipe;
use smithay_client_toolkit::data_device_manager::data_device::{DataDeviceData, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{
    DataOfferHandler, DragOffer, receive_to_fd,
};
use smithay_client_toolkit::data_device_manager::data_source::{DataSourceHandler, DragSource};
use smithay_client_toolkit::reexports::client::protocol::wl_data_device::WlDataDevice;
use smithay_client_toolkit::reexports::client::protocol::wl_data_device_manager::DndAction as WlDndAction;
use smithay_client_toolkit::reexports::client::protocol::wl_data_offer::WlDataOffer;
use smithay_client_toolkit::reexports::client::protocol::wl_data_source::WlDataSource;
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle};
use tracing::{debug, trace};

use crate::shell::Shell;

/// 受け手 (X) に最初に勧める mime。file manager / daw_gui の drag はこれを持つ。
const URI_LIST: &str = "text/uri-list";

/// 親の offer の状態。親の event (Shell の handler) と smithay の XWM (Source の呼び出し) の両方が書く。
#[derive(Debug)]
struct OfferState {
    /// 親へ最後に返した accept の mime (None = reject)。
    accepted: Option<String>,
    /// 親から最後に受けた `wl_data_offer.action`。
    action: WlDndAction,
    /// 親の `wl_data_device.drop` を受けた。
    dropped: bool,
    /// finish / destroy を済ませた (以後は何もしない)。
    done: bool,
}

impl Default for OfferState {
    fn default() -> Self {
        Self {
            accepted: None,
            action: WlDndAction::empty(),
            dropped: false,
            done: false,
        }
    }
}

/// 中身の出どころ。
#[derive(Debug)]
enum Origin {
    /// 親の drag の offer。
    Parent(WlDataOffer),
    /// daw_gui が送ってきたファイル (`text/uri-list` の中身)。
    Panel(Arc<str>),
}

/// 外から来た drag を入れ子の X 窓に見せる [`Source`]。
#[derive(Debug)]
pub(crate) struct IncomingSource {
    origin: Origin,
    metadata: SourceMetadata,
    st: Mutex<OfferState>,
}

impl IncomingSource {
    fn state(&self) -> std::sync::MutexGuard<'_, OfferState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// finish せずに destroy する (ドラッグ元には `cancelled`)。
    fn abandon(&self, why: &str) {
        let mut st = self.state();
        if !st.done {
            debug!(why, "incoming drag ended without finish");
            st.done = true;
            if let Origin::Parent(offer) = &self.origin {
                offer.destroy();
            }
        }
    }
}

impl IsAlive for IncomingSource {
    fn alive(&self) -> bool {
        !self.state().done
    }
}

impl Source for IncomingSource {
    fn metadata(&self) -> Option<SourceMetadata> {
        Some(self.metadata.clone())
    }

    fn choose_action(&self, action: DndAction) {
        // 親へは enter で返した actions を保つ (X の受け手の action は compositor の選択に混ぜない)。
        trace!(?action, "X target chose action");
    }

    fn send(&self, mime_type: &str, fd: std::os::fd::OwnedFd) {
        if self.state().done {
            return;
        }
        debug!(mime_type, "X target requested the data of an incoming drag");
        match &self.origin {
            Origin::Parent(offer) => receive_to_fd(offer, mime_type.to_string(), fd),
            Origin::Panel(list) => crate::selection::write_text(list.clone(), fd),
        }
    }

    fn drop_performed(&self) {
        trace!("XdndDrop sent to the X target");
    }

    fn cancel(&self) {
        self.abandon("cancelled by the X side");
    }

    fn finished(&self) {
        let mut st = self.state();
        if st.done {
            return;
        }
        st.done = true;
        let Origin::Parent(offer) = &self.origin else { return };
        let ok = offer.version() >= 3
            && st.dropped
            && st.accepted.is_some()
            && !st.action.is_empty();
        debug!(ok, version = offer.version(), dropped = st.dropped, accepted = ?st.accepted, action = ?st.action, "X target finished the drop");
        if ok {
            offer.finish();
        }
        offer.destroy();
    }
}

/// 外からの drag が入れ子の X 窓の上にある間の状態。
pub(crate) struct IncomingDrag {
    target: X11Surface,
    source: Arc<IncomingSource>,
    /// X の受け手が XDND を話さないときは None (親へは reject を返してある)。
    offer: Option<XwmOfferData<IncomingSource>>,
}

fn drag_offer(data_device: &WlDataDevice) -> Option<DragOffer> {
    data_device.data::<DataDeviceData>()?.drag_offer()
}

impl Shell {
    fn location(x: f64, y: f64) -> Point<f64, Logical> {
        // 親の surface の論理座標 = X の px (HiDPI の比は P6)。
        (x, y).into()
    }

    /// 親の drag が入れ子の X 窓に入った。
    fn incoming_enter(&mut self, offer: DragOffer, surface: &WlSurface, loc: Point<f64, Logical>) {
        let Some(target) = self.target_of(surface) else {
            offer.accept_mime_type(offer.serial, None);
            return;
        };
        let mimes = offer.with_mime_types(<[String]>::to_vec);
        let mime = mimes
            .iter()
            .find(|m| *m == URI_LIST)
            .or(mimes.first())
            .cloned();
        let actions = [DndAction::Copy, DndAction::Move];
        let (source, taken) = self.enter_x_window(target, Origin::Parent(offer.inner().clone()), mimes, &actions, loc);
        let accepted = mime.filter(|_| taken);
        offer.accept_mime_type(offer.serial, accepted.clone());
        let actions = if accepted.is_some() {
            WlDndAction::Copy | WlDndAction::Move
        } else {
            WlDndAction::empty()
        };
        offer.set_actions(
            actions,
            if accepted.is_some() {
                WlDndAction::Copy
            } else {
                WlDndAction::empty()
            },
        );
        source.state().accepted = accepted;
    }

    /// `target` に drag を入れる。戻り値の `bool` = 受け手が XDND を話す。
    fn enter_x_window(
        &mut self,
        target: X11Surface,
        origin: Origin,
        mime_types: Vec<String>,
        actions: &[DndAction],
        loc: Point<f64, Logical>,
    ) -> (Arc<IncomingSource>, bool) {
        let metadata = SourceMetadata { mime_types, dnd_actions: actions.iter().copied().collect() };
        let source = Arc::new(IncomingSource { origin, metadata, st: Mutex::default() });
        let (dh, seat, serial) = (self.dh.clone(), self.seat.clone(), SERIAL_COUNTER.next_serial());
        let offer = DndFocus::enter(&target, self, &dh, source.clone(), &seat, loc, &serial);
        let taken = offer.is_some();
        debug!(xid = target.window_id(), taken, "a drag entered an X window");
        self.incoming = Some(IncomingDrag { target, source: source.clone(), offer });
        (source, taken)
    }

    /// 前の drag の残りを捨てる。
    fn discard_incoming(&mut self) {
        // daw_gui から来た drag は別の口なので、その leave より先に親の enter が来る。X の受け手に出たと知らせる。
        if self.carries_panel_files() {
            self.leave_incoming();
            return;
        }
        if let Some(old) = self.incoming.take()
            && !old.source.state().dropped
        {
            old.source.abandon("superseded by a new enter");
        }
    }

    fn move_incoming(&mut self, loc: Point<f64, Logical>) {
        self.incoming_with(|s, d| {
            let seat = s.seat.clone();
            DndFocus::motion(&d.target, s, d.offer.as_mut(), &seat, loc, InputTime::now());
        });
    }

    fn leave_incoming(&mut self) {
        let Some(mut d) = self.incoming.take() else {
            return;
        };
        if d.source.state().dropped {
            // drop の後の leave は終わりの合図ではない (受け手の finish を待つ)。
            return;
        }
        let seat = self.seat.clone();
        DndFocus::leave(&d.target, self, d.offer.as_mut(), &seat);
        d.source.state().done = true; // 親の offer は、親が destroy する (drop の前の leave)。
    }

    fn drop_incoming(&mut self) {
        self.incoming_with(|s, d| {
            if std::mem::replace(&mut d.source.state().dropped, true) {
                return;
            }
            if d.offer.is_none() {
                d.source
                    .abandon("dropped on an X window that does not speak XDND");
                return;
            }
            debug!(xid = d.target.window_id(), "a drag was dropped on an X window");
            let seat = s.seat.clone();
            DndFocus::drop(&d.target, s, d.offer.as_mut(), &seat);
        });
    }

    /// daw_gui が持っているファイルの drag が、本体の中に出している `target` に入った。
    pub(crate) fn panel_files_entered(&mut self, target: X11Surface, (x, y): (f64, f64), uris: &[String]) {
        self.leave_incoming();
        // RFC 2483: 1 行に 1 つ、行末は CRLF。
        let list: String = uris.iter().flat_map(|u| [u.as_str(), "\r\n"]).collect();
        let origin = Origin::Panel(list.into());
        self.enter_x_window(target, origin, vec![URI_LIST.into()], &[DndAction::Copy], Shell::location(x, y));
    }

    pub(crate) fn panel_files_moved(&mut self, (x, y): (f64, f64)) {
        if self.carries_panel_files() {
            self.move_incoming(Shell::location(x, y));
        }
    }

    pub(crate) fn panel_files_left(&mut self) {
        if self.carries_panel_files() {
            self.leave_incoming();
        }
    }

    pub(crate) fn panel_files_dropped(&mut self) {
        if self.carries_panel_files() {
            self.drop_incoming();
        }
    }

    /// いまの drag が、daw_gui から来たものか (親から来たものには触らない)。
    fn carries_panel_files(&self) -> bool {
        self.incoming.as_ref().is_some_and(|d| matches!(d.source.origin, Origin::Panel(_)))
    }

    fn incoming_with(&mut self, f: impl FnOnce(&mut Shell, &mut IncomingDrag)) {
        if let Some(mut d) = self.incoming.take() {
            f(self, &mut d);
            if self.incoming.is_none() {
                self.incoming = Some(d);
            }
        }
    }
}

impl DataDeviceHandler for Shell {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        dd: &WlDataDevice,
        x: f64,
        y: f64,
        surface: &WlSurface,
    ) {
        self.discard_incoming();
        if let Some(offer) = drag_offer(dd) {
            self.incoming_enter(offer, surface, Shell::location(x, y));
        }
    }

    // 以下、daw_gui から来た drag には触らない (別の窓から本体の中のエディタへ移ると、親の leave の方が後に来うる)。
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        if !self.carries_panel_files() {
            self.leave_incoming();
        }
    }

    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64) {
        // popup の境界は親でも別の surface なので (leave / enter が来る)、motion の間は同じ X 窓のまま。
        if !self.carries_panel_files() {
            self.move_incoming(Shell::location(x, y));
        }
    }

    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, dd: &WlDataDevice) {
        self.parent_selection_changed(dd);
    }

    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        if !self.carries_panel_files() {
            self.drop_incoming();
        }
    }
}

impl DataOfferHandler for Shell {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: WlDndAction,
    ) {
    }

    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        offer: &mut DragOffer,
        action: WlDndAction,
    ) {
        if let Some(d) = &self.incoming
            && matches!(&d.source.origin, Origin::Parent(o) if o == offer.inner())
        {
            trace!(?action, "parent compositor selected action");
            d.source.state().action = action;
        }
    }
}

// ---- X → 親 (エディタ → daw_gui / 外部アプリ。§8.1 の ParentHandoff) ----

/// 親へ受け渡した drag の状態 (`Shell::handoff`)。
pub(crate) struct Handoff {
    drag: DragSource,
    /// X の source (XWM の `XwmDndSource`)。親の source の event をここへ流す。
    src: Arc<dyn Source>,
    validated: Arc<AtomicBool>,
}

/// [`crate::focus::PtrFocus::Handoff`] の offer。smithay の `DnDGrab` は release で `validated()` を見て、
/// false なら source を cancel する。親の drag の結末 (drop された / cancel された) をここへ写す。
#[derive(Debug)]
pub(crate) struct HandoffOffer {
    validated: Arc<AtomicBool>,
}

impl HandoffOffer {
    pub(crate) fn disable(&self) {}
    pub(crate) fn drop(&self) {}
    pub(crate) fn validated(&self) -> bool {
        self.validated.load(Ordering::Acquire)
    }
}

impl Shell {
    /// X の drag の pointer が入れ子の窓の外へ出た: 親の compositor に drag を始めさせ、X の source を親の
    /// `wl_data_source` として見せる。押している button の serial が要る (親の pointer の enter / button の後だけ)。
    pub(crate) fn handoff_enter<S: Source>(&mut self, source: Arc<S>) -> Option<HandoffOffer> {
        if self.handoff.is_some() {
            return None;
        }
        let manager = self.p.data_devices.as_ref()?;
        let device = self.p.data_device.as_ref()?;
        let serial = self.p.button_serial?;
        let origin = self
            .pointer_target
            .as_ref()
            .and_then(|t| self.wins.iter().find(|w| w.x11 == *t))?
            .parent_surface()?
            .clone();
        let metadata = source.metadata()?;
        if metadata.mime_types.is_empty() {
            return None;
        }
        let drag = manager.create_drag_and_drop_source(
            &self.p.qh,
            metadata.mime_types.iter().map(String::as_str),
            WlDndAction::Copy | WlDndAction::Move,
        );
        // XWM の proxy は `choose_action` が None のあいだ XdndStatus で「受けない」と返し、X の source は release で XdndDrop
        // ではなく XdndLeave を送る。drag を渡した後は X の grab に motion が届かず XdndStatus は最初の 1 回だけなので、
        // 先に Copy を選んでおく (親の target の選択は `action` で上書きする)。
        source.choose_action(DndAction::Copy);
        drag.start_drag(device, &origin, None, serial);
        debug!(mimes = ?metadata.mime_types, "X drag handed off to the parent compositor");
        let validated = Arc::new(AtomicBool::new(false));
        self.handoff = Some(Handoff {
            drag,
            src: source,
            validated: validated.clone(),
        });
        Some(HandoffOffer { validated })
    }

    /// 親の drag は button の release を入れ子へ流さない (親の compositor が持っていく) ので、結末が来たら
    /// 入れ子の pointer に release を合成して `DnDGrab` を終わらせる。X の client はこれで XdndDrop を送る。
    fn release_nested_button(&mut self) {
        let (Some(button), Some(ptr)) = (self.held_button.take(), self.seat.get_pointer()) else {
            return;
        };
        let ev = smithay::input::pointer::ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
            button,
            state: smithay::backend::input::ButtonState::Released,
        };
        ptr.button(self, &ev);
        ptr.frame(self);
        // 親が drag を持っていったので、本物の release は plugin_host に届かない。押下の状態を戻す。
        self.link
            .send(crate::ShellEvent::EditorPointer { down: false, window: None });
    }

    fn handoff_for(&self, source: &WlDataSource) -> Option<&Handoff> {
        self.handoff.as_ref().filter(|h| h.drag.inner() == source)
    }
}

impl DataSourceHandler for Shell {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        mime: String,
        pipe: WritePipe,
    ) {
        if self.is_selection_source(source) {
            self.selection_send_request(mime, OwnedFd::from(pipe));
            return;
        }
        if let Some(h) = self.handoff_for(source) {
            debug!(mime, "parent target requested the X drag data");
            h.src.send(&mime, OwnedFd::from(pipe));
        }
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self.selection_cancelled(source) {
            return;
        }
        if self.handoff_for(source).is_some() {
            debug!("parent drag cancelled");
            self.release_nested_button();
            self.handoff = None;
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if let Some(h) = self.handoff_for(source) {
            debug!("parent drag dropped");
            h.validated.store(true, Ordering::Release);
            self.release_nested_button();
        }
    }

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if let Some(h) = self.handoff_for(source) {
            debug!("parent target finished the drop");
            h.src.finished();
            self.handoff = None;
        }
    }

    fn action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        action: WlDndAction,
    ) {
        if let Some(h) = self.handoff_for(source) {
            h.src.choose_action(match action {
                a if a.contains(WlDndAction::Move) => DndAction::Move,
                a if a.contains(WlDndAction::Copy) => DndAction::Copy,
                _ => DndAction::None,
            });
        }
    }
}
