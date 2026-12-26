//! 自前の zwp_linux_dmabuf_v1 (§6.1 の dmabuf)。Xwayland の glamor (GL のプラグインの描画) が確保した dmabuf を、
//! そのまま親の `create_immed` へ渡す。Xwayland は v4 の feedback が無いと GBM を使わずソフト描画に落ちるので、
//! 親が返す feedback (main device・format table・tranche) をそのまま写す。
//!
//! 作るのは **親が v4 以上の dmabuf と feedback を持つときだけ** (無ければ global を出さない = 今まで通りの shm)。
//! 非 immed の `create` は使わない (Xwayland は `create_immed` だけ) ので `failed` を返す。per-surface feedback は
//! 既定と同じものを返す (scanout の tranche は出さない)。

use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex, OnceLock};

use editor_wire::{BufferKind, Plane};
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::{
    zwp_linux_buffer_params_v1 as s_params, zwp_linux_dmabuf_feedback_v1 as s_feedback,
    zwp_linux_dmabuf_v1 as s_dmabuf,
};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use smithay_client_toolkit::dispatch2::Dispatch2 as ClientDispatch2;
use smithay_client_toolkit::globals::GlobalData;
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1 as c_params, zwp_linux_dmabuf_feedback_v1 as c_feedback,
    zwp_linux_dmabuf_v1 as c_dmabuf,
};

use crate::mirror::Pixels;
use crate::shell::Shell;
use crate::shm::{BufRes, ParentBuf};

/// 1 枚の dmabuf に載せられる plane の上限 (`zwp_linux_buffer_params_v1` の plane は 0..=3)。
const MAX_PLANES: usize = 4;

#[derive(Default)]
struct Tranche {
    target_device: Vec<u8>,
    flags: u32,
    formats: Vec<u8>,
}

/// 親の feedback (全部届いたら `done`)。
#[derive(Default)]
struct Feedback {
    main_device: Vec<u8>,
    table: Option<(OwnedFd, u32)>,
    tranches: Vec<Tranche>,
    cur: Tranche,
    done: bool,
}

/// 入れ子へ出す feedback の絞り込みと、出した相手。
#[derive(Default)]
struct Offer {
    /// 本体の GPU が import できる modifier (`None` = まだ聞いていない = 絞らない)。
    allowed: Option<Vec<u64>>,
    /// 出した feedback (絞り込みが決まったら出し直す)。
    sinks: Vec<s_feedback::ZwpLinuxDmabufFeedbackV1>,
}

/// 親の dmabuf と、集めた feedback。
pub(crate) struct ParentDmabuf {
    proxy: c_dmabuf::ZwpLinuxDmabufV1,
    feedback: Arc<Mutex<Feedback>>,
    offer: Arc<Mutex<Offer>>,
    _fb: c_feedback::ZwpLinuxDmabufFeedbackV1,
}

impl ParentDmabuf {
    /// 親が v4 以上の dmabuf を持つなら bind して feedback を要求する (届くのは次の roundtrip)。
    pub(crate) fn bind(globals: &GlobalList, qh: &QueueHandle<Shell>) -> Option<Self> {
        let proxy: c_dmabuf::ZwpLinuxDmabufV1 = globals.bind(qh, 4..=4, GlobalData).ok()?;
        let feedback = Arc::new(Mutex::new(Feedback::default()));
        let fb = proxy.get_default_feedback(qh, FeedbackSink(feedback.clone()));
        Some(Self {
            proxy,
            feedback,
            offer: Arc::default(),
            _fb: fb,
        })
    }

