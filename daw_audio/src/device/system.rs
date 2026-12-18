//! OS 標準のデバイス (cpal。Windows は WASAPI の共有モード、Linux は PipeWire か ALSA — `enumerate::system_host`)。
//!
//! - 出力は選んだデバイス (未選択 = OS の既定)。形式はデバイスの mix format のまま開き、engine の f32 から
//!   変換する (F32 以外も開ける)。サンプルレートは OS が決める。バッファサイズは Linux だけ選べる
//!   ([`buffer_choices`]。PipeWire は stream の `node.latency`、ALSA は period の大きさになる)。Windows の WASAPI
//!   共有モードでは選べない (OS が決める)。
//! - 入力は **別の stream** (時計も別)。入力のコールバックが ring に積み、出力のコールバックが自分のフレーム数
//!   ぶんを取り出す。ずれは捨てる / 無音で埋める (`super::monitor::MonitorInput::take_unsynced`)。入力デバイスの
//!   レートが出力と違うときは開かない (共有モードの入力はデバイスの mix format でしか開けず、こちらで
//!   レート変換はしない)。
//!
//! レイテンシは OS が正確な値を出さないので、動かして見えた大きさからの推定値 ([`SystemDevice::poll`])。
//!
//! **アイドル park の止め方は OS で違う** ([`SystemDevice::set_running`])。Windows (WASAPI) は stream を pause する。
//! Linux は開いた時から stream を動かしたまま ([`settle_realtime`])、コールバックの門を開け閉めする (閉じている間は
//! engine を呼ばずに無音を書く): cpal の ALSA の pause は
//! `snd_pcm_pause` で、WSLg の PulseAudio は出力先が休止した後に pause を解くと音が流れ出さず、サーバーごと応答しなく
//! なる (2026-12-06 に cpal だけで再現 — 1.5 秒の pause は戻り、25 秒では戻らない)。engine から見ればどちらも
//! 「コールバックが来ない」で同じ。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use common::audio_device::{
    AudioChannelInfo, AudioDeviceConfig, AudioDeviceInfo, AudioDriverKind, AudioInputDevice, ChannelRange,
};
use common::process_data::MAX_FRAMES;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SizedSample};

use super::callback::{self, CallbackSlot, OUT_CHANNELS};
use super::input::InputBlock;
use super::monitor::{MonitorFeed, MonitorInput, monitor_pair};
use super::{Change, MetricsCell, OpenCtx, enumerate};
use crate::output_render::StarveProbe;

/// 入力の stream から出力のコールバックへ渡す ring の大きさ (frames)。
const CROSS_RING_FRAMES: usize = 8 * MAX_FRAMES;

/// コールバックが見た大きさ (レイテンシの推定に使う)。0 = まだ来ていない。
#[derive(Default)]
struct Observed {
    /// 出力の最初のコールバックのフレーム数 (WASAPI 共有 + event では endpoint の buffer 全体の大きさ)。
    out_buffer: AtomicU32,
    /// 出力の直近のコールバックのフレーム数。
    out_period: AtomicU32,
    /// 入力のコールバックのフレーム数の最大。
    in_period: AtomicU32,
    /// stream が死んだ (デバイスが抜かれた / 形式が変わった)。
    lost: AtomicBool,
    /// Linux のアイドル park の門 (module doc)。立っている間、コールバックは engine を呼ばず無音を書く / 入力を捨てる。
    gated: AtomicBool,
    output_errors: ErrorTally,
    input_errors: ErrorTally,
    /// Linux: コールバックのスレッドの RT 昇格の結果をまだ待っている stream ([`settle_realtime`]。`RT_*` の bit)。
    /// 0 = 待っていない。
    rt_pending: AtomicU8,
}

pub struct SystemDevice {
    /// 持っている間 stream が生きる。Linux は開いた時に動かしたきり触らない (module doc)。
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    output: cpal::Stream,
    input: Option<cpal::Stream>,
    observed: Arc<Observed>,
    lost_reported: bool,
}

