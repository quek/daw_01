//! 遅れの補償 (PDC): 曲を本番と同じ書き出しの経路で描き、出てきた音で確かめる。
//!
//! plugin host の代わりに [`Host`] が、「届いた音・鍵・ノートを足し、申告したサンプル数だけ後に出す」だけの
//! プラグインを動かす。守ることは 2 つ:
//! - 遅れを申告する device を挿しても、出てくる音は遅れの無い同じ曲と変わらない。
//! - 1 回に描く長さを変えても変わらない (どこかで 1 バッファ遅れて届いていれば変わる)。

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::thread::JoinHandle;

use common::model::{
    AudioTap, AutoFilterSettings, AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint, AutomationTarget,
    AuxInputRoute, AuxOutputRoute, Clip, ClipContent, CompParam, CompSettings, ContentId, Device, FollowerConfig, LfoConfig, MidiContent, ModRate,
    ModRateMode, ModRouting, ModSource, ModSourceKind, NativeDevice, NativeKind, NativeParamId, NativeParams, Note, Parallel,
    ParallelChain, PluginInstance, Polarity, Send, SendMode, Split, SplitEdge, TapPoint, TapSource, Track, TrackBuiltinParam, for_each_native,
    for_each_native_mut, for_each_parallel, plugins,
};
use common::os_event::NamedEvent;
use common::plugin_format::PluginFormat;
use common::plugin_ref::WorkerSyncRef;
use common::port_config::PortConfig;
use common::process_data::{Event, EventKind, MAX_AUX_IN, MAX_FRAMES, ProcessData};
use common::worker_bridge::{WorkerBridgeHandle, WorkerChannel};

use super::*;
use crate::engine::{PluginEntry, SyncSlot, WorkerRig};
use crate::graph::DeviceLatencies;

/// 偽のプラグインが音を書く aux 出力の数。
const AUX_OUTS: usize = 3;
/// 1 拍のサンプル数 (120 BPM / 48 kHz)。
const BEAT: f64 = 24_000.0;

const SYNTH: PortConfig = PortConfig {
    has_note_input: true,
    has_note_output: false,
    has_audio_output: true,
    has_audio_input: false,
    has_video_input: false,
    has_video_output: false,
};
const FX: PortConfig = PortConfig { has_note_input: false, has_audio_input: true, ..SYNTH };
const NOTE_FX: PortConfig = PortConfig { has_note_output: true, has_audio_output: false, ..SYNTH };
/// 音声入力も持つ楽器。
const HYBRID: PortConfig = PortConfig { has_audio_input: true, ..SYNTH };

// ---- 偽の plugin host ----

/// 偽のプラグイン 1 台の走行状態。
struct Fake {
    ports: PortConfig,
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
        let mut add = |src: &[[f32; MAX_FRAMES]; 2], gain: f32| {
            for (i, s) in sum.iter_mut().enumerate() {
                s[0] += src[0][i] * gain;
                s[1] += src[1][i] * gain;
            }
        };
        if self.ports.has_audio_input {
            add(&pd.buffer_in, 1.0);
        }
        for port in 0..MAX_AUX_IN {
            if std::mem::take(&mut pd.aux_in_active[port]) != 0 {
                add(&pd.buffer_aux_in[port], 0.5);
            }
        }
        for ev in &pd.events_in[..pd.n_events_in as usize] {
            let level = match ev.kind {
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
struct Host {
    engine: EngineShared,
    project: ProjectShared,
    stop: Arc<AtomicBool>,
    wake: NamedEvent,
    thread: Option<JoinHandle<()>>,
    /// `Fake::pd` の先。
    _pds: Vec<Box<ProcessData>>,
}

impl Host {
    /// `song` の全 plugin を `latencies` のとおりに遅れて鳴らし、そう申告する。
    fn start(song: &Song, latencies: &DeviceLatencies) -> Self {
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
            let latency = latencies.get(&p.id).copied().unwrap_or(0);
            let silence = std::iter::repeat_n([0.0; 2], latency as usize).collect();
            let fake = Fake { ports: p.ports, pd: &raw mut *pd, latency: latency.into(), now: 0, audio: silence, notes: VecDeque::new() };
            refs.insert(p.id, Arc::new(PluginEntry::for_test(p.id, fake.pd)));
            fakes.insert(p.id, fake);
            pds.push(pd);
        }
        let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
        project.plugin_refs.store(Arc::new(refs));
        project.device_latencies.store(Arc::new(latencies.clone()));

        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            let bridge = WorkerBridgeHandle::open(&tag).expect("bridge");
            let (wake, done) = (NamedEvent::open(&wake_name).expect("wake"), NamedEvent::open(&done_name).expect("done"));
            std::thread::spawn(move || {
                let ch = &bridge.bridge().channels[0];
                let mut last = ch.host_start(GEN);
                while let Some((req, token)) = ch.wait_request(GEN, last, &wake, std::time::Duration::from_micros(50), &stop) {
                    last = req;
                    fakes.get_mut(&token.0).expect("曲の plugin").process();
                    ch.complete(req, &done);
                }
            })
        };
        let wake = NamedEvent::open(&wake_name).expect("wake");
        Self { engine, project, stop, wake, thread: Some(thread), _pds: pds }
    }

    /// `song` の `[0, beats)` 拍を `block` サンプルずつ描く。
    fn render(&self, song: &Song, scope: RenderScope, beats: f64, block: usize) -> StereoCapture {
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
            None,
            WINDOW_CLOSE_TIMEOUT,
            &mut sink,
            |_, _, _| {},
        )
        .expect("render");
        let refs = self.project.plugin_refs.load(); // arch-lint: allow-arcswap-load (test)
        assert!(refs.values().all(|e| !e.quarantined.load(Ordering::Acquire)), "前提: 偽のプラグインが時間内に返している");
        sink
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

// ---- 曲の部品 ----

/// device / chain の id (全部の曲を通して連番)。
fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1_000);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// `latency` サンプル遅れる偽のプラグイン (遅れは `plugin_id` に書いておく)。
fn plugin(ports: PortConfig, latency: u32) -> PluginInstance {
    PluginInstance { id: next_id(), ..PluginInstance::with_ports(latency.to_string(), PluginFormat::Clap, ports) }
}

/// 偽のプラグインが申告する遅れ。
fn declared(song: &Song) -> DeviceLatencies {
    song.all_plugins().map(|p| (p.id, p.plugin_id.parse().expect("偽のプラグイン"))).collect()
}

fn synth(latency: u32) -> Device {
    Device::Plugin(plugin(SYNTH, latency))
}

fn fx(latency: u32) -> Device {
    Device::Plugin(plugin(FX, latency))
}

fn note_fx(latency: u32) -> Device {
    Device::Plugin(plugin(NOTE_FX, latency))
}

/// 鍵 `tap` を受ける `ports` のプラグイン。
fn keyed(ports: PortConfig, latency: u32, tap: AudioTap) -> Device {
    Device::Plugin(PluginInstance { aux_inputs: vec![Some(AuxInputRoute { tap })], ..plugin(ports, latency) })
}

/// main (`routes[0]`) と aux 出力をトラックへ流す楽器。
fn multi_out(latency: u32, routes: &[Option<u32>]) -> Device {
    let aux_outputs = routes.iter().map(|r| r.map(AuxOutputRoute::to_track)).collect();
    Device::Plugin(PluginInstance { aux_outputs, ..plugin(SYNTH, latency) })
}

fn native(params: NativeParams, key: Option<AudioTap>) -> Device {
    let aux_input = key.map(|tap| AuxInputRoute { tap });
    Device::Native(NativeDevice { params, aux_input, ..NativeDevice::new_added(params.kind(), next_id(), 2) })
}

/// 鍵 `tap` で潰れる内蔵の Comp。
fn comp(tap: AudioTap) -> Device {
    native(NativeParams::Comp(CompSettings { threshold_db: -30.0, ratio: 8.0, ..CompSettings::default() }), Some(tap))
}

/// 音を変えずに遅れるだけの内蔵の Auto Filter ([`without_latency`] が遅れを取る)。
fn latent_filter() -> Device {
    native(NativeParams::AutoFilter(AutoFilterSettings { hi_quality: true, mix_pct: 0.0, ..AutoFilterSettings::default() }), None)
}

fn parallel(chains: Vec<Vec<Device>>) -> Device {
    let chains = chains.into_iter().map(|devices| ParallelChain { id: next_id(), devices, ..ParallelChain::new("") }).collect();
    Device::Parallel(Parallel { id: next_id(), chains, ..Parallel::new() })
}

fn bypassed(mut device: Device) -> Device {
    device.set_bypassed(true);
    device
}

/// 原音と半々に混ぜる。
fn half_mix(mut device: Device) -> Device {
    device.set_mix(0.5);
    device
}

fn track_tap(track: u32, point: TapPoint) -> AudioTap {
    AudioTap::new(TapSource::Track(track), point)
}

/// Parallel `device` の `k` 本目の chain。
fn chain_tap(device: &Device, k: usize, point: TapPoint) -> AudioTap {
    let Device::Parallel(r) = device else { panic!("Parallel ではない") };
    AudioTap::new(TapSource::Chain(r.chains[k].id), point)
}

/// 組み立て中の曲。
struct Scene {
    song: Song,
    /// オーディオクリップの中身 (L と R で違うサイン波) と、同じ音を焼いた楽器の音としたもの。
    audio: ContentId,
    baked: ContentId,
}

impl Scene {
    fn new(dir: &Path) -> Self {
        let (mut song, audio) = source_only_song(dir);
        let mut content = song.clip_contents[&audio].clone();
        if let ClipContent::Audio(a) = &mut content {
            a.events.iter_mut().for_each(|e| e.after_instrument = true);
        }
        let baked = song.alloc_content(content, String::new());
        Self { song, audio, baked }
    }