    /// 入れ子へ出す feedback を、本体が import できる modifier だけに絞って出し直す。絞らないと Xwayland は GPU 固有の圧縮
    /// つきの modifier を選び、本体では (絵が出たとしても) Vulkan の規則に反する。
    pub(crate) fn restrict_modifiers(&self, modifiers: Vec<u64>) {
        let Ok(mut offer) = self.offer.lock() else { return };
        if offer.allowed.as_ref() == Some(&modifiers) {
            return;
        }
        tracing::info!(count = modifiers.len(), "dmabuf の modifier を本体の GPU に合わせる");
        offer.allowed = Some(modifiers);
        offer.sinks.retain(smithay::reexports::wayland_server::Resource::is_alive);
        for fb in &offer.sinks {
            send_feedback(fb, &self.feedback, offer.allowed.as_deref());
        }
    }

    /// feedback が揃っているか (roundtrip の後に呼ぶ)。
    pub(crate) fn ready(&self) -> bool {
        self.feedback
            .lock()
            .is_ok_and(|f| f.done && f.table.is_some() && !f.main_device.is_empty())
    }
}

/// 入れ子の global (`ready` のときだけ作る)。
pub(crate) fn create_global(dh: &DisplayHandle, parent: &ParentDmabuf) {
    dh.create_global::<Shell, s_dmabuf::ZwpLinuxDmabufV1, DmabufGlobal>(
        4,
        DmabufGlobal {
            feedback: parent.feedback.clone(),
            offer: parent.offer.clone(),
        },
    );
}

pub(crate) struct DmabufGlobal {
    feedback: Arc<Mutex<Feedback>>,
    offer: Arc<Mutex<Offer>>,
}

impl GlobalDispatch2<s_dmabuf::ZwpLinuxDmabufV1, Shell> for DmabufGlobal {
    fn bind(
        &self,
        _: &mut Shell,
        _: &DisplayHandle,
        _: &Client,
        resource: New<s_dmabuf::ZwpLinuxDmabufV1>,
        data_init: &mut DataInit<'_, Shell>,
    ) {
        // v4 では format / modifier の event は使わない (feedback が正本)。
        data_init.init(
            resource,
            DmabufRes {
                feedback: self.feedback.clone(),
                offer: self.offer.clone(),
            },
        );
    }
}

pub(crate) struct DmabufRes {
    feedback: Arc<Mutex<Feedback>>,
    offer: Arc<Mutex<Offer>>,
}

impl Dispatch2<s_dmabuf::ZwpLinuxDmabufV1, Shell> for DmabufRes {
    fn request(
        &self,
        state: &mut Shell,
        _: &Client,
        _: &s_dmabuf::ZwpLinuxDmabufV1,
        request: s_dmabuf::Request,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Shell>,
    ) {
        match request {
            s_dmabuf::Request::CreateParams { params_id } => {
                let Some(parent) = state.p.dmabuf.as_ref() else {
                    return;
                };
                let params = parent.proxy.create_params(&state.p.qh, ());
                data_init.init(
                    params_id,
                    ParamsRes {
                        parent: params,
                        used: Mutex::new(false),
                        planes: Mutex::default(),
                    },
                );
            }
            s_dmabuf::Request::GetDefaultFeedback { id }
            | s_dmabuf::Request::GetSurfaceFeedback { id, .. } => {
                let fb = data_init.init(id, FeedbackRes);
                if let Ok(mut offer) = self.offer.lock() {
                    send_feedback(&fb, &self.feedback, offer.allowed.as_deref());
                    // メニューを開くたびに来るので、消えた分は外す。
                    offer.sinks.retain(smithay::reexports::wayland_server::Resource::is_alive);
                    offer.sinks.push(fb);
                }
            }
            _ => {}
        }
    }
}

/// format の表 (1 行 16 byte: format u32・詰め物・modifier u64) の `indices` (native-endian の u16 の列) のうち、modifier が
/// `allowed` に入る行だけを残す。
fn filter_formats(table: &[u8], indices: &[u8], allowed: &[u64]) -> Vec<u8> {
    let keep = |i: &[u8; 2]| {
        let at = usize::from(u16::from_ne_bytes(*i)) * 16 + 8;
        table
            .get(at..at + 8)
            .and_then(|b| b.try_into().ok())
            .is_some_and(|b| allowed.contains(&u64::from_ne_bytes(b)))
    };
    indices.as_chunks::<2>().0.iter().filter(|i| keep(i)).flatten().copied().collect()
}

