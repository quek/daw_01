//! デバイスの制御スレッド。デバイスを開く・鳴らす・止める (アイドル park)・開き直す・閉じる — **デバイスに触る操作は
//! 全部このスレッド 1 本**で行うので、「誰が stream を触るか」は 1 か所に決まる。
//!
//! 他のスレッドは [`DeviceControl`] から依頼を送る。待ちは有界 ([`OPEN_TIMEOUT`] / [`SHUTDOWN_TIMEOUT`])。
//! スレッドは 100 ms ごと (と依頼が来たとき) に:
//! - アイドル park の要求 (`SharedState::park_requested`) へ stream を寄せる (要求 → 追従。r.md #49)。
//! - ドライバー側の変更を拾い (`Backend::poll`)、同じ条件で続けられるなら開き直してデバイス情報を送り直す。
//!   続けられない (レートや入力 ch が変わった) なら daw_gui に起こし直しを頼む (`AudioEvent::DeviceRestartRequired`
//!   — 切り替えの経路は daw_audio の起こし直し 1 本)。

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::audio_device::{AudioDeviceConfig, AudioDeviceInfo};
use common::metrics_bridge::MetricsBridgeHandle;
use common::os_event::Event;
use common::protocol::AudioEvent;

use super::callback::{CallbackSlot, EngineCallback};
use super::{Backend, Change, MetricsCell, OpenCtx};
use crate::engine::SharedState;

/// 周期処理の間隔。
const TICK: Duration = Duration::from_millis(100);
/// デバイスを開くのを待つ上限 (daw_gui の handshake の上限より短く)。
const OPEN_TIMEOUT: Duration = Duration::from_secs(12);
/// 終了でスレッドを待つ上限。
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
/// この時間内の開き直しがこの回数を超えたら、それ以上は開き直さない (開くたびに開き直しを求めるドライバー)。
const REOPEN_WINDOW: Duration = Duration::from_secs(10);
const REOPEN_LIMIT: usize = 3;

/// engine をデバイスへつなぐときに渡すもの。
pub struct Install {
    pub callback: EngineCallback,
    pub shared: Arc<SharedState>,
    pub metrics: Arc<MetricsBridgeHandle>,
    pub events: tokio::sync::mpsc::UnboundedSender<AudioEvent>,
}

enum Request {
    Open { config: Box<AudioDeviceConfig>, real_devices: bool, reply: SyncSender<AudioDeviceInfo> },
    Install(Box<Install>),
    /// park の要求が取り下げられた。周期を待たずに追従する。
    Wake,
    Shutdown,
}