/// 設定の OS 標準のデバイスを開く (まだ鳴らさない。Linux は門を閉じて無音で動かし始める — [`settle_realtime`])。出力が開けなければ `Err` (人が読む理由)。入力だけ
/// 開けなかったときは出力だけで開き、理由を `fallback_reason` に入れる。
pub fn open(config: &AudioDeviceConfig, ctx: &OpenCtx) -> Result<(SystemDevice, AudioDeviceInfo), String> {
    let host = enumerate::system_host();
    let device = match &config.system_output {
        Some(wanted) => enumerate::find_system_device(&host, &wanted.id)
            .ok_or_else(|| format!("出力デバイス「{}」が見つかりません", wanted.name))?,
        None => host.default_output_device().ok_or("出力デバイスがありません")?,
    };
    let name = device_name(&device);
    let supported = device
        .default_output_config()
        .map_err(|e| format!("出力デバイス「{name}」の形式を取得できません: {e}"))?;
    let sample_rate = supported.sample_rate();
    let channels = supported.channels();
    if channels == 0 {
        return Err(format!("出力デバイス「{name}」に出力 ch がありません"));
    }
    // 出力する組。mono のデバイスは L だけを出す。
    let first = config.output_first_channel.unwrap_or(0).min(channels.saturating_sub(2));
    let buffer_sizes = buffer_choices(supported.buffer_size());
    let frames = config.buffer_frames.filter(|f| buffer_sizes.contains(f));
    let observed = Arc::new(Observed::default());

    let (input, input_note) = match open_input(&host, config, sample_rate, frames, &observed) {
        Ok(input) => (input, None),
        Err(note) => (None, Some(note)),
    };
    let (input_stream, input_rx, input_info) = match input {
        Some(i) => (Some(i.stream), Some(i.rx), Some(i.info)),
        None => (None, None, None),
    };

    let side = OutputSide {
        slot: Arc::clone(&ctx.slot),
        metrics: Arc::clone(&ctx.metrics),
        channels: usize::from(channels),
        first: usize::from(first),
        stereo: vec![0.0; MAX_FRAMES * OUT_CHANNELS],
        input: input_rx,
        starve: StarveProbe::new(),
        observed: Arc::clone(&observed),
    };
    tracing::info!(device = %name, sample_rate, channels, ?frames, format = ?supported.sample_format(), "opening output stream");
    let stream_config = with_buffer_size(supported.config(), frames);
    let output = for_each_format!(supported.sample_format(), build_output(&device, stream_config, side, &observed))
        .map_err(|e| format!("出力デバイス「{name}」を開けません: {e}"))?;
    #[cfg(target_os = "linux")]
    settle_realtime(&output, input_stream.as_ref(), &observed, host.id() == cpal::HostId::PipeWire)
        .map_err(|e| format!("出力デバイス「{name}」を動かせません: {e}"))?;

    let info = AudioDeviceInfo {
        driver: AudioDriverKind::System,
        output_name: name,
        input_name: input_info.as_ref().map(|i| i.name.clone()),
        sample_rate,
        // 選んでいなければ WASAPI 共有の既定の周期 (10 ms) を仮に置く。動き出したら実際の値に直す (`poll`)。
        buffer_frames: frames.unwrap_or(sample_rate / 100),
        buffer_sizes,
        output_channels: plain_channels(channels),
        input_channels: input_info.as_ref().map(|i| plain_channels(i.channels)).unwrap_or_default(),
        output_first_channel: first,
        active_inputs: input_info.as_ref().map(|i| i.active).unwrap_or_default(),
        fallback_reason: input_note,
        ..Default::default()
    };
    let device = SystemDevice {
        output,
        input: input_stream,
        observed,
        lost_reported: false,
    };
    Ok((device, info))
}

