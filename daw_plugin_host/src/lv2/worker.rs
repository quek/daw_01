//! LV2 worker (`worker.h`): `run()` が `schedule_work` で頼んだ重い仕事 (ファイルの読み込み等) を、非 RT のスレッドで
//! `work()` し、応答を `run()` の後に `work_response()` で返す。jalv の `worker.c` と同じ形。
//!
//! - **非同期の schedule** ([`Worker::schedule_feature`]) — instantiate に渡す。`run()` (audio thread) から呼ばれ、
//!   依頼を lock-free の ring に積んで worker スレッドを起こすだけ (確保もロックも無い)。書き出し (offline) の間は
//!   その場で `work()` する (`worker.h` `schedule_work`: 「when free-wheeling … the worker may be executed immediately」
//!   — 書き出しは速度が実時間と違うので、別スレッドに回すと結果が実行ごとに変わる)。
//! - **同期の schedule** ([`Worker::sync_schedule_feature`]) — main thread から呼ぶ state の保存 / 復元に渡す
//!   (jalv の `state_sched`)。その中で頼まれた仕事はその場で `work()` する。
//! - 応答は 1 本の ring に積み ([`WorkerRt`] が受ける)、audio thread が次の `run()` の後で `work_response()` に渡し、
//!   毎回 `end_run()` を呼ぶ (`worker.h` `end_run`: 「the host MUST call it after every run()」)。
//!
//! 排他は 2 段 (取る順は必ず gate → work):
//! - **gate** ([`Worker::instantiation_lock`]) — Instantiation class の関数 (activate / deactivate / 状態の復元 /
//!   cleanup) を `work()` と並行に呼ばない (lv2core.meta.ttl: 「An Instantiation function for an instance is never
//!   called concurrently with any other function for that instance」)。worker スレッドは `work()` の間 gate を持ち、
//!   main thread は Instantiation の関数を呼ぶ間 gate を持つ。restore の中の同期 schedule は gate を取らない
//!   (呼び側がもう持っている)。
//! - **work** — `work()` を同時に 1 本だけにする (`worker.h`: 「MUST NOT make concurrent calls to this method from
//!   several threads」) 鍵と、応答の producer。RT では取らない: 非同期の schedule は ring に積むだけで、取るのは
//!   worker スレッド・main thread・書き出し中だけ。

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{JoinHandle, Thread};

use anyhow::{Context, Result};
use lv2_sys::{
    LV2_Handle, LV2_Worker_Interface, LV2_Worker_Respond_Handle, LV2_Worker_Schedule, LV2_Worker_Schedule_Handle,
    LV2_Worker_Status, LV2_Worker_Status_LV2_WORKER_ERR_NO_SPACE as ERR_NO_SPACE,
    LV2_Worker_Status_LV2_WORKER_ERR_UNKNOWN as ERR_UNKNOWN, LV2_Worker_Status_LV2_WORKER_SUCCESS as SUCCESS,
};

use super::packet;

/// 依頼 / 応答の ring の大きさ (byte)。1 つの依頼 / 応答はこれ未満 (`4 + size`)。jalv は 4096 だが、サンプルの
/// パスや小さな表を運ぶプラグインもあるので余裕を持たせる。
const RING_BYTES: usize = 64 * 1024;

/// worker スレッド・同期の schedule・audio thread が共有する部分。
struct WorkerCore {
    /// instantiate の後に入る (それまで `work()` は呼べない — 頼まれることも無い)。
    iface: AtomicPtr<LV2_Worker_Interface>,
    handle: AtomicPtr<c_void>,
    /// module doc の gate。
    gate: Mutex<()>,
    /// module doc の work (`work()` を直列にする鍵と、応答の producer — 応答は `work()` の中からしか積まれない)。
    work: Mutex<rtrb::Producer<u8>>,
    offline: AtomicBool,
    stop: AtomicBool,
    /// 窓での編集が頼んだ仕事の追跡。どれも、別スレッドへ積んだ依頼を頭から数えた数: 積んだ / `work()` が済んだ / 応答まで
    /// 渡した / 窓の編集を受け取った `run()` までに積んだ。
    scheduled: AtomicU64,
    worked: AtomicU64,
    delivered: AtomicU64,
    edits_until: AtomicU64,
}

impl WorkerCore {
    /// `work()` を 1 回 (呼ぶ側の thread で)。iface がまだ無ければ失敗。
    fn work_now(&self, size: u32, data: *const c_void) -> LV2_Worker_Status {
        let iface = self.iface.load(Ordering::Acquire);
        let handle: LV2_Handle = self.handle.load(Ordering::Acquire);
        let Some(work) = (unsafe { iface.as_ref() }).and_then(|i| i.work) else {
            return ERR_UNKNOWN;
        };
        let mut responses = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        let respond_handle: LV2_Worker_Respond_Handle = std::ptr::from_mut(&mut *responses).cast();
        unsafe { work(handle, Some(respond), respond_handle, size, data) }
    }
}