    /// クリップの無いトラックを足して id を返す。
    fn track(&mut self, devices: Vec<Device>) -> u32 {
        let id = self.song.alloc_track_id();
        self.song.tracks.push(Track { id, devices, ..Track::default() });
        id
    }

    fn audio_track(&mut self, devices: Vec<Device>) -> u32 {
        let id = self.track(devices);
        self.play(id, self.audio);
        id
    }

    fn note_track(&mut self, devices: Vec<Device>) -> u32 {
        let id = self.track(devices);
        self.play_notes(id);
        id
    }

    fn edit(&mut self, id: u32) -> &mut Track {
        self.song.track_by_id_mut(id).expect("track")
    }

    fn group(&mut self, parent: u32, children: &[u32]) {
        for &c in children {
            self.edit(c).parent_group_id = Some(parent);
        }
    }

    fn send(&mut self, from: u32, to: u32, mode: SendMode) {
        let sends = &mut self.edit(from).sends;
        sends.push(Send { id: sends.len() as u32 + 1, dest_track_id: to, gain: 0.5, mode, enabled: true });
    }

    /// 送り `send_id` の音量を、曲頭の 1 拍で 0 → 1 に動かす。
    fn fade_in_send(&mut self, from: u32, send_id: u32) {
        let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::SendGain { send_id, legacy_send_idx: None });
        let point = |id, at| AutomationPoint { id, time_beat: at, value: at, curve: AutomationCurve::Linear };
        let curve = AutomationContent { points: vec![point(1, 0.0), point(2, 1.0)], next_point_id: 3 };
        let content_id = self.song.alloc_content(ClipContent::Automation(curve), String::new());
        let clip = AutomationClip {
            id: 1,
            name: String::new(),
            start_beat: 0.0,
            length_beats: 1.0,
            content_id,
            content_offset_beats: 0.0,
            color: None,
        };
        let lane = AutomationLane { id: 1, clips: vec![clip], ..AutomationLane::new(target, 1.0) };
        self.edit(from).automation_lanes.push(lane);
    }

    /// `content` を曲頭か、前に置いたクリップの後ろから鳴らす。
    fn play(&mut self, id: u32, content_id: ContentId) {
        const LENGTH: f64 = 0.6;
        let start_beat = self.edit(id).clips.len() as f64 * LENGTH;
        self.song.place_clip(id, Clip { start_beat, length_beats: LENGTH, content_id, ..Clip::default() });
    }

