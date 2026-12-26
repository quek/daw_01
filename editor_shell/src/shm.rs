//! 自前の wl_shm (§6.1 の shm)。入れ子で受けた pool の fd を、そのまま親の `create_pool` に渡す。
//! smithay の ShmState は fd を外へ出さないので使わない。wl-shell は pool を mmap しない (読まないので、
//! 縮められた pool での SIGBUS の危険を持たない)。

use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use editor_wire::BufferKind;

use smithay::reexports::wayland_server::protocol::wl_buffer::{self, WlBuffer};
use smithay::reexports::wayland_server::protocol::wl_shm::{self, WlShm};
use smithay::reexports::wayland_server::protocol::wl_shm_pool::{self, WlShmPool};
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum};
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use smithay_client_toolkit::dispatch2::Dispatch2 as ClientDispatch2;
use smithay_client_toolkit::reexports::client::protocol::wl_buffer as c_wl_buffer;
use smithay_client_toolkit::reexports::client::protocol::wl_shm as c_wl_shm;
use smithay_client_toolkit::reexports::client::protocol::wl_shm_pool as c_wl_shm_pool;
use smithay_client_toolkit::reexports::client::protocol::wl_surface as c_wl_surface;
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};

use crate::mirror::Pixels;
use crate::shell::Shell;

/// 入れ子の wl_shm の global。
pub(crate) struct ShmGlobal;

impl GlobalDispatch2<WlShm, Shell> for ShmGlobal {
    fn bind(
        &self,
        _state: &mut Shell,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WlShm>,
        data_init: &mut DataInit<'_, Shell>,
    ) {
        let shm = data_init.init(resource, ShmRes);
        // 親が必ず持つ 2 つ (wl_shm の必須)。Xwayland はこれしか使わない。
        shm.format(wl_shm::Format::Argb8888);
        shm.format(wl_shm::Format::Xrgb8888);
    }
}

pub(crate) struct ShmRes;

impl Dispatch2<WlShm, Shell> for ShmRes {
    fn request(
        &self,
        state: &mut Shell,
        _client: &Client,
        resource: &WlShm,
        request: wl_shm::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Shell>,
    ) {
        match request {
            wl_shm::Request::CreatePool { id, fd, size } => {
                if size <= 0 {
                    resource.post_error(wl_shm::Error::InvalidStride, "pool size must be positive");
                    return;
                }
                let parent = state
                    .p
                    .shm
                    .create_pool(fd.as_fd(), size, &state.p.qh, ParentPool);
                data_init.init(id, PoolRes { parent, fd: Arc::new(fd) });
            }
            wl_shm::Request::Release => {}
            _ => {}
        }
    }
}

pub(crate) struct PoolRes {
    parent: c_wl_shm_pool::WlShmPool,
    /// 本体へ送る絵の出所 (`mirror.rs`)。
    fd: Arc<OwnedFd>,
}

impl Dispatch2<WlShmPool, Shell> for PoolRes {
    fn request(
        &self,
        state: &mut Shell,
        _client: &Client,
        resource: &WlShmPool,
        request: wl_shm_pool::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Shell>,
    ) {
        match request {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let Some(fmt) = client_format(format) else {
                    resource.post_error(wl_shm::Error::InvalidFormat, "unsupported format");
                    return;
                };
                if width <= 0 || height <= 0 || stride <= 0 || offset < 0 {
                    resource.post_error(wl_shm::Error::InvalidStride, "invalid buffer geometry");
                    return;
                }
                let nested = Arc::new(OnceLock::new());
                let parent = self.parent.create_buffer(
                    offset,
                    width,
                    height,
                    stride,
                    fmt,
                    &state.p.qh,
                    ParentBuf {
                        nested: nested.clone(),
                    },
                );
                let pixels = Pixels {
                    width: width.unsigned_abs(),
                    height: height.unsigned_abs(),
                    kind: BufferKind::Shm {
                        offset: offset.unsigned_abs(),
                        stride: stride.unsigned_abs(),
                        opaque: format == WEnum::Value(wl_shm::Format::Xrgb8888),
                    },
                    fds: vec![self.fd.clone()],
                };
                let buf = data_init.init(id, BufRes::new(parent, pixels));
                let _ = nested.set(buf);
            }
            wl_shm_pool::Request::Resize { size } => self.parent.resize(size),
            wl_shm_pool::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        &self,
        _state: &mut Shell,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _r: &WlShmPool,
    ) {
        // 親の pool を壊しても、そこから作った buffer は生き続ける (wl_shm_pool の規約)。
        self.parent.destroy();
    }
}