impl SystemDevice {
    /// コールバックを動かす / 止める (アイドル park と終了)。止め方は OS で違う (module doc)。
    pub fn set_running(&mut self, run: bool) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            self.observed.gated.store(!run, Ordering::Release);
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        // cpal の WASAPI では play / pause は run thread への要求を積むだけ (失敗は error callback へ)。
        if run {
            if let Some(input) = &self.input {
                input.play().map_err(|e| e.to_string())?;
            }
            self.output.play().map_err(|e| e.to_string())
        } else {
            if let Some(input) = &self.input {
                input.pause().map_err(|e| e.to_string())?;
            }
            self.output.pause().map_err(|e| e.to_string())
        }
    }

    /// 動かして見えた大きさを `info` に写す (変わったら [`Change::Info`])。stream が死んでいたら 1 回だけ
    /// [`Change::Lost`]。stream のエラーをログに出すのもここ ([`ErrorTally`])。
    pub fn poll(&mut self, info: &mut AudioDeviceInfo) -> Change {
        self.observed.output_errors.report("output");
        self.observed.input_errors.report("input");
        if self.observed.lost.load(Ordering::Acquire) && !self.lost_reported {
            self.lost_reported = true;
            return Change::Lost(format!("「{}」が使えなくなりました", info.output_name));
        }
        let out_buffer = self.observed.out_buffer.load(Ordering::Relaxed);
        let out_period = self.observed.out_period.load(Ordering::Relaxed);
        let in_period = self.observed.in_period.load(Ordering::Relaxed);
        if out_buffer == 0 || (self.input.is_some() && in_period == 0) {
            return Change::None;
        }
        // 出力: 書いた音は endpoint の buffer の後ろに並ぶ。入力: 入力の 1 周期ぶん溜めてから届き、出力の
        // コールバックへ合わせ直す ring でさらに待つ (その待ちの目安 = `cross_slack`)。
        let output_latency = out_buffer;
        let input_latency =
            if self.input.is_some() { in_period + cross_slack(in_period, out_period) as u32 } else { 0 };
        if (info.buffer_frames, info.output_latency_frames, info.input_latency_frames)
            == (out_period, output_latency, input_latency)
        {
            return Change::None;
        }
        info.buffer_frames = out_period;
        info.output_latency_frames = output_latency;
        info.input_latency_frames = input_latency;
        Change::Info
    }
}

/// 入力を出力へ合わせ直す ring に残してよい量の目安 (frames): 入力と出力の 1 周期ずつ。
fn cross_slack(in_period: u32, out_frames: u32) -> usize {
    (in_period + out_frames) as usize
}

/// ホストから選べるバッファサイズ (frames、昇順): 2 の冪のうち、デバイスの範囲 (cpal の申告) と engine の 1 回の
/// 上限 ([`MAX_FRAMES`]) に入るもの。空 = 選べない (`BufferSize::Default` で開く)。
///
/// Linux だけ。PipeWire の host は `BufferSize::Fixed(n)` を stream の `node.latency = n/rate` にし (graph の quantum は
/// 全 client の要求の最小)、範囲は server の `clock.min-quantum`..`clock.max-quantum` (cpal 0.18.2
/// `host/pipewire/device.rs` の `build_stream_properties` / `build_output_stream_raw`)。範囲がまだ届いていなければ
/// max = 0 で、ここでは空になる。ALSA の host は period の大きさにする。Windows の WASAPI 共有モードは周期を OS が
/// 決めるので選ばない。
fn buffer_choices(range: &cpal::SupportedBufferSize) -> Vec<u32> {
    let cpal::SupportedBufferSize::Range { min, max } = *range else {
        return Vec::new();
    };
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let max = max.min(MAX_FRAMES as u32);
    (4..=MAX_FRAMES.ilog2()).map(|exp| 1u32 << exp).filter(|f| (min..=max).contains(f)).collect()
}

/// `frames` があれば `BufferSize::Fixed` にする (呼ぶ側が [`buffer_choices`] で確かめた値)。
fn with_buffer_size(mut config: cpal::StreamConfig, frames: Option<u32>) -> cpal::StreamConfig {
    if let Some(frames) = frames {
        config.buffer_size = cpal::BufferSize::Fixed(frames);
    }
    config
}

fn device_name(device: &cpal::Device) -> String {
    enumerate::system_device_ref(device).map_or_else(|| "<unknown>".to_string(), |d| d.name)
}

/// OS 標準のデバイスは ch に名前を付けない。
fn plain_channels(count: u16) -> Vec<AudioChannelInfo> {
    (0..count).map(|index| AudioChannelInfo { index, name: String::new() }).collect()
}

/// ログで種類を出す stream のエラー ([`ErrorTally::last`] が持つのはこの添字 + 1。0 = ここに無い種類)。
const KNOWN_ERRORS: [cpal::ErrorKind; 6] = [
    cpal::ErrorKind::Xrun,
    cpal::ErrorKind::DeviceNotAvailable,
    cpal::ErrorKind::StreamInvalidated,
    cpal::ErrorKind::DeviceChanged,
    cpal::ErrorKind::RealtimeDenied,
    cpal::ErrorKind::BackendError,
];