/// 親の format の表を読む (受け手と共有する fd なので、offset を動かさない pread)。
fn read_table(fd: &OwnedFd, size: u32) -> Option<Vec<u8>> {
    use std::os::unix::fs::FileExt as _;
    let mut table = vec![0u8; usize::try_from(size.min(1 << 20)).ok()?];
    std::fs::File::from(fd.try_clone().ok()?).read_exact_at(&mut table, 0).ok()?;
    Some(table)
}

fn send_feedback(fb: &s_feedback::ZwpLinuxDmabufFeedbackV1, src: &Arc<Mutex<Feedback>>, allowed: Option<&[u64]>) {
    let Ok(f) = src.lock() else { return };
    let Some((table, size)) = f.table.as_ref() else {
        return;
    };
    let filter = allowed.and_then(|a| Some((read_table(table, *size)?, a)));
    fb.main_device(f.main_device.clone());
    fb.format_table(table.as_fd(), *size);
    for t in &f.tranches {
        fb.tranche_target_device(t.target_device.clone());
        fb.tranche_formats(match &filter {
            Some((table, allowed)) => filter_formats(table, &t.formats, allowed),
            None => t.formats.clone(),
        });
        if let Ok(flags) = s_feedback::TrancheFlags::try_from(t.flags) {
            fb.tranche_flags(flags);
        }
        fb.tranche_done();
    }
    fb.done();
}

pub(crate) struct FeedbackRes;

impl Dispatch2<s_feedback::ZwpLinuxDmabufFeedbackV1, Shell> for FeedbackRes {
    fn request(
        &self,
        _: &mut Shell,
        _: &Client,
        _: &s_feedback::ZwpLinuxDmabufFeedbackV1,
        _: s_feedback::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Shell>,
    ) {
        // Destroy だけ。
    }
}

pub(crate) struct ParamsRes {
    parent: c_params::ZwpLinuxBufferParamsV1,
    /// create / create_immed を 1 度呼んだ (2 度目は protocol error)。
    used: Mutex<bool>,
    /// 本体へ送る絵の出所 (`mirror.rs`): plane の番号順に (fd, 配置, modifier)。
    planes: Mutex<std::collections::BTreeMap<u32, (OwnedFd, Plane, u64)>>,
}

impl Dispatch2<s_params::ZwpLinuxBufferParamsV1, Shell> for ParamsRes {
    fn request(
        &self,
        state: &mut Shell,
        _: &Client,
        resource: &s_params::ZwpLinuxBufferParamsV1,
        request: s_params::Request,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Shell>,
    ) {
        match request {
            s_params::Request::Add {
                fd,
                plane_idx,
                offset,
                stride,
                modifier_hi,
                modifier_lo,
            } => {
                if plane_idx as usize >= MAX_PLANES {
                    resource.post_error(s_params::Error::PlaneIdx, "plane index out of range");
                    return;
                }
                self.parent.add(
                    fd.as_fd(),
                    plane_idx,
                    offset,
                    stride,
                    modifier_hi,
                    modifier_lo,
                );
                let modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
                if let Ok(mut planes) = self.planes.lock() {
                    planes.insert(plane_idx, (fd, Plane { offset, stride }, modifier));
                }
            }
            s_params::Request::CreateImmed {
                buffer_id,
                width,
                height,
                format,
                flags,
            } => {
                if std::mem::replace(
                    &mut *self.used.lock().unwrap_or_else(|e| e.into_inner()),
                    true,
                ) {
                    resource.post_error(s_params::Error::AlreadyUsed, "params already used");
                    return;
                }
                if width <= 0 || height <= 0 {
                    resource.post_error(s_params::Error::InvalidDimensions, "invalid dimensions");
                    return;
                }
                let flags = c_params::Flags::from_bits_truncate(match flags {
                    smithay::reexports::wayland_server::WEnum::Value(v) => v.bits(),
                    smithay::reexports::wayland_server::WEnum::Unknown(v) => v,
                });
                let nested = Arc::new(OnceLock::new());
                let parent = self.parent.create_immed(
                    width,
                    height,
                    format,
                    flags,
                    &state.p.qh,
                    ParentBuf::new(nested.clone()),
                );
                let planes = self.planes.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
                let modifier = planes.values().next().map_or(0, |p| p.2);
                let (mut fds, mut layout) = (Vec::new(), Vec::new());
                for (fd, plane, _) in planes.into_values() {
                    fds.push(Arc::new(fd));
                    layout.push(plane);
                }
                let pixels = Pixels {
                    width: width.unsigned_abs(),
                    height: height.unsigned_abs(),
                    kind: BufferKind::Dmabuf { fourcc: format, modifier, planes: layout },
                    fds,
                };
                let buf: WlBuffer = data_init.init(buffer_id, BufRes::new(parent, pixels));
                let _ = nested.set(buf);
            }
            s_params::Request::Create { .. } => {
                // Xwayland は使わない。応答は `failed` だけ。
                *self.used.lock().unwrap_or_else(|e| e.into_inner()) = true;
                resource.failed();
            }
            _ => {}
        }
    }