/// 制御スレッドへの口。
pub struct DeviceControl {
    tx: Sender<Request>,
    /// 制御スレッドを起こす (どのスレッドから set してもよい)。
    wake: Arc<Event>,
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl DeviceControl {
    pub fn spawn() -> anyhow::Result<Self> {
        let wake = Arc::new(Event::new()?);
        let (tx, rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let thread_wake = Arc::clone(&wake);
        let thread = std::thread::Builder::new().name("audio device control".into()).spawn(move || {
            run(&rx, &thread_wake);
            let _ = done_tx.send(());
        })?;
        Ok(Self { tx, wake, done, thread: Some(thread) })
    }

    fn send(&self, request: Request) {
        if self.tx.send(request).is_ok() {
            self.wake.set();
        }
    }

    /// 設定のデバイスを開く (まだ鳴らさない)。必ず何かが開く (`super::open`)。待ちは [`OPEN_TIMEOUT`] まで。
    pub fn open(&self, config: AudioDeviceConfig, real_devices: bool) -> anyhow::Result<AudioDeviceInfo> {
        let (reply, opened) = mpsc::sync_channel(1);
        self.send(Request::Open { config: Box::new(config), real_devices, reply });
        opened
            .recv_timeout(OPEN_TIMEOUT)
            .map_err(|e| anyhow::anyhow!("audio device did not open within {OPEN_TIMEOUT:?}: {e}"))
    }

    /// engine をつないで鳴らし始める。
    pub fn install(&self, install: Install) {
        self.send(Request::Install(Box::new(install)));
    }

    /// park の要求を取り下げた後に呼ぶ (周期を待たずに stream を起こす)。
    pub fn wake(&self) {
        self.send(Request::Wake);
    }

    /// デバイスを閉じてスレッドを畳む。[`SHUTDOWN_TIMEOUT`] で見切る (ドライバーの中で止まっていても、
    /// プロセスは終われる)。
    pub fn shutdown(mut self) {
        self.send(Request::Shutdown);
        match self.done.recv_timeout(SHUTDOWN_TIMEOUT) {
            Ok(()) => {
                if let Some(t) = self.thread.take()
                    && t.join().is_err()
                {
                    tracing::error!("audio device control thread panicked");
                }
            }
            Err(_) => tracing::error!("audio device control thread did not finish in time; exiting anyway"),
        }
    }
}

fn run(rx: &Receiver<Request>, wake: &Event) {
    let mut control = Control {
        slot: Arc::new(Mutex::new(None)),
        metrics: Arc::new(OnceLock::new()),
        backend: None,
        config: AudioDeviceConfig::default(),
        real_devices: false,
        info: AudioDeviceInfo::default(),
        shared: None,
        events: None,
        running: false,
        restart_asked: false,
        reopens: Vec::new(),
    };
    let mut last_tick = Instant::now();
    'serve: loop {
        // 依頼か周期まで寝る。
        let _ = wake.wait(TICK.saturating_sub(last_tick.elapsed()).as_millis() as u32);
        loop {
            match rx.try_recv() {
                Ok(Request::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => break 'serve,
                Ok(request) => control.handle(request),
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if last_tick.elapsed() >= TICK {
            last_tick = Instant::now();
            control.tick();
        }
    }
    control.close();
}

/// 制御スレッドの持ち物。
struct Control {
    slot: CallbackSlot,
    metrics: MetricsCell,
    backend: Option<Backend>,
    /// 開いたときの設定 (開き直しに使う)。
    config: AudioDeviceConfig,
    /// 実物のデバイスを開いてよいか ([`OpenCtx::real_devices`])。開き直しでも同じ。
    real_devices: bool,
    info: AudioDeviceInfo,
    /// engine をつないだ後に `Some`。
    shared: Option<Arc<SharedState>>,
    events: Option<tokio::sync::mpsc::UnboundedSender<AudioEvent>>,
    /// stream を動かしているか (park していないか)。
    running: bool,
    /// daw_gui に起こし直しを頼み済み (同じことを何度も頼まない)。
    restart_asked: bool,
    /// 直近の開き直しの時刻 ([`REOPEN_LIMIT`])。
    reopens: Vec<Instant>,
}

impl Control {
    fn ctx(&self) -> OpenCtx {
        OpenCtx {
            slot: Arc::clone(&self.slot),
            metrics: Arc::clone(&self.metrics),
            real_devices: self.real_devices,
        }
    }

    fn handle(&mut self, request: Request) {
        match request {
            Request::Open { config, real_devices, reply } => {
                // 開き直すなら、先に古い方を閉じる (同じデバイスを二重に開かない)。
                self.backend = None;
                self.running = false;
                self.real_devices = real_devices;
                let (backend, info) = super::open(&config, &self.ctx());
                self.backend = Some(backend);
                self.config = *config;
                self.info = info.clone();
                let _ = reply.send(info);
            }
            Request::Install(install) => {
                let Install { callback, shared, metrics, events } = *install;
                let _ = self.metrics.set(metrics);
                *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(Box::new(callback));
                self.shared = Some(shared);
                self.events = Some(events);
                self.publish_latency();
                self.reconcile_park();
            }
            Request::Wake => self.reconcile_park(),
            // `run` が先に拾う。
            Request::Shutdown => {}
        }
    }

    fn tick(&mut self) {
        self.reconcile_park();
        let Some(backend) = self.backend.as_mut() else { return };
        match backend.poll(&mut self.info) {
            Change::None => {}
            Change::Info => {
                self.publish_latency();
                self.send_info();
            }
            Change::Reopen(reason) => self.reopen(reason),
            Change::Lost(reason) => self.ask_restart(reason),
        }
    }

    /// stream を park の要求 (`SharedState::park_requested`) へ寄せる。engine をつなぐまでは鳴らさない。
    fn reconcile_park(&mut self) {
        let (Some(shared), Some(backend)) = (&self.shared, self.backend.as_mut()) else { return };
        let run = !shared.park_requested.load(Ordering::Acquire);
        if run == self.running {
            return;
        }
        backend.set_running(run);
        self.running = run;
        tracing::info!(parked = !run, "audio stream park state changed");
    }

    /// RT が毎 buffer 読むレイテンシ (`DeviceIo`) を今のデバイス情報に合わせる。
    fn publish_latency(&self) {
        if let Some(shared) = &self.shared {
            shared.input_latency_frames.store(self.info.input_latency_frames, Ordering::Relaxed);
            shared.output_latency_frames.store(self.info.output_latency_frames, Ordering::Relaxed);
        }
    }

    fn send_info(&self) {
        if let Some(events) = &self.events {
            let _ = events.send(AudioEvent::DeviceInfo(Box::new(self.info.clone())));
        }
    }

    fn ask_restart(&mut self, reason: String) {
        if self.restart_asked {
            return;
        }
        self.restart_asked = true;
        tracing::warn!(%reason, "audio device needs a restart of daw_audio");
        if let Some(events) = &self.events {
            let _ = events.send(AudioEvent::DeviceRestartRequired { reason });
        }
    }

    /// ドライバーの求めで、同じ設定のまま開き直す。開けたものが今の session と合えば続け、合わなければ
    /// daw_gui に起こし直しを頼む (engine のレートと入力 ch はプロセスの間変えられない)。
    fn reopen(&mut self, reason: String) {
        let now = Instant::now();
        self.reopens.retain(|t| now.duration_since(*t) < REOPEN_WINDOW);
        if self.reopens.len() >= REOPEN_LIMIT {
            tracing::warn!(%reason, "audio driver keeps asking for a reset; ignoring");
            return;
        }
        self.reopens.push(now);
        tracing::info!(%reason, "reopening the audio device");
        // 古い方を閉じ切ってから開く (ドライバーは同時に 1 つ)。
        self.backend = None;
        self.running = false;
        let (backend, info) = super::open(&self.config, &self.ctx());
        let same_session = info.driver == self.info.driver
            && info.sample_rate == self.info.sample_rate
            && info.active_inputs == self.info.active_inputs
            && info.fallback_reason.is_none();
        if !same_session {
            // 開いたものは閉じる (合わないレートで鳴らさない)。daw_gui が起こし直すまで無音。
            drop(backend);
            self.ask_restart(reason);
            return;
        }
        self.backend = Some(backend);
        self.info = info;
        self.publish_latency();
        self.reconcile_park();
        self.send_info();
    }

    /// デバイスを閉じ、engine (`OutputRenderer`) を片付ける。
    fn close(&mut self) {
        if let Some(backend) = self.backend.as_mut()
            && self.running
        {
            backend.set_running(false);
        }
        // ここでデバイスが実際に解放される。
        self.backend = None;
        tracing::info!("audio stream released");
        let callback = self.slot.lock().unwrap_or_else(|p| p.into_inner()).take();
        drop(callback);
    }
}