/// 非同期の schedule の handle が指す先 (audio thread の口)。
struct AsyncSchedule {
    core: Arc<WorkerCore>,
    /// `run()` からだけ積む (LV2 の audio class = 1 インスタンスにつき同時に 1 本)。
    requests: UnsafeCell<rtrb::Producer<u8>>,
    thread: Thread,
}

/// 1 インスタンスの worker。プラグインの cleanup の前に [`Self::stop`] し (`work()` がインスタンスを呼ぶ)、
/// **drop は cleanup の後** (プラグインが握る schedule の feature の中身を持つ — `super::plugin::Instance`)。
pub struct Worker {
    core: Arc<WorkerCore>,
    async_sched: Box<AsyncSchedule>,
    feature: Box<LV2_Worker_Schedule>,
    sync_feature: Box<LV2_Worker_Schedule>,
    responses: Option<rtrb::Consumer<u8>>,
    thread: Option<JoinHandle<()>>,
}

// SAFETY: 生ポインタは自分の Box の中身と、プラグインの iface / handle (呼ぶ thread の規則は module doc) だけ。
unsafe impl Send for Worker {}

impl Worker {
    /// ring と worker スレッドを用意する (iface はまだ無い — [`Self::bind`] で入れる)。
    pub fn new(name: &str) -> Result<Self> {
        let (req_tx, req_rx) = rtrb::RingBuffer::<u8>::new(RING_BYTES);
        let (resp_tx, resp_rx) = rtrb::RingBuffer::<u8>::new(RING_BYTES);
        let core = Arc::new(WorkerCore {
            iface: AtomicPtr::new(std::ptr::null_mut()),
            handle: AtomicPtr::new(std::ptr::null_mut()),
            gate: Mutex::new(()),
            work: Mutex::new(resp_tx),
            offline: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            scheduled: AtomicU64::new(0),
            worked: AtomicU64::new(0),
            delivered: AtomicU64::new(0),
            edits_until: AtomicU64::new(0),
        });
        let thread = {
            let core = Arc::clone(&core);
            std::thread::Builder::new()
                .name(format!("lv2-worker {name}"))
                .spawn(move || worker_loop(&core, req_rx))
                .context("spawn LV2 worker thread")?
        };
        let async_sched = Box::new(AsyncSchedule {
            core: Arc::clone(&core),
            requests: UnsafeCell::new(req_tx),
            thread: thread.thread().clone(),
        });
        let feature = Box::new(LV2_Worker_Schedule {
            handle: std::ptr::from_ref(&*async_sched).cast_mut().cast(),
            schedule_work: Some(schedule_async),
        });
        let sync_feature = Box::new(LV2_Worker_Schedule {
            handle: Arc::as_ptr(&core).cast_mut().cast(),
            schedule_work: Some(schedule_sync),
        });
        Ok(Self { core, async_sched, feature, sync_feature, responses: Some(resp_rx), thread: Some(thread) })
    }

    /// instantiate に渡す `worker:schedule` の data。
    pub fn schedule_feature(&self) -> *mut c_void {
        std::ptr::from_ref(&*self.feature).cast_mut().cast()
    }

    /// main thread から呼ぶ state の保存 / 復元に渡す `worker:schedule` の data (その場で `work()`)。
    pub fn sync_schedule_feature(&self) -> *mut c_void {
        std::ptr::from_ref(&*self.sync_feature).cast_mut().cast()
    }

    /// instantiate の後: プラグインの `worker:interface` を入れ、audio thread の口を返す。
    pub fn bind(&mut self, iface: *const LV2_Worker_Interface, handle: LV2_Handle) -> Result<WorkerRt> {
        anyhow::ensure!(!iface.is_null(), "plugin requires worker:schedule but has no worker:interface");
        self.core.handle.store(handle, Ordering::Release);
        self.core.iface.store(iface.cast_mut(), Ordering::Release);
        let responses = self.responses.take().context("worker already bound")?;
        Ok(WorkerRt { core: Arc::clone(&self.core), responses, iface, scratch: vec![0; RING_BYTES] })
    }

    /// 窓での編集が頼んだ仕事の応答が、まだ渡り切っていないか。
    pub fn has_unfinished_edits(&self) -> bool {
        self.core.delivered.load(Ordering::Acquire) < self.core.edits_until.load(Ordering::Acquire)
    }

    /// 書き出しの間はその場で `work()` する (module doc)。
    pub fn set_offline(&self, on: bool) {
        self.core.offline.store(on, Ordering::Release);
    }