fn client_format(format: WEnum<wl_shm::Format>) -> Option<c_wl_shm::Format> {
    let raw: u32 = match format {
        WEnum::Value(f) => f.into(),
        WEnum::Unknown(v) => v,
    };
    c_wl_shm::Format::try_from(raw).ok()
}

/// 入れ子の wl_buffer。対応する親の wl_buffer を持つ。
///
/// 使っている者 (wl-shell が最新として持つ分・親の compositor・daw_gui への貸し出し) を数え、全員が手放したときに 1 回だけ
/// `release` を返す ([`hold`] / [`unhold`])。
pub(crate) struct BufRes {
    pub parent: c_wl_buffer::WlBuffer,
    /// daw_gui との間の名前。
    pub id: u64,
    pub pixels: Pixels,
    users: AtomicU32,
    /// 親の compositor に渡していて、まだ release が来ていない。
    in_parent: AtomicBool,
}

impl BufRes {
    pub(crate) fn new(parent: c_wl_buffer::WlBuffer, pixels: Pixels) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            parent,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            pixels,
            users: AtomicU32::new(0),
            in_parent: AtomicBool::new(false),
        }
    }
}

pub(crate) fn hold(b: &WlBuffer) {
    if let Some(d) = b.data::<BufRes>() {
        d.users.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn unhold(b: &WlBuffer) {
    if let Some(d) = b.data::<BufRes>()
        && d.users.fetch_sub(1, Ordering::Relaxed) == 1
        && b.is_alive()
    {
        b.release();
    }
}

/// 親の surface へ付ける (親の release が来るまで、親も使っている者に数える)。
pub(crate) fn attach_to_parent(b: &WlBuffer, surface: &c_wl_surface::WlSurface) {
    if let Some(d) = b.data::<BufRes>() {
        if !d.in_parent.swap(true, Ordering::Relaxed) {
            hold(b);
        }
        surface.attach(Some(&d.parent), 0, 0);
    }
}

impl Dispatch2<WlBuffer, Shell> for BufRes {
    fn request(
        &self,
        _state: &mut Shell,
        _client: &Client,
        _resource: &WlBuffer,
        _request: wl_buffer::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Shell>,
    ) {
        // Destroy が唯一の request。親の buffer を壊すのは `destroyed` (resource が消えた後に必ず来る) で行う。
    }

    fn destroyed(
        &self,
        state: &mut Shell,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _r: &WlBuffer,
    ) {
        state.gui.buffer_gone(self.id);
        self.parent.destroy();
    }
}

/// 親側の wl_shm (raw に bind する。format の event は使わない)。
pub(crate) struct ParentShm;

impl ClientDispatch2<c_wl_shm::WlShm, Shell> for ParentShm {
    fn event(
        &self,
        _: &mut Shell,
        _: &c_wl_shm::WlShm,
        _: c_wl_shm::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
    }
}

pub(crate) struct ParentPool;

impl ClientDispatch2<c_wl_shm_pool::WlShmPool, Shell> for ParentPool {
    fn event(
        &self,
        _: &mut Shell,
        _: &c_wl_shm_pool::WlShmPool,
        _: c_wl_shm_pool::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
    }
}

/// 親の wl_buffer。release が来たら、親は使い終わった。
pub(crate) struct ParentBuf {
    nested: Arc<OnceLock<WlBuffer>>,
}

impl ParentBuf {
    pub(crate) fn new(nested: Arc<OnceLock<WlBuffer>>) -> Self {
        Self { nested }
    }
}

impl ClientDispatch2<c_wl_buffer::WlBuffer, Shell> for ParentBuf {
    fn event(
        &self,
        _: &mut Shell,
        _: &c_wl_buffer::WlBuffer,
        event: c_wl_buffer::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
        if let c_wl_buffer::Event::Release = event
            && let Some(b) = self.nested.get()
            && b.data::<BufRes>().is_some_and(|d| d.in_parent.swap(false, Ordering::Relaxed))
        {
            unhold(b);
        }
    }
}