/// stream のエラーの数え口。error callback は音のスレッドから呼ばれるので、そこでは数えるだけにし、ログは RT の外
/// ([`SystemDevice::poll`]) が出す。音のスレッドから 1 件ずつ出すと、エラーが続くデバイスでログが際限なく増える
/// (2026-12-12: cpal 0.17 の ALSA が xrun の後 `POLLERR` を毎秒 28 万回返し続け、ログが 8 分で 27 GB になった)。
#[derive(Default)]
struct ErrorTally {
    /// 前に [`ErrorTally::report`] が読んでからの数。
    count: AtomicU32,
    /// 直近のエラーの種類 ([`KNOWN_ERRORS`])。
    last: AtomicU8,
}

impl ErrorTally {
    /// RT から呼ぶ。
    fn note(&self, kind: cpal::ErrorKind) {
        let known = KNOWN_ERRORS.iter().position(|k| *k == kind).map_or(0, |i| i + 1);
        self.last.store(known as u8, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    /// 前に呼んでからのエラーをログに出す (RT の外から)。
    fn report(&self, what: &str) {
        let count = self.count.swap(0, Ordering::Relaxed);
        if count > 0 {
            let last = usize::from(self.last.load(Ordering::Relaxed)).checked_sub(1).and_then(|i| KNOWN_ERRORS.get(i));
            tracing::warn!(count, ?last, "{what} stream error");
        }
    }
}

/// [`Observed::rt_pending`] の bit: 出力 / 入力の stream。
const RT_OUTPUT: u8 = 1;
const RT_INPUT: u8 = 2;
/// [`Observed::rt_pending`] の bit: RT 昇格を最初のコールバックの後で頼む host (PipeWire)。立っていなければ、最初の
/// コールバックの時点で結果が出ている (ALSA はコールバックのスレッドの頭で頼む。頼まない PCM もある)。
#[cfg(target_os = "linux")]
const RT_DEFERRED: u8 = 4;

/// stream の error callback (RT から呼ばれる)。デバイスが抜かれた / 形式が変わったときは stream が止まるので印を
/// 立てる。`errors` = この stream の数え口、`rt_bit` = この stream の [`Observed::rt_pending`] の bit。
fn on_stream_error(
    observed: &Arc<Observed>,
    errors: fn(&Observed) -> &ErrorTally,
    rt_bit: u8,
) -> impl FnMut(cpal::Error) + Send + 'static {
    let observed = Arc::clone(observed);
    move |err| {
        let kind = err.kind();
        if matches!(kind, cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated) {
            observed.lost.store(true, Ordering::Release);
        }
        if kind == cpal::ErrorKind::RealtimeDenied {
            observed.rt_pending.fetch_and(!rt_bit, Ordering::Release);
        }
        errors(&observed).note(kind);
    }
}

/// [`settle_realtime`] が RT 昇格の結果を待つ上限 (普通は最初のコールバック + rtkit との往復 = 数十 ms)。
#[cfg(target_os = "linux")]
const RT_SETTLE_TIMEOUT: Duration = Duration::from_millis(500);

/// Linux: stream を門を閉じたまま (= 無音で) 動かし、コールバックのスレッドの RT 昇格の結果が出るまで待つ。
/// `deferred` = 昇格を最初のコールバックの後で頼む host か ([`RT_DEFERRED`])。
///
/// コールバックのスレッドの昇格は cpal が rtkit に頼む。rtkit の枠は worker と取り合い (`common::rt_thread` の
/// module doc) で、先に頼んだ者が取る。ここで待たずに戻ると、この後に作られる worker が枠を使い切り、コールバックの
/// スレッドだけが断られる (2026-12-12 に PipeWire の host で確認)。worker が作られるのは device を開いた後
/// (daw_gui の `OpenWorkerPool` は handshake の後) なので、待てばコールバックが先になる。
#[cfg(target_os = "linux")]
fn settle_realtime(
    output: &cpal::Stream,
    input: Option<&cpal::Stream>,
    observed: &Observed,
    deferred: bool,
) -> Result<(), String> {
    observed.gated.store(true, Ordering::Release);
    let pending =
        RT_OUTPUT | if input.is_some() { RT_INPUT } else { 0 } | if deferred { RT_DEFERRED } else { 0 };
    observed.rt_pending.store(pending, Ordering::Release);
    if let Some(input) = input {
        input.play().map_err(|e| e.to_string())?;
    }
    output.play().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + RT_SETTLE_TIMEOUT;
    while observed.rt_pending.load(Ordering::Acquire) & (RT_OUTPUT | RT_INPUT) != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    observed.rt_pending.store(0, Ordering::Release);
    Ok(())
}

/// Linux: [`settle_realtime`] が待っている間、このコールバックのスレッドの RT 昇格の結果が出たら `bit` を下ろす。
/// RT から呼ぶ (待っていない間は atomic の load 1 回)。
#[cfg(target_os = "linux")]
fn note_realtime(observed: &Observed, bit: u8) {
    let pending = observed.rt_pending.load(Ordering::Acquire);
    if pending & bit != 0
        && (pending & RT_DEFERRED == 0
            || common::rt_thread::check_callback_thread() == common::rt_thread::CallbackRt::Ok)
    {
        observed.rt_pending.fetch_and(!bit, Ordering::Release);
    }
}

/// sample 形式ごとの型で `$build::<T>(..)` を呼ぶ。
macro_rules! for_each_format {
    ($format:expr, $build:ident ( $($arg:expr),* )) => {
        match $format {
            cpal::SampleFormat::F32 => $build::<f32>($($arg),*),
            cpal::SampleFormat::I16 => $build::<i16>($($arg),*),
            cpal::SampleFormat::I24 => $build::<cpal::I24>($($arg),*),
            cpal::SampleFormat::I32 => $build::<i32>($($arg),*),
            cpal::SampleFormat::U16 => $build::<u16>($($arg),*),
            cpal::SampleFormat::U8 => $build::<u8>($($arg),*),
            cpal::SampleFormat::I8 => $build::<i8>($($arg),*),
            cpal::SampleFormat::F64 => $build::<f64>($($arg),*),
            other => Err(format!("扱えない sample 形式 {other:?}")),
        }
    };
}
use for_each_format;

// ---- 出力 ----

struct OutputSide {
    slot: CallbackSlot,
    metrics: MetricsCell,
    /// デバイスの ch 数 (interleave の刻み)。
    channels: usize,
    /// 出力する組の先頭の ch。
    first: usize,
    /// engine が描く作業場 (stereo interleave、`MAX_FRAMES` フレーム)。
    stereo: Vec<f32>,
    input: Option<MonitorInput>,
    starve: StarveProbe,
    observed: Arc<Observed>,
}

impl OutputSide {
    /// 出力のコールバックの本体。RT: 確保・ロック・I/O をしない。
    fn fill<T: SizedSample + FromSample<f32>>(&mut self, data: &mut [T]) {
        #[cfg(target_os = "linux")]
        note_realtime(&self.observed, RT_OUTPUT);
        if self.observed.gated.load(Ordering::Acquire) {
            // Linux のアイドル park (module doc): engine を呼ばない。
            data.fill(T::EQUILIBRIUM);
            return;
        }
        let ch = self.channels;
        let frames = data.len() / ch;
        let metrics = self.metrics.get().map(Arc::as_ref);
        if let Some(m) = metrics {
            self.starve.observe(frames, m);
        }
        let _ = self.observed.out_buffer.compare_exchange(0, frames as u32, Ordering::Relaxed, Ordering::Relaxed);
        self.observed.out_period.store(frames as u32, Ordering::Relaxed);
        let in_period = self.observed.in_period.load(Ordering::Relaxed);
        for piece in data.chunks_mut(MAX_FRAMES * ch) {
            let n = piece.len() / ch;
            let stereo = &mut self.stereo[..n * OUT_CHANNELS];
            let (input, stride) = match self.input.as_mut() {
                Some(rx) => {
                    rx.take_unsynced(n, cross_slack(in_period, n as u32), metrics);
                    rx.planar()
                }
                None => (&[][..], 0),
            };
            callback::run(&self.slot, input, stride, stereo, None);
            for (frame, s) in piece.chunks_exact_mut(ch).zip(stereo.as_chunks::<OUT_CHANNELS>().0) {
                frame.fill(T::EQUILIBRIUM);
                frame[self.first] = T::from_sample(s[0]);
                if ch > 1 {
                    frame[self.first + 1] = T::from_sample(s[1]);
                }
            }
        }
    }
}

fn build_output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut side: OutputSide,
    observed: &Arc<Observed>,
) -> Result<cpal::Stream, String> {
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| side.fill(data),
            on_stream_error(observed, |o| &o.output_errors, RT_OUTPUT),
            None,
        )
        .map_err(|e| e.to_string())
}

