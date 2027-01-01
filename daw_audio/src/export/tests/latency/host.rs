//! 偽の plugin host ([`Host`])。届いた音・鍵・ノートを足し、申告したサンプル数だけ後に出すだけのプラグインを動かす。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::thread::JoinHandle;

use common::os_event::NamedEvent;
use common::plugin_ref::WorkerSyncRef;
use common::port_config::PortConfig;
use common::process_data::{Event, EventKind, MAX_AUX_IN, MAX_FRAMES, ProcessData};
use common::worker_bridge::{WorkerBridgeHandle, WorkerChannel};

use super::*;
use crate::engine::{PluginEntry, SyncSlot, WorkerRig};

/// 偽のプラグインが音を書く aux 出力の数。
const AUX_OUTS: usize = 3;
/// 応答を待つ長さ。見るのは音の中身なので、混んだ計算機で遅れただけでは外さない。
const PATIENCE_MS: u32 = 10_000;
/// この名前のプラグインは、入力ではなく曲の位置から音を作る。
pub(super) const SINGER: &str = "歌";

/// 1 ブロックで受け取った曲の位置と、つまみの値 (最後の 1 つ)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Seen {
    pub frames: u32,
    pub playing: bool,
    pub beat: f64,
    /// 曲の頭からのサンプル数。
    pub sample: i64,
    /// 鳴らしているセル (0 = アレンジ)。
    pub cell: u32,
    pub bpm: f32,
    pub loop_end: f64,
    pub param: Option<f64>,
    /// ノートごとの変調 (最後の 1 つ)。
    pub note_mod: Option<f64>,
}

type AskedLog = Arc<std::sync::Mutex<Vec<(u64, u32)>>>;
type SeenLog = Arc<std::sync::Mutex<HashMap<u64, Vec<Seen>>>>;

/// 偽のプラグイン 1 台の走行状態。
struct Fake {
    ports: PortConfig,
    /// 入力ではなく、曲の位置から音を作る ([`singer`])。
    sings: bool,
    pd: *mut ProcessData,
    latency: u64,
    now: u64,
    audio: VecDeque<[f32; 2]>,
    notes: VecDeque<(u64, Event)>,
}

// SAFETY: `pd` は `Host` が持ち、触るのは依頼を受けている間だけ (本物の plugin host と同じ受け渡し)。
unsafe impl std::marker::Send for Fake {}

impl Fake {
    fn process(&mut self) {
        // SAFETY: 型の doc。
        let pd = unsafe { &mut *self.pd };
        let n = pd.frames as usize;
        let mut sum = vec![[0.0f32; 2]; n];
        if self.sings && pd.playing != 0 {
            for (i, s) in sum.iter_mut().enumerate() {
                let beat = pd.song_pos_beats + i as f64 * f64::from(pd.bpm) / (60.0 * f64::from(pd.sample_rate));
                *s = [(beat * 900.0).sin() as f32 * 0.4, (beat * 700.0).sin() as f32 * 0.4];
            }
        }
        let mut add = |src: &[[f32; MAX_FRAMES]; 2], gain: f32| {
            for (i, s) in sum.iter_mut().enumerate() {
                s[0] += src[0][i] * gain;
                s[1] += src[1][i] * gain;
            }
        };
        if self.ports.has_audio_input && !self.sings {
            add(&pd.buffer_in, 1.0);
        }
        for port in 0..MAX_AUX_IN {
            if std::mem::take(&mut pd.aux_in_active[port]) != 0 && !self.sings {
                add(&pd.buffer_aux_in[port], 0.5);
            }
        }
        for ev in &pd.events_in[..pd.n_events_in as usize] {
            let level = match ev.kind {
                _ if self.sings => 0.0,
                EventKind::NoteOn => 1.0,
                EventKind::NoteOff => -0.5,
                EventKind::ParamValue | EventKind::NoteEnd => continue,
            } * f32::from(ev.key)
                / 128.0;
            sum[ev.time as usize][0] += level;
            sum[ev.time as usize][1] -= level;
            self.notes.push_back((self.now + u64::from(ev.time) + self.latency, *ev));
        }
        self.audio.extend(sum);
        for i in 0..n {
            let out = self.audio.pop_front().expect("遅れのぶん先に積んである");
            for ch in 0..2 {
                pd.buffer_out[ch][i] = out[ch];
                for (port, aux) in pd.buffer_aux_out[..AUX_OUTS].iter_mut().enumerate() {
                    aux[ch][i] = out[ch] * 0.25 * (port + 1) as f32;
                }
            }
        }
        pd.aux_out_active[..AUX_OUTS].fill(1);
        pd.n_events_out = 0;
        while let Some((at, ev)) = self.notes.pop_front_if(|(at, _)| *at < self.now + n as u64) {
            pd.events_out[pd.n_events_out as usize] = Event { time: (at - self.now) as u32, ..ev };
            pd.n_events_out += 1;
        }
        self.now += n as u64;
    }
}