    /// Instantiation class の関数を呼ぶ間持つ (module doc の gate — その間 `work()` は走らない)。
    pub fn instantiation_lock(&self) -> MutexGuard<'_, ()> {
        self.core.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// worker スレッドを止めて待つ (何度呼んでもよい)。プラグインの cleanup の前に呼ぶ。
    pub fn stop(&mut self) {
        self.core.stop.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            self.async_sched.thread.unpark();
            let _ = h.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// audio thread の口: 応答を `work_response()` に渡し、`end_run()` を呼ぶ。
pub struct WorkerRt {
    core: Arc<WorkerCore>,
    responses: rtrb::Consumer<u8>,
    iface: *const LV2_Worker_Interface,
    /// 応答 1 つの置き場 (ring が分かれ目で 2 つに割れていても連続で渡す)。
    scratch: Vec<u8>,
}

// SAFETY: iface はプラグインの静的なデータ。呼ぶのは audio thread の `process` だけ。
unsafe impl Send for WorkerRt {}

impl WorkerRt {
    /// `run()` の直後に呼ぶ。RT 安全 (確保なし)。
    pub fn after_run(&mut self, handle: LV2_Handle) {
        let iface = unsafe { &*self.iface };
        // 応答は済んだと数える前に積まれるので、先に数を読めば、その分の応答はこの ring にある。
        let worked = self.core.worked.load(Ordering::Acquire);
        while let Some(size) = packet::read(&mut self.responses, &mut self.scratch) {
            if let Some(f) = iface.work_response {
                unsafe { f(handle, size as u32, self.scratch.as_ptr().cast()) };
            }
        }
        if let Some(end_run) = iface.end_run {
            unsafe { end_run(handle) };
        }
        self.core.delivered.store(worked, Ordering::Release);
    }

    /// いま済んだ `run()` は窓での編集を受け取った。そこまでに頼んだ仕事を、編集の続きとして待つ。
    pub fn note_edits_taken(&self) {
        self.core.edits_until.store(self.core.scheduled.load(Ordering::Relaxed), Ordering::Release);
    }
}

fn worker_loop(core: &WorkerCore, mut requests: rtrb::Consumer<u8>) {
    let mut buf = vec![0u8; RING_BYTES];
    while !core.stop.load(Ordering::Acquire) {
        while let Some(size) = packet::read(&mut requests, &mut buf) {
            let _gate = core.gate.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = core.work_now(size as u32, buf.as_ptr().cast());
            core.worked.fetch_add(1, Ordering::Release);
        }
        std::thread::park();
    }
}

/// 依頼 / 応答を 1 つ積む (`super::packet`)。入らなければ `ERR_NO_SPACE` (`worker.h`)。RT 安全。
fn write_packet(tx: &mut rtrb::Producer<u8>, size: u32, data: *const c_void) -> LV2_Worker_Status {
    let n = size as usize;
    if n > 0 && data.is_null() {
        return ERR_UNKNOWN;
    }
    let body: &[u8] = if n == 0 { &[] } else { unsafe { std::slice::from_raw_parts(data.cast::<u8>(), n) } };
    if packet::write(tx, &[body]) { SUCCESS } else { ERR_NO_SPACE }
}

/// 非同期の `schedule_work` (`run()` から)。
unsafe extern "C" fn schedule_async(handle: LV2_Worker_Schedule_Handle, size: u32, data: *const c_void) -> LV2_Worker_Status {
    let Some(s) = (unsafe { handle.cast::<AsyncSchedule>().as_ref() }) else {
        return ERR_UNKNOWN;
    };
    if s.core.offline.load(Ordering::Acquire) {
        return s.core.work_now(size, data);
    }
    // SAFETY: `run()` からだけ呼ばれる (audio class は 1 インスタンスにつき同時に 1 本)。
    let st = write_packet(unsafe { &mut *s.requests.get() }, size, data);
    if st == SUCCESS {
        s.core.scheduled.fetch_add(1, Ordering::Relaxed);
        // RT から: futex の wake 1 回 (確保もロックも無い — jalv の `zix_sem_post` と同じ)。
        s.thread.unpark();
    }
    st
}

/// 同期の `schedule_work` (main thread の state の保存 / 復元から。gate は呼び側が持っている)。
unsafe extern "C" fn schedule_sync(handle: LV2_Worker_Schedule_Handle, size: u32, data: *const c_void) -> LV2_Worker_Status {
    match unsafe { handle.cast::<WorkerCore>().as_ref() } {
        Some(core) => core.work_now(size, data),
        None => ERR_UNKNOWN,
    }
}

/// `work()` が応答を返す口 (handle = 鍵を取った応答の producer)。
unsafe extern "C" fn respond(handle: LV2_Worker_Respond_Handle, size: u32, data: *const c_void) -> LV2_Worker_Status {
    match unsafe { handle.cast::<rtrb::Producer<u8>>().as_mut() } {
        Some(tx) => write_packet(tx, size, data),
        None => ERR_UNKNOWN,
    }
}
