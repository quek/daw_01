//! ブラウザの試聴: 音源のプリセットを読み込み、1 音だけ鳴らした WAV を作る (`--audition` のプロセス)。
//!
//! 曲に載っているプラグインとは関わらない。落ちても固まっても曲に響かないように、daw_gui が別のプロセスとして起こし、見切りも
//! daw_gui が付ける (`daw_gui::plugin_audition`)。頼みは 1 つずつ順に片付ける。
//!
//! インスタンスは音ごとに新しく作る: 前のプリセットの値や余韻が混ざらず、曲へ入れたときと同じ音になる。時間のかかる DSO の
//! 読み込みは、直前のプラグインの分を残しておく。

use std::any::Any;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use common::plugin_format::PluginFormat;
use common::plugin_preset::{AUDITION_MARK, AuditionDone, AuditionError, AuditionRequest};
use common::process_data::RowTransport;
use common::protocol::RenderMode;

use crate::audio_thread::as_audio_thread;
use crate::loop_wake::{Inbox, Wake};
use crate::module_cache::ModuleCache;
use crate::os_loop::pump_os;
use crate::plugin_instance::{
    AudioProcessorHalf, HostCallbacks, IdleRate, LoadAudioFormat, LoadedPlugin, MIN_BLOCK_FRAMES, NoteTransition, TimedNoteEvent,
    TransportContext, load_plugin,
};
use crate::{clean_state, loop_wake, run_loop, scan_worker, teardown_plugin};

pub(crate) const SAMPLE_RATE: u32 = 48_000;
pub(crate) const BLOCK: usize = 512;
/// 聞こえなくなったとみなす大きさ。
const SILENT: f32 = 2e-4;
/// 試聴する音の強さ。
const VELOCITY: f64 = 0.8;

/// 1 音の長さ (frame)。
#[derive(Clone, Copy)]
pub(crate) struct Lengths {
    /// 押している長さ。
    pub held: usize,
    /// 余韻も入れた長さの上限。
    pub longest: usize,
    /// 離した後、無音がこれだけ続いたら終わる。ディレイの繰り返しの間より長く取る。
    pub quiet: usize,
}

/// ゆっくり立ち上がるパッドやアルペジオが分かる長さ。
const PRESET: Lengths = Lengths { held: SAMPLE_RATE as usize * 2, longest: SAMPLE_RATE as usize * 6, quiet: SAMPLE_RATE as usize };
/// 音が出るまで待つ長さ。サンプルを裏で読む音源は、読み終わるまで無音を返す。
const PATIENCE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_millis(200);
/// 鳴らす前に、プラグインが自分宛てに積んだ仕事を片付けさせる長さ。
const SETTLE: Duration = Duration::from_millis(20);
/// プラグインの頼みを聞いて動かし直す回数の上限。
const MAX_RESTARTS: usize = 3;

/// 1 音を録る。`play` は、始まりの位置 (frame) と、その block のノートを受け取り、`channels` 本を交互に並べて `BLOCK` frame
/// 書く。頭の `skip` frame (プラグインの遅れ) は捨てる。余韻が消えたら `longest` まで待たずに、消えた所で終わる。
pub(crate) fn record(
    key: u8,
    lengths: Lengths,
    channels: usize,
    skip: usize,
    mut play: impl FnMut(usize, &[TimedNoteEvent], &mut [f32]) -> Result<()>,
) -> Result<Vec<f32>> {
    let note_id = 0;
    let mut out = vec![0.0; (skip + lengths.longest).next_multiple_of(BLOCK) * channels];
    let mut end = out.len();
    // 離した後の無音が始まった所。
    let mut faded = None;
    for (i, block) in out.chunks_mut(BLOCK * channels).enumerate() {
        let at = i * BLOCK;
        let event = if at == 0 {
            Some(NoteTransition::On { note_id, key, velocity: VELOCITY })
        } else {
            (at..at + BLOCK).contains(&lengths.held).then_some(NoteTransition::Off { note_id, key })
        };
        let notes: Vec<_> = event.map(|event| TimedNoteEvent { time: 0, event }).into_iter().collect();
        play(at, &notes, block)?;
        faded = faded.filter(|_| is_silent(block)).or_else(|| (at > lengths.held + skip && is_silent(block)).then_some(at));
        if let Some(from) = faded
            && at + BLOCK - from >= lengths.quiet
        {
            end = from * channels;
            break;
        }
    }
    out.truncate(end);
    out.drain(..skip * channels);
    Ok(out)
}

fn is_silent(sound: &[f32]) -> bool {
    sound.iter().all(|s| s.abs() < SILENT)
}