    fn destroyed(
        &self,
        _: &mut Shell,
        _: smithay::reexports::wayland_server::backend::ClientId,
        _: &s_params::ZwpLinuxBufferParamsV1,
    ) {
        self.parent.destroy();
    }
}

// ---- 親側 -----------------------------------------------------------------------------------

/// 親の dmabuf 本体 (bind だけ。format / modifier の event は v4 では来ない)。
impl ClientDispatch2<c_dmabuf::ZwpLinuxDmabufV1, Shell> for GlobalData {
    fn event(
        &self,
        _: &mut Shell,
        _: &c_dmabuf::ZwpLinuxDmabufV1,
        _: c_dmabuf::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
    }
}

/// 親の params の `created` / `failed` (immed では `failed` だけ。親が拒んだら親の buffer が壊れる)。
impl ClientDispatch2<c_params::ZwpLinuxBufferParamsV1, Shell> for () {
    fn event(
        &self,
        _: &mut Shell,
        _: &c_params::ZwpLinuxBufferParamsV1,
        event: c_params::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
        if let c_params::Event::Failed = event {
            tracing::warn!("親の compositor が dmabuf を受け付けなかった");
        }
    }
}

pub(crate) struct FeedbackSink(Arc<Mutex<Feedback>>);

impl ClientDispatch2<c_feedback::ZwpLinuxDmabufFeedbackV1, Shell> for FeedbackSink {
    fn event(
        &self,
        _: &mut Shell,
        _: &c_feedback::ZwpLinuxDmabufFeedbackV1,
        event: c_feedback::Event,
        _: &Connection,
        _: &QueueHandle<Shell>,
    ) {
        use c_feedback::Event as E;
        let Ok(mut f) = self.0.lock() else { return };
        match event {
            E::MainDevice { device } => {
                // 新しい feedback の始まり (再送されたら前の分を捨てる)。
                *f = Feedback {
                    main_device: device,
                    ..Feedback::default()
                };
            }
            E::FormatTable { fd, size } => f.table = Some((fd, size)),
            E::TrancheTargetDevice { device } => f.cur.target_device = device,
            E::TrancheFormats { indices } => f.cur.formats = indices,
            E::TrancheFlags { flags } => {
                f.cur.flags = match flags {
                    smithay_client_toolkit::reexports::client::WEnum::Value(v) => v.bits(),
                    smithay_client_toolkit::reexports::client::WEnum::Unknown(v) => v,
                }
            }
            E::TrancheDone => {
                let t = std::mem::take(&mut f.cur);
                f.tranches.push(t);
            }
            E::Done => f.done = true,
            _ => {}
        }
    }
}