// ---- 入力 ----

struct OpenedInput {
    stream: cpal::Stream,
    rx: MonitorInput,
    info: InputInfo,
}

struct InputInfo {
    name: String,
    channels: u16,
    active: ChannelRange,
}

/// 設定の入力デバイスを開く。`Ok(None)` = 入力を使わない設定。`Err` = 開けなかった理由 (人が読む 1 行)。
fn open_input(
    host: &cpal::Host,
    config: &AudioDeviceConfig,
    output_rate: u32,
    frames: Option<u32>,
    observed: &Arc<Observed>,
) -> Result<Option<OpenedInput>, String> {
    let device = match &config.system_input {
        AudioInputDevice::None => return Ok(None),
        AudioInputDevice::Default => enumerate::default_input(host).ok_or("入力デバイスがありません")?,
        AudioInputDevice::Device(wanted) => enumerate::find_system_device(host, &wanted.id)
            .ok_or_else(|| format!("入力デバイス「{}」が見つかりません", wanted.name))?,
    };
    let name = device_name(&device);
    let supported = device
        .default_input_config()
        .map_err(|e| format!("入力デバイス「{name}」の形式を取得できません: {e}"))?;
    if supported.sample_rate() != output_rate {
        return Err(format!(
            "入力デバイス「{name}」のサンプルレート ({} Hz) が出力 ({output_rate} Hz) と違うので開けません \
             (OS のサウンド設定で揃えてください)",
            supported.sample_rate()
        ));
    }
    let channels = supported.channels();
    let active = config.input_channels.unwrap_or(ChannelRange { first: 0, count: channels }).clamped(channels);
    if active.count == 0 {
        return Ok(None);
    }
    let (feed, rx) = monitor_pair(active, CROSS_RING_FRAMES);
    let side = InputSide {
        feed,
        channels: usize::from(channels),
        planar: vec![0.0; usize::from(active.count) * MAX_FRAMES],
        observed: Arc::clone(observed),
        frame: 0,
    };
    // 出力と同じ大きさを頼む。入力デバイスの範囲に入らなければ既定のまま (ずれは ring が吸う)。
    let frames = frames.filter(|f| buffer_choices(supported.buffer_size()).contains(f));
    tracing::info!(device = %name, channels, ?active, ?frames, format = ?supported.sample_format(), "opening input stream");
    let stream_config = with_buffer_size(supported.config(), frames);
    let stream = for_each_format!(supported.sample_format(), build_input(&device, stream_config, side, observed))
        .map_err(|e| format!("入力デバイス「{name}」を開けません: {e}"))?;
    Ok(Some(OpenedInput { stream, rx, info: InputInfo { name, channels, active } }))
}