    /// ノートを並べる (トラックごとに時刻も高さも違う)。拍 → サンプルの丸めに左右されないよう 1/4 サンプルずらす。
    fn play_notes(&mut self, id: u32) {
        let mut midi = MidiContent::default();
        for k in 0..4 {
            let at = f64::from(150 + 2_900 * k + 97 * (id % 16)) + 0.25;
            let note_id = midi.alloc_note_id();
            midi.notes.push(Note {
                id: note_id,
                start_beat: at / BEAT,
                duration_beats: 1_200.0 / BEAT,
                pitch: (30 + 5 * (id % 16) + k) as u8,
                velocity: 100,
                lyric: None,
                muted: false,
                probability: common::model::FULL_NOTE_PROBABILITY,
            });
        }
        let content = self.song.alloc_content(ClipContent::Midi(midi), String::new());
        self.play(id, content);
    }
}

/// `song` の音を通る所のつまみを全部、レーン・LFO・その両方のどれかで動かした曲。
fn animated(song: &Song) -> Song {
    let mut song = song.clone();
    let lfo = |song: &mut Song, hz| {
        let rate = ModRate { mode: ModRateMode::Free, hz, ..ModRate::default() };
        let id = song.alloc_mod_source_id();
        let kind = ModSourceKind::Lfo(LfoConfig { rate, ..LfoConfig::default() });
        song.mod_sources.push(ModSource { id, owner_track_id: 0, color: [0.0; 3], kind, enabled: true });
        id
    };
    let (fast, slow) = (lfo(&mut song, 7.0), lfo(&mut song, 3.0));
    for at in 0..=song.tracks.len() {
        let track = song.tracks.get(at);
        let mut targets: Vec<(AutomationTarget, [f64; 2])> = Vec::new();
        let mut knob = |param, range| targets.push((AutomationTarget::TrackBuiltin(param), range));
        if let Some(t) = track {
            knob(TrackBuiltinParam::Volume, [0.3, 1.0]);
            knob(TrackBuiltinParam::Pan, [-0.8, 0.8]);
            t.sends.iter().for_each(|s| knob(TrackBuiltinParam::SendGain { send_id: s.id, legacy_send_idx: None }, [0.1, 0.9]));
        }
        let devices = track.map_or(&song.master_fx_chain, |t| &t.devices);
        for_each_parallel(devices, &mut |r| {
            knob(TrackBuiltinParam::ParallelOutGain { parallel_id: r.id }, [0.4, 1.0]);
            knob(TrackBuiltinParam::ParallelSelect { parallel_id: r.id }, [0.0, 0.9]);
            knob(TrackBuiltinParam::DeviceMix { device_id: r.id }, [0.2, 1.0]);
            for c in &r.chains {
                knob(TrackBuiltinParam::ChainGain { chain_id: c.id }, [1.0, 0.3]);
                knob(TrackBuiltinParam::ChainPan { chain_id: c.id }, [0.6, -0.6]);
            }
        });
        plugins(devices).for_each(|p| knob(TrackBuiltinParam::DeviceMix { device_id: p.id }, [1.0, 0.3]));
        for_each_native(devices, &mut |n| {
            if n.kind() == NativeKind::Comp {
                let param = NativeParamId::Comp(CompParam::Threshold);
                targets.push((AutomationTarget::NativeParam { device_id: n.id, param }, [-35.0, -10.0]));
            }
        });
        let (mut lanes, mut routings) = (Vec::new(), Vec::new());
        for (k, (target, [from, to])) in (0u32..).zip(targets) {
            if k % 3 != 1 {
                // 途中でクリップの外 (レーンの既定値) へ出る。
                let point = |id, time_beat, value| AutomationPoint { id, time_beat, value, curve: AutomationCurve::Linear };
                let points = vec![point(1, 0.0, from), point(2, 0.4, to), point(3, 1.3, from)];
                let curve = AutomationContent { points, next_point_id: 4 };
                let content_id = song.alloc_content(ClipContent::Automation(curve), String::new());
                let clip = AutomationClip { id: 1, content_id, length_beats: 1.4, ..AutomationClip::default() };
                lanes.push(AutomationLane { id: k + 1, clips: vec![clip], ..AutomationLane::new(target.clone(), (from + to) / 2.0) });
            }
            if k % 3 != 0 {
                let id = song.alloc_mod_routing_id();
                routings.push(ModRouting { id, target, source_id: fast, depth: 0.3, polarity: Polarity::Bipolar, enabled: true });
                // 深さも動く。
                if k % 2 == 0 {
                    let target = AutomationTarget::ModRoutingDepth { routing_id: id };
                    let id = song.alloc_mod_routing_id();
                    routings.push(ModRouting { id, target, source_id: slow, depth: 0.2, polarity: Polarity::Unipolar, enabled: true });
                }
            }
        }
        match song.tracks.get_mut(at) {
            // 前からあるレーン (送りの音量) は、動かし方を選んだレーンに置き換える。
            Some(t) => (t.automation_lanes, t.mod_routings) = (lanes, routings),
            None => (song.song_lanes, song.song_mod_routings) = (lanes, routings),
        }
    }
    song
}

/// `song` の内蔵 device の遅れを取った曲。
fn without_latency(song: &Song) -> Song {
    let mut song = song.clone();
    let mut low = |n: &mut NativeDevice| {
        if let NativeParams::AutoFilter(s) = &mut n.params {
            s.hi_quality = false;
        }
    };
    song.tracks.iter_mut().for_each(|t| for_each_native_mut(&mut t.devices, &mut low));
    for_each_native_mut(&mut song.master_fx_chain, &mut low);
    song
}

/// 1 曲を描く (host も毎回新しい)。
fn render(song: &Song, latencies: &DeviceLatencies, scope: RenderScope, beats: f64, block: usize) -> StereoCapture {
    Host::start(song, latencies).render(song, scope, beats, block)
}

/// 最初に食い違うサンプル (許すのは、足す順の違いによる丸めと、[`latent_filter`] の FIR が音の出だしに付ける波だけ)。
fn mismatch(want: &StereoCapture, got: &StereoCapture) -> Option<String> {
    assert_eq!(got.l.len(), want.l.len());
    let slack = 2e-4 + 1e-5 * peak(want);
    let first = |a: &[f32], b: &[f32]| a.iter().zip(b).position(|(a, b)| (a - b).abs() > slack);
    let at = first(&want.l, &got.l).into_iter().chain(first(&want.r, &got.r)).min()?;
    Some(format!("{at} サンプル目が L {} / R {} (正しくは L {} / R {})", got.l[at], got.r[at], want.l[at], want.r[at]))
}