/// plugin host の代わり (依頼口 1 本)。
pub(crate) struct Host {
    engine: EngineShared,
    project: ProjectShared,
    stop: Arc<AtomicBool>,
    wake: NamedEvent,
    thread: Option<JoinHandle<()>>,
    seen: SeenLog,
    /// 依頼に答えない。
    hung: Arc<AtomicBool>,
    /// 処理せずに答える (プラグインが外れている)。
    away: Arc<AtomicBool>,
    /// 頼まれたら、溜めた音を捨てる。
    clears: Arc<AtomicBool>,
    /// ふつうの処理のほかに頼まれたこと (`ProcessData::run`)。
    asked: AskedLog,
    /// `Fake::pd` の先。
    _pds: Vec<Box<ProcessData>>,
}

impl Host {
    /// `song` の全 plugin を `latencies` のとおりに遅れて鳴らし、そう申告する。
    pub(crate) fn start(song: &Song, latencies: &DeviceLatencies) -> Self {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        const GEN: u32 = 1;
        let tag = format!("daw01_test_pdc_{}_{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let bridge = WorkerBridgeHandle::create(&tag).expect("bridge");
        let (wake_name, done_name) = (format!("{tag}_w"), format!("{tag}_d"));
        let channel: *const WorkerChannel = &raw const bridge.bridge().channels[0];
        let sync = WorkerSyncRef {
            worker_idx: 0,
            channel,
            generation: GEN,
            event_wake: NamedEvent::create(&wake_name).expect("wake"),
            event_done: NamedEvent::create(&done_name).expect("done"),
        };
        let engine = EngineShared::new();
        let slots = vec![SyncSlot { sync, poisoned: AtomicBool::new(false) }];
        engine.worker.store(Some(Arc::new(WorkerRig::new(None, slots, 1, bridge))));

        let mut pds: Vec<Box<ProcessData>> = Vec::new();
        let mut fakes = HashMap::new();
        let mut refs = crate::engine::PluginRefs::new();
        for p in song.all_plugins() {
            let mut pd = Box::new(ProcessData::empty());
            let latency = latencies.of(p.id);
            let silence = std::iter::repeat_n([0.0; 2], latency as usize).collect();
            let fake = Fake { ports: p.ports, sings: p.name == SINGER, pd: &raw mut *pd, latency: latency.into(), now: 0, audio: silence, notes: VecDeque::new() };
            let entry = PluginEntry::for_test(p.id, fake.pd);
            entry.timeout_ms.store(PATIENCE_MS, Ordering::Relaxed);
            refs.insert(p.id, Arc::new(entry));
            fakes.insert(p.id, fake);
            pds.push(pd);
        }
        let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
        project.plugin_refs.store(Arc::new(refs));
        project.device_latencies.store(Arc::new(latencies.clone()));

        let (stop, seen) = (Arc::new(AtomicBool::new(false)), SeenLog::default());
        let (hung, away) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (clears, asked) = (Arc::new(AtomicBool::new(true)), AskedLog::default());
        let thread = {
            let (stop, seen, hung, away) = (Arc::clone(&stop), Arc::clone(&seen), Arc::clone(&hung), Arc::clone(&away));
            let (clears, asked) = (Arc::clone(&clears), Arc::clone(&asked));
            let bridge = WorkerBridgeHandle::open(&tag).expect("bridge");
            let (wake, done) = (NamedEvent::open(&wake_name).expect("wake"), NamedEvent::open(&done_name).expect("done"));
            std::thread::spawn(move || {
                let ch = &bridge.bridge().channels[0];
                let mut last = ch.host_start(GEN);
                while let Some((req, token)) = ch.wait_request(GEN, last, &wake, std::time::Duration::from_micros(50), &stop) {
                    last = req;
                    if hung.load(Ordering::Acquire) {
                        continue;
                    }
                    if away.load(Ordering::Acquire) {
                        ch.complete(req, false, &done);
                        continue;
                    }
                    let fake = fakes.get_mut(&token.0).expect("曲の plugin");
                    // SAFETY: `Fake` の doc。
                    let pd = unsafe { &*fake.pd };
                    let ordinary = pd.run == common::process_data::RUN_PROCESS;
                    if !ordinary {
                        asked.lock().unwrap().push((token.0, pd.run));
                    }
                    if !ordinary && clears.load(Ordering::Acquire) {
                        fake.audio.make_contiguous().fill([0.0; 2]);
                    }
                    if pd.run == common::process_data::RUN_REST {
                        ch.complete(req, true, &done);
                        continue;
                    }
                    let events = &pd.events_in[..pd.n_events_in as usize];
                    let param = events.iter().rfind(|e| e.kind == EventKind::ParamValue).map(|e| e.value);
                    let mods = pd.param_mods_head as usize..(pd.param_mods_head + pd.n_param_mods) as usize;
                    let note_mod = mods.map(|i| pd.param_mods[i % pd.param_mods.len()]).rfind(|m| m.note_id >= 0).map(|m| m.value);
                    let now = Seen { frames: pd.frames, playing: pd.playing != 0, beat: pd.row.pos_beats, sample: pd.song_pos_samples, cell: pd.row.cell_clip_id, bpm: pd.bpm, loop_end: pd.loop_end_beats, param, note_mod };
                    seen.lock().unwrap().entry(token.0).or_default().push(now);
                    fake.process();
                    ch.complete(req, true, &done);
                }
            })
        };
        let wake = NamedEvent::open(&wake_name).expect("wake");
        Self { engine, project, stop, wake, thread: Some(thread), seen, hung, away, clears, asked, _pds: pds }
    }

    /// 依頼口と plugin を、別の engine の project へ貸す。
    pub(crate) fn lend(&self, project: &ProjectShared) -> Option<Arc<WorkerRig>> {
        project.plugin_refs.store(self.project.plugin_refs.load_full()); // arch-lint: allow-arcswap-load (test)
        self.engine.worker.load_full() // arch-lint: allow-arcswap-load (test)
    }

    /// `device_id` が 1 ブロックごとに受け取った曲の位置。
    pub(crate) fn seen(&self, device_id: u64) -> Vec<Seen> {
        self.seen.lock().unwrap().get(&device_id).cloned().unwrap_or_default()
    }

    /// `song` の `[0, beats)` 拍を `block` サンプルずつ描く。
    pub(super) fn render(&self, song: &Song, scope: RenderScope, beats: f64, block: usize) -> StereoCapture {
        self.try_render(song, scope, beats, block).expect("render")
    }

    /// これから先の依頼に答えない (待つ長さは本番のもの)。
    pub(crate) fn hang(&self) {
        for entry in self.project.plugin_refs.load().values() { // arch-lint: allow-arcswap-load (test)
            entry.timeout_ms.store(common::plugin_ref::DISPATCH_TIMEOUT_MS, Ordering::Relaxed);
        }
        self.hung.store(true, Ordering::Release);
    }

    /// プラグインを外す / 戻す。
    pub(crate) fn set_away(&self, away: bool) {
        self.away.store(away, Ordering::Release);
    }

    /// 頼まれたら溜めた音を捨てるか (捨てないプラグインの真似)。
    pub(crate) fn set_clears(&self, clears: bool) {
        self.clears.store(clears, Ordering::Release);
    }

    /// `device_id` が、ふつうの処理のほかに頼まれたこと。
    pub(crate) fn asked(&self, device_id: u64) -> Vec<u32> {
        self.asked.lock().unwrap().iter().filter(|(id, _)| *id == device_id).map(|(_, run)| *run).collect()
    }

    /// `[0, beats)` 拍と、その後の響きを描く。遅れは engine に知らせず、響きの長さとして `tails` を答える。
    pub(crate) fn render_ringing(&self, song: &Song, beats: f64, tails: crate::graph::DeviceTails) -> StereoCapture {
        self.project.device_latencies.store(Arc::new(DeviceLatencies::new()));
        self.project.device_tails.store(Arc::new(tails));
        render_span(&self.engine, &self.project, song, RenderSpan::RangeCold { start_beat: 0.0, end_beat: beats }, true)
    }

    /// [`Self::render`] の、失敗を返す形。
    pub(super) fn try_render(&self, song: &Song, scope: RenderScope, beats: f64, block: usize) -> Result<StereoCapture> {
        let span = RenderSpan::RangeWarm { start_beat: 0.0, end_beat: beats };
        let win = RenderWindow::resolve(song, BOUNCE_SR, span, false).expect("window");
        let mut sink = StereoCapture::default();
        render_loop(
            &self.engine,
            &self.project,
            &Arc::new(song.clone()),
            scope,
            BOUNCE_SR,
            block,
            win.total_samples,
            win.write_start,
            win.write_end,
            win.walk_start,
            win.end_beat,
            None,
            WINDOW_CLOSE_TIMEOUT,
            &mut sink,
            |_, _, _| {},
        )?;
        Ok(sink)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