/// 書き終えてから `path` に置く。`request` は書きかけのファイルの名前に使う (同じ音を続けて頼まれても、2 本で 1 つのファイルへ
/// 書かない)。
pub(crate) fn save(path: &Path, request: u64, channels: u16, sound: &[f32]) -> Result<()> {
    let part = path.with_extension(format!("{request}.part"));
    let spec = hound::WavSpec { channels, sample_rate: SAMPLE_RATE, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut wav = hound::WavWriter::create(&part, spec)?;
    for s in sound {
        wav.write_sample(*s)?;
    }
    wav.finalize()?;
    Ok(std::fs::rename(&part, path)?)
}

/// [`common::plugin_preset::AUDITION_MODE`] のプロセスの中身。呼んだスレッドがプラグインの main thread になる。
pub(crate) fn serve() -> Result<()> {
    let (wake, inbox) = loop_wake::pair()?;
    let (tx, rx) = mpsc::channel();
    let mut parent = scan_worker::take_stdin()?;
    let told = wake.clone();
    std::thread::Builder::new().name("audition-requests".into()).spawn(move || {
        let mut line = String::new();
        while matches!(parent.read_line(&mut line), Ok(1..)) {
            match serde_json::from_str::<AuditionRequest>(&line) {
                Ok(request) => _ = tx.send(request),
                Err(e) => tracing::error!(error = %e, "unreadable audition request"),
            }
            told.wake();
            line.clear();
        }
        drop(tx);
        told.wake();
    })?;
    let _run_loop = run_loop::enter();
    let mut host = Host { modules: ModuleCache::default(), kept: None, inbox, wake, rx, newer: None };
    loop {
        match host.next() {
            Ok(request) => {
                let error = host.audition(&request).err();
                answer(&AuditionDone { request: request.request, error })?;
            }
            Err(mpsc::TryRecvError::Empty) => pump_os(Some(&host.inbox), None),
            Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
        }
    }
}

fn answer(done: &AuditionDone) -> Result<()> {
    // プラグインが改行で終わらない物を書いていても、行の頭から始める。ほかのスレッドが間に書かないように、1 度に書く。
    let line = format!("\n{AUDITION_MARK}{}\n", serde_json::to_string(done)?);
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(line.as_bytes())?;
    Ok(stdout.flush()?)
}

/// プラグインからの頼み。
#[derive(Default)]
struct Asks {
    main_thread: AtomicBool,
    restart: AtomicBool,
}

struct Host {
    modules: ModuleCache,
    /// 直前のプラグインの DSO。持っている間は読み直さない。
    kept: Option<(PathBuf, Box<dyn Any>)>,
    inbox: Inbox,
    wake: Wake,
    rx: mpsc::Receiver<AuditionRequest>,
    /// 作っている間に届いた、いちばん新しい頼み。
    newer: Option<AuditionRequest>,
}

impl Host {
    /// 次に作る物。溜まっていれば、いちばん新しい 1 つ (daw_gui は、ほかの答えを待っていない)。
    fn next(&mut self) -> Result<AuditionRequest, mpsc::TryRecvError> {
        if self.is_overtaken() {
            return self.newer.take().ok_or(mpsc::TryRecvError::Empty);
        }
        self.rx.try_recv()
    }

    fn is_overtaken(&mut self) -> bool {
        self.newer = self.rx.try_iter().last().or(self.newer.take());
        self.newer.is_some()
    }

    fn audition(&mut self, request: &AuditionRequest) -> Result<(), AuditionError> {
        let started = Instant::now();
        let failed = |e: anyhow::Error| AuditionError::Failed(format!("{e:#}"));
        self.keep_module(request).map_err(failed)?;
        let asks = Arc::new(Asks::default());
        let format = LoadAudioFormat { sample_rate: f64::from(SAMPLE_RATE), max_frames: BLOCK as u32 };
        let callbacks = self.callbacks(&asks);
        let mut plugin = load_plugin(&mut self.modules, request.format, &request.path, &request.plugin_id, format, callbacks).map_err(failed)?;
        let sound = self.sound_of(&mut *plugin, &asks, request);
        teardown_plugin(plugin);
        let sound = sound.map_err(failed)?;
        tracing::info!(request = request.request, ms = started.elapsed().as_millis(), frames = sound.len() / 2, "auditioned a preset");
        if is_silent(&sound) {
            return Err(AuditionError::Silent);
        }
        save(&request.out, request.request, 2, &sound).map_err(failed)
    }

    fn keep_module(&mut self, request: &AuditionRequest) -> Result<()> {
        let path = &request.path;
        if self.kept.as_ref().is_some_and(|(kept, _)| kept == path) {
            return Ok(());
        }
        self.kept = None;
        let module: Box<dyn Any> = match request.format {
            PluginFormat::Clap => Box::new(self.modules.clap(path)?),
            PluginFormat::Vst3 => Box::new(self.modules.vst3(path)?),
            PluginFormat::Lv2 => Box::new(self.modules.lv2_world()?),
            PluginFormat::Builtin => anyhow::bail!("builtin plugins have no presets of their own"),
        };
        self.kept = Some((path.clone(), module));
        Ok(())
    }

    fn callbacks(&self, asks: &Arc<Asks>) -> HostCallbacks {
        use vst3::Steinberg::Vst::RestartFlags_ as Flags;
        let on = |ask: fn(&Asks) -> &AtomicBool| {
            let (asks, wake) = (Arc::clone(asks), self.wake.clone());
            move || {
                ask(&asks).store(true, Ordering::Release);
                wake.wake();
            }
        };
        let restart = on(|a| &a.restart);
        HostCallbacks {
            on_request_callback: Arc::new(on(|a| &a.main_thread)),
            on_request_restart: Arc::new(on(|a| &a.restart)),
            on_restart_component: Arc::new(move |flags| {
                if flags & (Flags::kReloadComponent | Flags::kIoChanged | Flags::kLatencyChanged) != 0 {
                    restart();
                }
            }),
            ..HostCallbacks::noop()
        }
    }

    /// 曲へ入れるとき (`PluginHost::set_slot_plugin`) と同じ順で音を整え、鳴らす。音が出なければ、出るまで [`PATIENCE`] だけ待つ
    /// (次の頼みが来たらやめる)。
    fn sound_of(&mut self, plugin: &mut dyn LoadedPlugin, asks: &Asks, request: &AuditionRequest) -> Result<Vec<f32>> {
        plugin.load_preset(&request.addr)?;
        // 実時間より速く回すので、読み込みの間に合わない音を捨てさせない。
        plugin.set_render_mode(RenderMode::Offline);
        let rate = f64::from(SAMPLE_RATE);
        plugin.activate(rate, MIN_BLOCK_FRAMES, BLOCK as u32)?;
        plugin.start_processing()?;
        let deadline = Instant::now() + PATIENCE;
        let mut restarts = 0;
        let mut wait = SETTLE;
        loop {
            self.run_main_thread(plugin, asks, Instant::now() + wait);
            if asks.restart.swap(false, Ordering::AcqRel) && restarts < MAX_RESTARTS {
                restarts += 1;
                clean_state::reactivate(plugin, rate, BLOCK as u32)?;
                continue;
            }
            let sound = self.play(plugin, asks, request)?;
            if !is_silent(&sound) || Instant::now() >= deadline || self.is_overtaken() {
                return Ok(sound);
            }
            clean_state::reactivate(plugin, rate, BLOCK as u32)?;
            wait = RETRY;
        }
    }

    /// 別スレッドで鳴らす間、ここ (プラグインの main thread) はプラグインの仕事を回す。
    fn play(&self, plugin: &mut dyn LoadedPlugin, asks: &Asks, request: &AuditionRequest) -> Result<Vec<f32>> {
        let skip = plugin.query_latency().min(SAMPLE_RATE) as usize;
        let half = plugin.audio_half();
        let (key, bpm, wake) = (request.key, request.bpm, self.wake.clone());
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                // SAFETY: registry に出していないので、audio half に触るのはこのスレッドだけ。終わるまで main half の側も
                // activate などを呼ばない。
                let half = unsafe { half.get() };
                let sound = as_audio_thread(|| record(key, PRESET, 2, skip, |at, notes, out| process(half, at, bpm, notes, out)));
                wake.wake();
                sound
            });
            while !worker.is_finished() {
                self.run_main_thread(plugin, asks, Instant::now() + Duration::from_millis(5));
            }
            worker.join().map_err(|_| anyhow::anyhow!("process() panicked"))?
        })
    }

    /// `until` まで、プラグインのタイマー・fd・`on_main_thread()` を回す。
    fn run_main_thread(&self, plugin: &mut dyn LoadedPlugin, asks: &Asks, until: Instant) {
        loop {
            pump_os(Some(&self.inbox), Some(until));
            if asks.main_thread.swap(false, Ordering::AcqRel) {
                plugin.on_main_thread();
            }
            if plugin.idle_rate() != IdleRate::None {
                plugin.idle();
            }
            if Instant::now() >= until {
                return;
            }
        }
    }
}