/// 遅れの無い同じ曲を長いバッファで描いた音との食い違い。短いバッファの長さは、内蔵 device が値を引き直す刻み
/// (`native_dsp::CONTROL`) の倍数 — 刻みの途中で切ると、遅れが無くてもバッファの頭で引き直すぶん変わる。
fn first_difference(song: &Song, scope: RenderScope, beats: f64) -> Option<String> {
    let want = render(&without_latency(song), &DeviceLatencies::new(), scope, beats, MAX_FRAMES);
    if peak(&want) <= 0.01 {
        return Some(format!("前提: 鳴っている (peak {})", peak(&want)));
    }
    [("遅れを申告", MAX_FRAMES), ("短いバッファ", 208)].into_iter().find_map(|(what, block)| {
        mismatch(&want, &render(song, &declared(song), scope, beats, block)).map(|d| format!("{what}: {d}"))
    })
}

// ---- 検査 ----

/// 配線の形ごとの曲。
fn scenes(dir: &Path) -> Vec<(&'static str, Song)> {
    let mut out = Vec::new();
    let mut scene = |name: &'static str, build: &dyn Fn(&mut Scene)| {
        let mut s = Scene::new(dir);
        build(&mut s);
        s.song.enforce_edit_invariants();
        out.push((name, s.song));
    };
    scene("鍵を受ける FX を挿した楽器", &|s| {
        let kick = s.audio_track(vec![fx(300)]);
        s.note_track(vec![synth(0), keyed(FX, 0, AudioTap::post_fader(kick))]);
    });
    scene("鍵を受ける楽器", &|s| {
        let kick = s.audio_track(vec![fx(300)]);
        s.note_track(vec![keyed(SYNTH, 50, AudioTap::post_fader(kick))]);
    });
    scene("鍵を受ける内蔵の Comp", &|s| {
        let kick = s.note_track(vec![synth(300)]);
        s.audio_track(vec![latent_filter(), comp(track_tap(kick, TapPoint::PostFx)), fx(20)]);
    });
    scene("遅れる FX の後ろの楽器", &|s| {
        let t = s.audio_track(vec![fx(300), latent_filter(), synth(40)]);
        s.play_notes(t);
    });
    scene("遅れる MIDI FX の後ろの楽器", &|s| {
        let t = s.audio_track(vec![note_fx(200), synth(0), half_mix(fx(1_500))]);
        s.play_notes(t);
    });
    scene("音声入力も持つ楽器と焼いた音", &|s| {
        let hybrid = PluginInstance { hybrid_instrument: true, ..plugin(HYBRID, 100) };
        let t = s.audio_track(vec![fx(300), Device::Plugin(hybrid), fx(20)]);
        s.play_notes(t);
        s.play(t, s.baked);
    });
    scene("リターンへの送り", &|s| {
        let ret = s.track(vec![fx(40)]);
        let (late, early) = (s.audio_track(vec![fx(300)]), s.note_track(vec![synth(0)]));
        s.send(late, ret, SendMode::PostFader);
        s.send(early, ret, SendMode::PreFader);
    });
    scene("音量がオートメーションで動く送り", &|s| {
        let ret = s.track(vec![]);
        let (late, early) = (s.audio_track(vec![fx(1_500)]), s.audio_track(vec![]));
        s.send(late, ret, SendMode::PostFader);
        s.send(early, ret, SendMode::PostFader);
        s.fade_in_send(early, 1);
    });
    scene("グループへの送り", &|s| {
        let group = s.track(vec![fx(40)]);
        let (child, other) = (s.audio_track(vec![fx(300)]), s.note_track(vec![synth(0)]));
        s.group(group, &[child]);
        s.send(other, group, SendMode::PostFader);
    });
    scene("バスに挿した鍵", &|s| {
        let kick = s.audio_track(vec![fx(300)]);
        let group = s.track(vec![fx(20), keyed(FX, 0, AudioTap::post_fader(kick)), fx(10)]);
        let child = s.note_track(vec![synth(0)]);
        s.group(group, &[child]);
    });
    scene("自分の Pre-FX を読む鍵", &|s| {
        let t = s.note_track(vec![]);
        s.edit(t).devices = vec![synth(20), fx(300), keyed(FX, 0, track_tap(t, TapPoint::PreFx))];
    });
    scene("自分の chain を読む鍵", &|s| {
        let split = parallel(vec![vec![fx(100)], vec![]]);
        let key = keyed(FX, 0, chain_tap(&split, 1, TapPoint::PostFader));
        s.note_track(vec![synth(0), split, fx(30), key]);
    });
    for (name, point) in [
        ("別のトラックの chain の入力を読む鍵", TapPoint::PreFx),
        ("別のトラックの chain の FX の後を読む鍵", TapPoint::PostFx),
        ("別のトラックの chain のフェーダーの後を読む鍵", TapPoint::PostFader),
    ] {
        scene(name, &|s| {
            let split = parallel(vec![vec![fx(300)], vec![fx(10)]]);
            let key = keyed(FX, 0, chain_tap(&split, 1, point));
            s.audio_track(vec![fx(50), split]);
            s.note_track(vec![synth(0), key]);
        });
    }
    scene("MIDI FX を入れた Parallel", &|s| {
        let t = s.audio_track(vec![parallel(vec![vec![note_fx(200), fx(10)], vec![fx(1_100)], vec![]]), synth(10)]);
        s.play_notes(t);
    });
    scene("入れ子の Parallel", &|s| {
        let inner = parallel(vec![vec![fx(70)], vec![synth(5), half_mix(fx(0))]]);
        let outer = parallel(vec![vec![fx(20), inner], vec![synth(1_100)], vec![]]);
        let t = s.audio_track(vec![fx(30), half_mix(outer), synth(10)]);
        s.play_notes(t);
    });
    scene("楽器兼グループ", &|s| {
        let (drums, snare, hat) = (s.track(vec![]), s.track(vec![fx(300)]), s.track(vec![]));
        s.edit(drums).devices = vec![multi_out(100, &[None, Some(snare), Some(hat)]), fx(20)];
        s.group(drums, &[snare, hat]);
        s.play_notes(drums);
    });
    scene("全部を子へ出す楽器兼グループ", &|s| {
        let kick = s.audio_track(vec![fx(500)]);
        let (drums, snare, hat) = (s.track(vec![]), s.track(vec![fx(300)]), s.track(vec![]));
        let Device::Plugin(kit) = multi_out(100, &[Some(snare), Some(hat)]) else { unreachable!() };
        let kit = PluginInstance { ports: HYBRID, hybrid_instrument: true, ..kit };
        s.edit(drums).devices = vec![Device::Plugin(kit), keyed(FX, 20, AudioTap::post_fader(kick))];
        s.group(drums, &[snare, hat]);
        s.play_notes(drums);
        s.play(drums, s.baked);
    });
    scene("グループの外へ出すパラアウト", &|s| {
        let out = s.track(vec![fx(10)]);
        let other = s.audio_track(vec![]);
        s.send(other, out, SendMode::PostFader);
        s.note_track(vec![fx(60), multi_out(300, &[None, Some(out)]), fx(50)]);
    });
    scene("マスターの鍵", &|s| {
        let kick = s.audio_track(vec![fx(300)]);
        s.note_track(vec![synth(1_200)]);
        s.song.master_fx_chain = vec![fx(30), keyed(FX, 0, AudioTap::post_fader(kick)), fx(10)];
    });
    scene("バイパス中の device", &|s| {
        let kick = s.audio_track(vec![bypassed(fx(300)), fx(20)]);
        let silent = bypassed(keyed(FX, 700, AudioTap::post_fader(kick)));
        s.note_track(vec![bypassed(note_fx(90)), synth(0), bypassed(parallel(vec![vec![fx(80)]])), silent]);
    });
    out
}