struct InputSide {
    feed: MonitorFeed,
    /// デバイスの ch 数 (interleave の刻み)。
    channels: usize,
    /// 使う ch だけを planar に直す作業場 (`MAX_FRAMES` フレーム)。
    planar: Vec<f32>,
    observed: Arc<Observed>,
    /// 届いたフレームの通し番号 (入力デバイスの時計。出力の時計とは合わせない)。
    frame: u64,
}

impl InputSide {
    /// 入力のコールバックの本体。RT: 確保・ロック・I/O をしない。
    fn push<T: SizedSample>(&mut self, data: &[T])
    where
        f32: FromSample<T>,
    {
        #[cfg(target_os = "linux")]
        note_realtime(&self.observed, RT_INPUT);
        if self.observed.gated.load(Ordering::Acquire) {
            // Linux のアイドル park (module doc): 出力のコールバックも engine を呼ばないので、入力は捨てる。
            return;
        }
        let ch = self.channels;
        let range = self.feed.channels();
        let (first, count) = (usize::from(range.first), usize::from(range.count));
        self.observed.in_period.fetch_max((data.len() / ch) as u32, Ordering::Relaxed);
        for piece in data.chunks(MAX_FRAMES * ch) {
            let n = piece.len() / ch;
            for (f, frame) in piece.chunks_exact(ch).enumerate() {
                for k in 0..count {
                    self.planar[k * MAX_FRAMES + f] = f32::from_sample(frame[first + k]);
                }
            }
            self.feed.push(&InputBlock::new(&self.planar, MAX_FRAMES, n, range, self.frame));
            self.frame += n as u64;
        }
    }
}

fn build_input<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut side: InputSide,
    observed: &Arc<Observed>,
) -> Result<cpal::Stream, String>
where
    f32: FromSample<T>,
{
    device
        .build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| side.push(data),
            on_stream_error(observed, |o| &o.input_errors, RT_INPUT),
            None,
        )
        .map_err(|e| e.to_string())
}