/// 1 block 鳴らして、左右を交互に `out` へ。モノラルは両方へ。
fn process(half: &mut dyn AudioProcessorHalf, at: usize, bpm: f64, notes: &[TimedNoteEvent], out: &mut [f32]) -> Result<()> {
    let silence = [0.0; BLOCK];
    let beats = at as f64 / f64::from(SAMPLE_RATE) * bpm / 60.0;
    let transport = TransportContext {
        bpm: bpm as f32,
        sample_rate: SAMPLE_RATE,
        song_pos_beats: beats,
        song_pos_samples: at as i64,
        tsig_num: 4,
        tsig_denom: 4,
        is_playing: true,
        is_looping: false,
        loop_start_beats: 0.0,
        loop_end_beats: 0.0,
        row: RowTransport { pos_beats: beats, ..RowTransport::default() },
        pin_to_song: false,
    };
    anyhow::ensure!(half.process(BLOCK as u32, notes, &[], &[&silence, &silence], &[], &transport)?, "process() failed");
    let left = half.output_buffer(0).context("the plugin has no audio output")?;
    let right = half.output_buffer(1).unwrap_or(left);
    for ((frame, l), r) in out.as_chunks_mut::<2>().0.iter_mut().zip(left).zip(right) {
        // 壊れた値を鳴らさない。
        *frame = [l, r].map(|s| if s.is_finite() { *s } else { 0.0 });
    }
    Ok(())
}