/// でたらめに組む曲。音は先に作った所から後の所へだけ流すので、1 ブロック遅れになる輪は出来ない。
struct Dealer {
    seed: u64,
    scene: Scene,
    /// ここまでに出来た音 (これから作る device の鍵に読める)。
    taps: Vec<AudioTap>,
}

impl Dealer {
    /// 曲と、それを描く scope。
    fn song(dir: &Path, seed: u64) -> (Song, RenderScope) {
        let mut d = Self { seed, scene: Scene::new(dir), taps: Vec::new() };
        // どの曲も必ず鳴る。
        let first = d.scene.audio_track(vec![]);
        d.finish(first);
        for _ in 0..2 + d.roll(5) {
            match d.roll(6) {
                0..=2 => d.leaf(),
                3 => d.bus(false),
                4 => d.bus(true),
                _ => d.kit(),
            }
        }
        d.scene.song.master_fx_chain = d.devices(0);
        let mut song = std::mem::take(&mut d.scene.song);
        for i in (1..song.tracks.len()).rev() {
            d.seed = common::modulators::reseed(d.seed);
            song.tracks.swap(i, (d.seed % (i as u64 + 1)) as usize);
        }
        song.enforce_edit_invariants();
        let sources = RenderScope::Sources { through_instrument: d.chance(50) };
        (song, d.pick(&[RenderScope::Mix, RenderScope::Mix, RenderScope::PostFx, sources]))
    }

    fn roll(&mut self, n: u64) -> u64 {
        self.seed = common::modulators::reseed(self.seed);
        self.seed % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.roll(100) < percent
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.roll(from.len() as u64) as usize]
    }

    /// トラック `id` の音が出来た。
    fn finish(&mut self, id: u32) {
        self.taps.extend([TapPoint::PreFx, TapPoint::PostFx, TapPoint::PostFader].map(|p| track_tap(id, p)));
    }

    fn devices(&mut self, depth: u32) -> Vec<Device> {
        (0..self.roll(4)).map(|_| self.device(depth)).collect()
    }

    fn device(&mut self, depth: u32) -> Device {
        let latency = self.pick(&[0, 0, 0, 1, 64, 300, 1_024, 1_500]);
        let key = (!self.taps.is_empty() && self.chance(40)).then(|| {
            let i = self.roll(self.taps.len() as u64);
            self.taps[i as usize]
        });
        let ports = self.pick(&[FX, FX, SYNTH, SYNTH, HYBRID, NOTE_FX]);
        let mut device = match (self.roll(10), key) {
            (0..=1, Some(tap)) => comp(tap),
            (2..=4, _) if depth < 2 => self.split(depth),
            (_, Some(tap)) => keyed(ports, latency, tap),
            (_, None) => Device::Plugin(plugin(ports, latency)),
        };
        if self.chance(15) {
            device = half_mix(device);
        }
        if self.chance(10) {
            device = bypassed(device);
        }
        device
    }

    fn split(&mut self, depth: u32) -> Device {
        let chains = 1 + self.roll(3);
        let chains: Vec<ParallelChain> = (0..chains)
            .map(|k| {
                let id = next_id();
                let tap = |point| AudioTap::new(TapSource::Chain(id), point);
                self.taps.push(tap(TapPoint::PreFx));
                let devices = self.devices(depth + 1);
                self.taps.extend([tap(TapPoint::PostFx), tap(TapPoint::PostFader)]);
                ParallelChain { id, devices, gain: self.pick(&[1.0, 0.5]), muted: k > 0 && self.chance(10), ..ParallelChain::new("") }
            })
            .collect();
        let active_chain = chains[0].id;
        let split = self.pick(&[Split::None, Split::None, Split::MidSide, Split::Selector { active_chain, fade_ms: 5.0 }]);
        Device::Parallel(Parallel { id: next_id(), chains, split, ..Parallel::new() })
    }

    /// クリップを鳴らすトラック。パラアウトをグループの外のトラックへ流すこともある。
    fn leaf(&mut self) {
        let out = self.chance(30).then(|| self.scene.track(vec![]));
        let t = self.scene.track(vec![]);
        self.taps.push(track_tap(t, TapPoint::PreFx));
        let mut devices = self.devices(0);
        if out.is_some() {
            devices.push(multi_out(300, &[None, out]));
            devices.extend(self.devices(0));
        }
        self.fill(t, devices);
        if self.chance(70) {
            self.scene.play_notes(t);
        }
        if self.chance(50) {
            self.scene.play(t, self.scene.audio);
        }
        if self.chance(30) {
            self.scene.play(t, self.scene.baked);
        }
        self.finish(t);
        if let Some(out) = out {
            self.sends_to(out);
            let devices = self.devices(0);
            self.fill(out, devices);
            self.finish(out);
        }
    }

    fn fill(&mut self, id: u32, devices: Vec<Device>) {
        self.scene.edit(id).devices = devices;
    }

    /// 先に作ったトラックからの送り。
    fn sends_to(&mut self, to: u32) {
        let from: Vec<u32> = self.scene.song.tracks.iter().map(|t| t.id).filter(|&t| self.taps.contains(&track_tap(t, TapPoint::PostFx))).collect();
        for _ in 0..1 + self.roll(2) {
            let mode = self.pick(&[SendMode::PostFader, SendMode::PreFader]);
            let from = self.pick(&from);
            self.scene.send(from, to, mode);
        }
    }

    /// リターン、または先に作ったトラックを集めるグループ。
    fn bus(&mut self, group: bool) {
        let t = self.scene.track(vec![]);
        self.taps.push(track_tap(t, TapPoint::PreFx));
        if group {
            let loose: Vec<u32> = self.scene.song.tracks.iter().filter(|c| c.parent_group_id.is_none() && c.id != t).map(|c| c.id).collect();
            for _ in 0..1 + self.roll(2) {
                let child = self.pick(&loose);
                self.scene.group(t, &[child]);
            }
        }
        if !group || self.chance(50) {
            self.sends_to(t);
        }
        let devices = self.devices(0);
        self.fill(t, devices);
        self.finish(t);
    }

    /// 楽器兼グループ。楽器までの段の音は、子から見ると親の音なので鍵にしない。
    fn kit(&mut self) {
        let drums = self.scene.track(vec![]);
        let outer = self.taps.len();
        let mut devices = self.devices(0);
        let prefix = self.taps.split_off(outer);
        let parts = [self.scene.track(vec![]), self.scene.track(vec![])];
        let main = self.chance(40);
        let latency = self.pick(&[0, 300]);
        let routes = [main.then_some(parts[0]), Some(parts[1]), (!main).then_some(parts[0])];
        devices.push(multi_out(latency, &routes));
        for part in parts {
            if self.chance(30) {
                self.sends_to(part);
            }
            self.taps.push(track_tap(part, TapPoint::PreFx));
            let devices = self.devices(0);
            self.fill(part, devices);
            self.finish(part);
        }
        self.scene.group(drums, &parts);
        self.taps.extend(prefix);
        self.taps.push(track_tap(drums, TapPoint::PreFx));
        devices.extend(self.devices(0));
        self.fill(drums, devices);
        self.scene.play_notes(drums);
        if self.chance(40) {
            self.scene.play(drums, self.scene.baked);
        }
        self.finish(drums);
    }
}

#[test]
fn 遅れを申告する_device_を挿しても音は変わらない() {
    let dir = bounce_temp_dir("pdc_scenes");
    let wrong: Vec<String> = scenes(&dir)
        .iter()
        .filter_map(|(name, song)| first_difference(song, RenderScope::Mix, 2.0).map(|d| format!("{name} — {d}")))
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// レーンと変調で動くつまみは、そこを流れる音と一緒に遅れる。
#[test]
fn 遅れを申告する_device_を挿しても_動くつまみは同じ音に掛かる() {
    let dir = bounce_temp_dir("pdc_animated");
    let wrong: Vec<String> = scenes(&dir)
        .iter()
        .filter_map(|(name, song)| first_difference(&animated(song), RenderScope::Mix, 2.0).map(|d| format!("{name} — {d}")))
        .collect();
    assert!(wrong.is_empty(), "{} 曲\n{}", wrong.len(), wrong.join("\n"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 別のトラックの音量で動く変調 (ダッキング) は、聴く音と掛かる音の遅れの差だけ待つ。聴く音の方が遅ければ、待たずに効く。
#[test]
fn ダッキングは聴く音に合わせて掛かる() {
    let dir = bounce_temp_dir("pdc_duck");
    // (聴くトラックの遅れ, 掛かるトラックの遅れ)。follower の値は刻み (64 サンプル) ごとに読むので、聴く側はその倍数。
    let duck = |heard: u32, ducked: u32, by_depth: bool| {
        let mut s = Scene::new(&dir);
        let kick = s.note_track(vec![synth(heard)]);
        let pad = s.audio_track(vec![fx(ducked)]);
        let kind = ModSourceKind::EnvelopeFollower { tap: Some(AudioTap::post_fader(kick)), follower: FollowerConfig::default() };
        s.song.mod_sources.push(ModSource { id: 1, owner_track_id: pad, color: [0.0; 3], kind, enabled: true });
        let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
        let mut route = |id, target, source_id, depth| {
            s.edit(pad).mod_routings.push(ModRouting { id, target, source_id, depth, polarity: Polarity::Unipolar, enabled: true });
        };
        if by_depth {
            // LFO が音量を揺らす深さを、follower が動かす。
            route(2, target, 2, 0.0);
            route(1, AutomationTarget::ModRoutingDepth { routing_id: 2 }, 1, -0.9);
            let kind = ModSourceKind::Lfo(LfoConfig { rate: ModRate { mode: ModRateMode::Free, hz: 5.0, ..ModRate::default() }, ..LfoConfig::default() });
            // 止めてあるソースとクリップの無いレーンは、深さを動かさない。
            for (id, enabled) in [(2, true), (3, false)] {
                s.song.mod_sources.push(ModSource { id, owner_track_id: pad, color: [0.0; 3], kind: kind.clone(), enabled });
            }
            let depth = AutomationTarget::ModRoutingDepth { routing_id: 2 };
            s.edit(pad).mod_routings.push(ModRouting { id: 3, target: depth.clone(), source_id: 3, depth: 0.5, polarity: Polarity::Unipolar, enabled: true });
            s.edit(pad).automation_lanes.push(AutomationLane { id: 1, ..AutomationLane::new(depth, 0.0) });
        } else {
            route(1, target, 1, -0.9);
        }
        s.song.enforce_edit_invariants();
        s.song
    };
    for by_depth in [false, true] {
        let song = duck(0, 0, by_depth);
        let want = render(&song, &declared(&song), RenderScope::Mix, 1.0, MAX_FRAMES);
        let mut off = song.clone();
        off.tracks.iter_mut().for_each(|t| t.mod_routings.clear());
        let dry = render(&off, &declared(&off), RenderScope::Mix, 1.0, MAX_FRAMES);
        assert!(mismatch(&dry, &want).is_some(), "前提: 音量が下がっている");
        for (heard, ducked) in [(0, 300), (640, 640), (320, 1_500)] {
            let song = duck(heard, ducked, by_depth);
            let got = render(&song, &declared(&song), RenderScope::Mix, 1.0, MAX_FRAMES);
            assert_eq!(mismatch(&want, &got), None, "聴く音の遅れ {heard} / 掛かる音の遅れ {ducked} / 深さを動かす {by_depth}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// クロスオーバーの係数は、動き始めから 16 サンプルごとに組み直すので、遅れもその倍数にして、止まらない範囲で動かす。
#[test]
fn クロスオーバーの周波数も通る音に合わせて動く() {
    let dir = bounce_temp_dir("pdc_bands");
    let bands = |latency: u32| {
        let mut s = Scene::new(&dir);
        let chains = [0.2, 1.0, 0.5].map(|gain| ParallelChain { id: next_id(), gain, ..ParallelChain::new("") }).to_vec();
        let parallel_id = next_id();
        let split = Parallel { id: parallel_id, chains, split: Split::DEFAULT_FREQUENCY3, ..Parallel::new() };
        let t = s.audio_track(vec![fx(latency), Device::Parallel(split)]);
        let kind = ModSourceKind::Lfo(LfoConfig { rate: ModRate { mode: ModRateMode::Free, hz: 5.0, ..ModRate::default() }, ..LfoConfig::default() });
        s.song.mod_sources.push(ModSource { id: 1, owner_track_id: t, color: [0.0; 3], kind, enabled: true });
        for (id, edge) in [(1, SplitEdge::LowMid), (2, SplitEdge::MidHigh)] {
            let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::ParallelSplitFreq { parallel_id, edge });
            s.edit(t).mod_routings.push(ModRouting { id, target, source_id: 1, depth: 0.1, polarity: Polarity::Bipolar, enabled: true });
        }
        s.song.enforce_edit_invariants();
        s.song
    };
    let render = |song: &Song| render(song, &declared(song), RenderScope::Mix, 1.0, MAX_FRAMES);
    let want = render(&bands(0));
    let mut still = bands(0);
    still.tracks.iter_mut().for_each(|t| t.mod_routings.clear());
    assert!(mismatch(&render(&still), &want).is_some(), "前提: 音が変わっている");
    assert_eq!(mismatch(&want, &render(&bands(640))), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn でたらめに組んだ曲でも遅れは音に出ない() {
    dealt_songs_ignore_latency("pdc_dealt", Song::clone);
}

#[test]
fn でたらめに組んだ曲の_動くつまみも同じ音に掛かる() {
    dealt_songs_ignore_latency("pdc_dealt_animated", animated);
}

/// でたらめに組んだ曲を `edit` で直して、遅れが音に出ないことを確かめる。
fn dealt_songs_ignore_latency(name: &str, edit: fn(&Song) -> Song) {
    const LANES: u64 = 4;
    let lane = |k: u64| {
        let dir = bounce_temp_dir(&format!("{name}_{k}"));
        let check = |seed| {
            let (song, scope) = Dealer::song(&dir, seed);
            first_difference(&edit(&song), scope, 1.9).map(|d| format!("{seed} ({scope:?}) — {d}"))
        };
        let wrong: Vec<String> = (0..30).filter_map(|i| check(i * LANES + k)).collect();
        let _ = std::fs::remove_dir_all(&dir);
        wrong
    };
    let wrong: Vec<String> = std::thread::scope(|s| {
        let lanes: Vec<_> = (0..LANES).map(|k| s.spawn(move || lane(k))).collect();
        lanes.into_iter().flat_map(|l| l.join().expect("lane")).collect()
    });
    assert!(wrong.is_empty(), "{} 曲\n{}", wrong.len(), wrong.join("\n"));
}

/// chain が 1 本だけで中身の無い Parallel は、どこに挟んでも素通し。
#[test]
fn 素通しの_parallel_をどこに挟んでも音は変わらない() {
    /// 前から `at` 番目の隙間に挟む (隙間が足りなければ、残りの数を返す)。
    fn insert(devices: &mut Vec<Device>, mut at: usize) -> Option<usize> {
        for i in 0..=devices.len() {
            if at == 0 {
                devices.insert(i, parallel(vec![vec![]]));
                return None;
            }
            at -= 1;
            if let Some(Device::Parallel(r)) = devices.get_mut(i) {
                for c in &mut r.chains {
                    at = insert(&mut c.devices, at)?;
                }
            }
        }
        Some(at)
    }
    let dir = bounce_temp_dir("pdc_pass_through");
    let mut wrong = Vec::new();
    for (name, song) in scenes(&dir) {
        let want = render(&song, &declared(&song), RenderScope::Mix, 2.0, MAX_FRAMES);
        for t in 0..song.tracks.len() {
            for at in 0.. {
                let mut song = song.clone();
                if insert(&mut song.tracks[t].devices, at).is_some() {
                    break;
                }
                let got = render(&song, &declared(&song), RenderScope::Mix, 2.0, MAX_FRAMES);
                wrong.extend(mismatch(&want, &got).map(|d| format!("{name} (トラック {t} の {at} 番目) — {d}")));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 自分のトラックを Post-FX / Post-Fader で聴く内蔵 Comp の入る曲を開くと、その入力が外れ、音は変わらない。Pre-FX と、
/// Parallel の chain を聴く入力は残る。
#[test]
fn 聴けないサイドチェインは開いたときに外れて音は変わらない() {
    let dir = bounce_temp_dir("self_tap");
    let split = parallel(vec![vec![], vec![]]);
    let chain = chain_tap(&split, 0, TapPoint::PostFader);
    type Tap = fn(u32, AudioTap) -> AudioTap;
    let song = |tap: Tap| {
        let mut s = Scene::new(&dir);
        let t = s.audio_track(vec![]);
        // 前の Comp が音を下げるので、Pre-FX を聴くのと自分に入る音で効くのとは違う音になる。
        s.edit(t).devices = vec![comp(track_tap(t, TapPoint::PreFx)), split.clone(), comp(tap(t, chain))];
        s.song
    };
    let heard = |song: &Song, k: usize| match &song.tracks[0].devices[k] {
        Device::Native(n) => n.aux_input.map(|r| r.tap),
        _ => panic!("Comp ではない"),
    };
    let play = |song: &Song| render(song, &DeviceLatencies::new(), RenderScope::Mix, 1.0, MAX_FRAMES);
    let cases: [(Tap, bool); 4] = [
        (|t, _| track_tap(t, TapPoint::PostFader), false),
        (|t, _| track_tap(t, TapPoint::PostFx), false),
        (|t, _| track_tap(t, TapPoint::PreFx), true),
        (|_, chain| chain, true),
    ];
    let mut sounds = Vec::new();
    for (tap, stays) in cases {
        let mut song = song(tap);
        let (before, was) = (play(&song), heard(&song, 2));
        song.normalize_after_load().expect("開ける");
        let at = song.tracks[0].devices.iter().rposition(|d| matches!(d, Device::Native(n) if n.aux_input == was.map(|tap| AuxInputRoute { tap })));
        assert_eq!(at.is_some_and(|k| k >= 2), stays, "{was:?}");
        assert_eq!(mismatch(&before, &play(&song)), None, "{was:?}");
        sounds.push(before);
    }
    assert!(mismatch(&sounds[0], &sounds[2]).is_some(), "前提: Pre-FX を聴くと違う音になる");
    let _ = std::fs::remove_dir_all(&dir);
}

/// ノート起点の変調 (ADSR と、ノートで始まる LFO) は、ブロックの長さに依らず同じ所で動き、遅れのある所でも音に合う。
/// 鳴らないノート (ミュート・確率 0) は起点にならない。
#[test]
fn ノートで動くつまみはブロックの長さに依らない() {
    let dir = bounce_temp_dir("note_mod");
    // 40 ms のノートを 50 ms ごと。`silent` = 間に鳴らないノートを挟む。
    let song = |silent: bool| {
        let mut s = Scene::new(&dir);
        let heard = s.audio_track(vec![latent_filter()]);
        let notes = s.track(vec![]);
        let mut midi = MidiContent::default();
        for k in 0..24 {
            let (at, sounds) = (0.05 * f64::from(k), k % 2 == 0);
            if sounds || silent {
                let (id, muted) = (midi.alloc_note_id(), !sounds && k % 4 == 1);
                let probability = if sounds || muted { common::model::FULL_NOTE_PROBABILITY } else { 0 };
                let duration_beats = if sounds { 0.08 } else { 0.01 };
                midi.notes.push(Note { id, start_beat: at + 0.0003, duration_beats, pitch: 60, velocity: 100, lyric: None, muted, probability });
            }
        }
        let content = s.song.alloc_content(ClipContent::Midi(midi), String::new());
        s.song.place_clip(notes, Clip { length_beats: 1.4, content_id: content, ..Clip::default() });
        let adsr = common::model::AdsrConfig { attack_ms: 200.0, decay_ms: 10.0, sustain: 1.0, release_ms: 10.0 };
        let rate = ModRate { mode: ModRateMode::Free, hz: 7.0, ..ModRate::default() };
        let lfo = LfoConfig { rate, retrigger: common::model::RetriggerMode::Note, ..LfoConfig::default() };
        for (id, kind) in [(1, ModSourceKind::Adsr(adsr)), (2, ModSourceKind::Lfo(lfo))] {
            s.song.mod_sources.push(ModSource { id, owner_track_id: notes, color: [0.0; 3], kind, enabled: true });
        }
        s.song.enforce_edit_invariants();
        (s.song, heard)
    };
    let moved = |silent: bool, routes: &[(u32, TrackBuiltinParam, f32)]| {
        let (mut song, heard) = song(silent);
        let track = song.track_by_id_mut(heard).expect("track");
        track.mod_routings.extend(routes.iter().map(|&(source_id, param, depth)| ModRouting {
            id: source_id,
            target: AutomationTarget::TrackBuiltin(param),
            source_id,
            depth,
            polarity: Polarity::Unipolar,
            enabled: true,
        }));
        song
    };
    let play = |song: &Song, block| render(song, &declared(song), RenderScope::Mix, 1.2, block);
    let both = moved(true, &[(1, TrackBuiltinParam::Pan, 0.5), (2, TrackBuiltinParam::Volume, -0.4)]);
    let want = play(&both, 1024);
    for block in [32, 64, 128, 208, 256, 512] {
        assert_eq!(mismatch(&want, &play(&both, block)), None, "{block} サンプルずつ");
    }
    assert_eq!(mismatch(&render(&without_latency(&both), &DeviceLatencies::new(), RenderScope::Mix, 1.2, 1024), &want), None, "遅れ");
    let sounding = moved(false, &[(1, TrackBuiltinParam::Pan, 0.5), (2, TrackBuiltinParam::Volume, -0.4)]);
    assert_eq!(mismatch(&want, &play(&sounding, 1024)), None, "鳴らないノート");

    // Attack 200 ms のうち 40 ms で離すので、値 (= Pan) は 0.2 まで。
    let (dry, wet) = (play(&moved(false, &[]), 1024), play(&moved(false, &[(1, TrackBuiltinParam::Pan, 0.5)]), 1024));
    let gain = |pan: f32| common::audio_render::pan_gains(pan).0 / common::audio_render::pan_gains(0.0).0;
    let low = dry.l.iter().zip(&wet.l).filter(|(d, _)| d.abs() > 0.05).map(|(d, w)| w / d).fold(f32::MAX, f32::min);
    assert!(low < gain(0.18) && low > gain(0.22), "山が 0.2 でない (音量の比 {low})");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 走らない楽器の aux 出力には、最後に鳴らした音が残っている。
#[test]
fn バイパスした楽器のパラアウトは黙る() {
    let dir = bounce_temp_dir("pdc_bypassed_kit");
    let mut s = Scene::new(&dir);
    let out = s.track(vec![]);
    let Device::Plugin(kit) = multi_out(0, &[None, Some(out)]) else { unreachable!() };
    let source = s.audio_track(vec![Device::Plugin(PluginInstance { ports: HYBRID, ..kit })]);
    s.edit(source).volume = 0.0;
    s.song.enforce_edit_invariants();
    let host = Host::start(&s.song, &DeviceLatencies::new());
    assert!(peak(&host.render(&s.song, RenderScope::Mix, 0.5, MAX_FRAMES)) > 0.01, "前提: 鳴っている");
    s.song.for_each_plugin_mut(&mut |p| p.bypassed = true);
    assert_eq!(peak(&host.render(&s.song, RenderScope::Mix, 0.5, MAX_FRAMES)), 0.0);
    let _ = std::fs::remove_dir_all(&dir);
}
