//! ブラウザの試聴 (`docs/plan_browser.md` §5): 音声ファイルを、どの project にも属さない 1 本の声として master 出力へ足す。
//!
//! - [`FilePreviewHub`] (recv loop): ファイルを別スレッドでデコードして RT へ渡し、終わりを daw_gui へ知らせる。
//! - [`FilePreviewRt`] (audio thread): 素材の rate から出力の rate へ補間しながら足す。切り替えと停止は短く絞る。
//!
//! 長いファイルでも待たせないよう、頭だけ先に読んで鳴らし始め、全部読めたら同じ位置のまま差し替える。
//!
//! 曲のテンポに合わせるループは、読んだスレッドで 1 回ぶんを先に伸縮する (RT は繰り返すだけ)。
//!
//! PCM は `Arc` で渡し、**最後の参照は hub が持つ** (RT は数を減らすだけで解放しない)。hub は RT が手放したのを数で見て
//! 解放する。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

use common::audio_decode::{DecodeError, DecodedAudio, PREVIEW_MAX_SECS, decode_audio_prefix};
use common::dsp::{catmull_rom, smoothing_coeff};
use common::model::natural_span::loop_beats;
use common::protocol::{AudioCommand, AudioEvent, PreviewSync};

use crate::engine::{EngineCommand, EngineCommandSender};
use crate::stretch_engine::{self, StretchEngine};

/// 鳴らす所から先を、どれだけ読めたら鳴らし始めるか。
const HEAD_SECS: f64 = 8.0;
/// 曲のテンポに合わせるループの長さの上限。
const SYNC_MAX_SECS: f64 = 60.0;
/// 鳴り終わった素材を、もう一度鳴らすために残しておく長さ。
const KEEP: Duration = Duration::from_secs(30);

/// 試聴 1 回ぶんの素材。
#[derive(Debug)]
pub struct PreviewPcm {
    request: u64,
    audio: Arc<DecodedAudio>,
    /// 素材の終わり (か読む上限) まで入っている。`false` = 頭だけ (続きが後から届く)。
    whole: bool,
    /// 曲に合わせて鳴らすループの、1 回の長さ (`audio` のフレーム)。
    cycle: Option<f64>,
    /// RT が鳴らし始めた。
    began: AtomicBool,
    /// 鳴らし始めた位置 (`audio` のフレーム。f64 の bit)。`began` より先に書く。
    began_at: AtomicU64,
    /// RT が終わりまで鳴らした。
    ended: AtomicBool,
}

impl PreviewPcm {
    fn new(request: u64, audio: Arc<DecodedAudio>, whole: bool, cycle: Option<f64>) -> Self {
        Self { request, audio, whole, cycle, began: AtomicBool::new(false), began_at: AtomicU64::new(0), ended: AtomicBool::new(false) }
    }
}

#[derive(Debug)]
pub enum PreviewCommand {
    /// 鳴っている物を絞って止め、`start_secs` から鳴らす。
    Start { pcm: Arc<PreviewPcm>, start_secs: f64, gain: f32 },
    /// 頭だけで鳴らしている物を、全部入った素材に差し替える。
    Extend(Arc<PreviewPcm>),
    Stop,
    Gain(f32),
}

// ---------------------------------------------------------------------------
// audio thread
// ---------------------------------------------------------------------------

/// 止める / 途中から始めるときに絞る長さ。
const FADE_SECS: f32 = 0.005;
/// 音量を動かしたときに追う長さ。
const GAIN_MS: f32 = 10.0;
/// 絞っている途中の声の数。これを超える速さで切り替えたら、一番古い物を切る。
const MAX_FADING: usize = 4;

struct Voice {
    pcm: Arc<PreviewPcm>,
    /// 素材のフレーム。
    pos: f64,
    /// 絞り (1 = そのまま)。
    level: f32,
    /// 開いている途中。
    fade_in: bool,
    /// 曲の小節に合わせて鳴らし始めるのを待っている。
    waits: bool,
}

/// 前に出ているタブの曲が、いまの回でどう聞こえているか。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SongHeard {
    /// 再生中 (出だしの描き溜めを待つ間と、カウントインも)。
    pub rolling: bool,
    /// 回の頭の、いちばん近い小節の頭からの秒 (その手前なら負)。まだ曲が聞こえていなければ `None`。
    pub bar: Option<f64>,
}

/// 隣の 4 点を通る 3 次の補間。素材の外は 0。
fn sample_at(plane: &[f32], pos: f64) -> f32 {
    let i = pos as usize;
    let at = |k: Option<usize>| k.and_then(|k| plane.get(k)).copied().unwrap_or(0.0);
    let t = (pos - i as f64) as f32;
    let y1 = at(Some(i));
    if t == 0.0 {
        return y1;
    }
    let (y0, y2, y3) = (at(i.checked_sub(1)), at(i.checked_add(1)), at(i.checked_add(2)));
    catmull_rom(y0, y1, y2, y3, t)
}

impl Voice {
    /// `false` = 鳴り終わった。
    fn mix(&mut self, out_l: &mut [f32], out_r: &mut [f32], gain: &mut Smoothed, at: Moment) -> bool {
        let Moment { sample_rate, fading, repeats } = at;
        let audio = &*self.pcm.audio;
        let Some(left) = audio.samples.first() else { return false };
        let right = audio.samples.get(1).unwrap_or(left);
        let step = f64::from(audio.sample_rate) / f64::from(sample_rate);
        let end = self.pcm.cycle.unwrap_or(audio.frames as f64);
        let fade = 1.0 / (FADE_SECS * sample_rate).max(1.0);
        for (l, r) in out_l.iter_mut().zip(out_r) {
            if self.pos >= end {
                if repeats && self.pcm.cycle.is_some() {
                    self.pos -= end;
                } else if self.pcm.whole {
                    self.pcm.ended.store(true, Ordering::Release);
                    return false;
                } else {
                    // 続きがまだ届かない。届いたらここから鳴らす。
                    return !fading;
                }
            }
            if fading {
                self.level -= fade;
                if self.level <= 0.0 {
                    return false;
                }
            } else if self.fade_in {
                self.level = (self.level + fade).min(1.0);
                self.fade_in = self.level < 1.0;
            }
            let g = gain.next() * self.level;
            *l += sample_at(left, self.pos) * g;
            *r += sample_at(right, self.pos) * g;
            self.pos += step;
        }
        true
    }
}

/// 1 回ぶんを描く条件。
#[derive(Clone, Copy)]
struct Moment {
    sample_rate: f32,
    fading: bool,
    /// ループを頭へ戻して続ける。
    repeats: bool,
}

/// 目標を追う音量。
struct Smoothed {
    now: f32,
    target: f32,
    coef: f32,
}

impl Smoothed {
    fn next(&mut self) -> f32 {
        self.now += (self.target - self.now) * self.coef;
        self.now
    }
}

/// 試聴の RT 走行状態 (`DeviceRt` が持つ)。確保も解放もしない。
#[derive(Default)]
pub struct FilePreviewRt {
    voice: Option<Voice>,
    fading: [Option<Voice>; MAX_FADING],
    /// 次に絞る声を置く席。
    next_fade: usize,
    gain: f32,
    gain_target: f32,
}

impl FilePreviewRt {
    pub fn apply(&mut self, cmd: PreviewCommand) {
        match cmd {
            PreviewCommand::Start { pcm, start_secs, gain } => {
                self.release();
                let pos = (start_secs.max(0.0) * f64::from(pcm.audio.sample_rate)).floor();
                // 頭から鳴らすときは絞らない (打ち込みの音の立ち上がりを鈍らせない)。
                let fade_in = pos > 0.0;
                let waits = pcm.cycle.is_some();
                self.voice = Some(Voice { pcm, pos, level: if fade_in { 0.0 } else { 1.0 }, fade_in, waits });
                (self.gain, self.gain_target) = (gain, gain);
            }
            PreviewCommand::Extend(pcm) => {
                if let Some(v) = self.voice.as_mut().filter(|v| v.pcm.request == pcm.request) {
                    v.pcm = pcm;
                }
            }
            PreviewCommand::Stop => self.release(),
            PreviewCommand::Gain(gain) => self.gain_target = gain,
        }
    }

    /// すぐに全部やめる (書き出しの間は鳴らさず、終わってから続きが鳴るのも防ぐ)。
    pub fn silence(&mut self) {
        for v in self.voice.take().into_iter().chain(self.fading.iter_mut().filter_map(Option::take)) {
            v.pcm.ended.store(true, Ordering::Release);
        }
    }

    fn release(&mut self) {
        if let Some(v) = self.voice.take().filter(|v| !v.waits) {
            self.fading[self.next_fade] = Some(v);
            self.next_fade = (self.next_fade + 1) % MAX_FADING;
        }
    }

    /// 鳴らしている (絞っている途中も含む)。
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.voice.is_some() || self.fading.iter().any(Option::is_some)
    }

    pub fn mix(&mut self, out_l: &mut [f32], out_r: &mut [f32], sample_rate: u32, song: SongHeard) {
        if !self.is_on() {
            return;
        }
        let sample_rate = sample_rate.max(1) as f32;
        let coef = 1.0 - smoothing_coeff(GAIN_MS, sample_rate);
        for slot in &mut self.fading {
            let mut gain = Smoothed { now: self.gain, target: self.gain, coef };
            let at = Moment { sample_rate, fading: true, repeats: true };
            if slot.as_mut().is_some_and(|v| !v.mix(out_l, out_r, &mut gain, at)) {
                *slot = None;
            }
        }
        let mut gain = Smoothed { now: self.gain, target: self.gain_target, coef };
        if let Some(v) = &mut self.voice {
            if v.waits {
                // 曲が止まっていれば (待っている間に止まっても) 頼まれた所から鳴らす。
                if let Some(cycle) = v.pcm.cycle.filter(|_| song.rolling) {
                    let Some(bar) = song.bar else { return };
                    v.pos = (v.pos + bar * f64::from(v.pcm.audio.sample_rate)).rem_euclid(cycle);
                    v.fade_in = v.pos > 0.0;
                    v.level = if v.fade_in { 0.0 } else { 1.0 };
                }
                v.waits = false;
                v.pcm.began_at.store(v.pos.to_bits(), Ordering::Relaxed);
                v.pcm.began.store(true, Ordering::Release);
            }
            let at = Moment { sample_rate, fading: false, repeats: song.rolling };
            if !v.mix(out_l, out_r, &mut gain, at) {
                self.voice = None;
            }
        }
        self.gain = gain.now;
    }
}

// ---------------------------------------------------------------------------
// recv loop
// ---------------------------------------------------------------------------

/// 同じ中身のファイルか (書き直されたら読み直す)。
type Stamp = (PathBuf, Option<SystemTime>, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((path.to_path_buf(), meta.modified().ok(), meta.len()))
}

/// ループ 1 回ぶんを、高さを変えずに曲の速さにする。戻り値 = 音と 1 回の長さ (フレーム)。`None` = やめた。
fn in_tempo(audio: DecodedAudio, sync: PreviewSync, keep_going: &dyn Fn() -> bool) -> Option<(DecodedAudio, f64)> {
    let (rate, speed) = (f64::from(audio.sample_rate.max(1)), speed(sync));
    let cycle = loop_beats(audio.frames as f64 / rate, sync.bpm) * 60.0 / sync.bpm * rate;
    if (speed - 1.0).abs() < 1e-9 {
        return Some((audio, cycle));
    }
    let (Some(left), Some(mut engine)) = (audio.samples.first(), StretchEngine::new(audio.sample_rate)) else { return Some((audio, cycle)) };
    let right = audio.samples.get(1).unwrap_or(left);
    // 端の先は頭の続き (折り返しで途切れない)。補間が端の先を読むので、少し余分に作る。
    let len = (cycle / speed).ceil() as usize + 4;
    let mut out = [vec![0.0; len], vec![0.0; len]];
    let [out_l, out_r] = &mut out;
    let voice = stretch_engine::Voice { key: 1, piece: 0, read: 0.0 };
    let block = common::process_data::MAX_FRAMES;
    for (i, (l, r)) in out_l.chunks_mut(block).zip(out_r.chunks_mut(block)).enumerate() {
        if !keep_going() {
            return None;
        }
        let fetch = |u: f64| {
            let u = u.rem_euclid(cycle);
            (sample_at(left, u), sample_at(right, u))
        };
        engine.render(voice, 0.0, 0.0, false, (i * block) as u64, 1.0, |el| el as f64 * speed, fetch, l, r);
    }
    let stretched = DecodedAudio { sample_rate: audio.sample_rate, channels: 2, frames: len as u64, samples: out.into() };
    Some((stretched, cycle / speed))
}

enum Decoded {
    Head(DecodedAudio),
    Whole(Cached),
    Failed(String),
}

/// 全部読んだ素材。波形を押して位置を変えるたびに読み直さない。
#[derive(Clone)]
struct Cached {
    stamp: Option<Stamp>,
    sync: Option<PreviewSync>,
    audio: Arc<DecodedAudio>,
    /// [`PreviewPcm::cycle`]。長すぎて合わせなかったら、`sync` があっても `None`。
    cycle: Option<f64>,
}

impl Cached {
    /// 実時間の 1 秒に進む、素材の秒数。
    fn rate(&self) -> f64 {
        self.sync.filter(|_| self.cycle.is_some()).map_or(1.0, speed)
    }
}

fn speed(sync: PreviewSync) -> f64 {
    sync.song_bpm / sync.bpm
}

/// 読んでいる途中の試聴。
struct Pending {
    request: u64,
    start_secs: f64,
    gain: f32,
    started: bool,
    /// 曲に合わせて鳴り始めたら知らせる中身 (`rate`, `repeat`)。
    tell: Option<(f64, f64)>,
}

pub struct FilePreviewHub {
    tx: mpsc::Sender<(u64, Decoded)>,
    rx: mpsc::Receiver<(u64, Decoded)>,
    /// いま欲しい試聴の番号。違う番号を読んでいるスレッドは、そこでやめる。
    wanted: Arc<AtomicU64>,
    pending: Option<Pending>,
    last: Option<Cached>,
    last_used: Instant,
    /// RT に渡した物。RT が手放すまで持つ。
    held: Vec<Arc<PreviewPcm>>,
}

impl Default for FilePreviewHub {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            wanted: Arc::default(),
            pending: None,
            last: None,
            last_used: Instant::now(),
            held: Vec::new(),
        }
    }
}

type Events = tokio::sync::mpsc::UnboundedSender<AudioEvent>;

impl FilePreviewHub {
    pub fn handle(&mut self, cmd: AudioCommand, cmd_tx: &mut EngineCommandSender, events: &Events) {
        match cmd {
            AudioCommand::FilePreview { request, path, start_secs, gain, sync } => {
                self.wanted.store(request, Ordering::Release);
                self.pending = Some(Pending { request, start_secs, gain, started: false, tell: None });
                let sync = sync.filter(|s| (0.25..=4.0).contains(&speed(*s)));
                // 前の音は、次が読めるのを待たずに止める。
                cmd_tx.send(EngineCommand::FilePreview(PreviewCommand::Stop));
                let here = |c: &&Cached| c.sync == sync && c.stamp.as_ref().is_some_and(|s| s.0 == path) && c.stamp == stamp(&path);
                if let Some(known) = self.last.as_ref().filter(here).cloned() {
                    self.deliver(request, &known, true, cmd_tx, events);
                } else {
                    self.last = None;
                    self.spawn_decode(request, path, start_secs, sync);
                }
            }
            AudioCommand::FilePreviewStop => {
                self.wanted.store(0, Ordering::Release);
                self.pending = None;
                cmd_tx.send(EngineCommand::FilePreview(PreviewCommand::Stop));
            }
            AudioCommand::SetFilePreviewGain(gain) => {
                if let Some(p) = &mut self.pending {
                    p.gain = gain;
                }
                cmd_tx.send(EngineCommand::FilePreview(PreviewCommand::Gain(gain)));
            }
            _ => {}
        }
    }

    fn spawn_decode(&self, request: u64, path: PathBuf, start_secs: f64, sync: Option<PreviewSync>) {
        let (tx, wanted) = (self.tx.clone(), Arc::clone(&self.wanted));
        let spawned = std::thread::Builder::new().name("file-preview".into()).spawn(move || {
            let keep_going = || wanted.load(Ordering::Acquire) == request;
            let send = |d| drop(tx.send((request, d)));
            let stamp = stamp(&path);
            let failed = |e: DecodeError| {
                if !matches!(e, DecodeError::Cancelled) {
                    send(Decoded::Failed(e.to_string()));
                }
            };
            let whole = |audio, cycle| Decoded::Whole(Cached { stamp: stamp.clone(), sync, audio: Arc::new(audio), cycle });
            if let Some(sync) = sync {
                match decode_audio_prefix(&path, Some(SYNC_MAX_SECS), &keep_going) {
                    Ok((audio, true)) => {
                        let Some((audio, cycle)) = in_tempo(audio, sync, &keep_going) else { return };
                        return send(whole(audio, Some(cycle)));
                    }
                    // ループにしては長すぎる: 元の速さのまま鳴らす。
                    Ok((_, false)) => {}
                    Err(e) => return failed(e),
                }
            }
            let head = (start_secs.max(0.0) + HEAD_SECS).min(PREVIEW_MAX_SECS);
            match decode_audio_prefix(&path, Some(head), &keep_going) {
                Ok((audio, true)) => return send(whole(audio, None)),
                Ok((audio, false)) => send(Decoded::Head(audio)),
                Err(e) => return failed(e),
            }
            match decode_audio_prefix(&path, Some(PREVIEW_MAX_SECS), &keep_going) {
                Ok((audio, _)) => send(whole(audio, None)),
                Err(e) => failed(e),
            }
        });
        if let Err(e) = spawned {
            let _ = self.tx.send((request, Decoded::Failed(e.to_string())));
        }
    }

    /// 読めた素材を RT へ渡す。最初の物なら鳴らし始め、2 つ目なら差し替える。
    fn deliver(&mut self, request: u64, read: &Cached, whole: bool, cmd_tx: &mut EngineCommandSender, events: &Events) {
        let Some(p) = self.pending.as_mut().filter(|p| p.request == request) else { return };
        let (audio, cycle, rate) = (Arc::clone(&read.audio), read.cycle, read.rate());
        let repeat = cycle.map(|c| c / f64::from(audio.sample_rate.max(1)) * rate);
        let pcm = Arc::new(PreviewPcm::new(request, audio, whole, cycle));
        self.held.push(Arc::clone(&pcm));
        let cmd = if p.started {
            PreviewCommand::Extend(pcm)
        } else {
            // 曲に合わせるものは、鳴り始めてから知らせる (どこから鳴るかは、そのときの曲の位置で決まる)。
            p.tell = repeat.map(|repeat| (rate, repeat));
            if repeat.is_none() {
                let _ = events.send(AudioEvent::FilePreviewStarted { request, from: p.start_secs, rate, repeat });
            }
            PreviewCommand::Start { pcm, start_secs: p.start_secs / rate, gain: p.gain }
        };
        p.started = true;
        cmd_tx.send(EngineCommand::FilePreview(cmd));
    }

    /// recv loop の周期処理: 読めた物を渡し、鳴り終わりを知らせ、RT が手放した物を解放する。戻り値 = 鳴らす物を渡した
    /// (読んでいる間に stream が止まっていれば、起こす)。
    pub fn housekeeping(&mut self, cmd_tx: &mut EngineCommandSender, events: &Events) -> bool {
        let mut delivered = false;
        while let Ok((request, decoded)) = self.rx.try_recv() {
            if self.pending.as_ref().is_none_or(|p| p.request != request) {
                continue;
            }
            delivered = true;
            match decoded {
                Decoded::Head(audio) => {
                    let head = Cached { stamp: None, sync: None, audio: Arc::new(audio), cycle: None };
                    self.deliver(request, &head, false, cmd_tx, events);
                }
                Decoded::Whole(read) => {
                    self.deliver(request, &read, true, cmd_tx, events);
                    self.last = Some(read);
                }
                Decoded::Failed(reason) => {
                    // 頭は読めて鳴らしている間に続きが読めなくなったときも、続きを待ち続けない。
                    cmd_tx.send(EngineCommand::FilePreview(PreviewCommand::Stop));
                    self.pending = None;
                    let _ = events.send(AudioEvent::FilePreviewFailed { request, reason });
                }
            }
        }
        if let Some(p) = &mut self.pending
            && let Some(h) = self.held.iter().find(|h| h.request == p.request && h.began.load(Ordering::Acquire))
            && let Some((rate, repeat)) = p.tell.take()
        {
            let from = f64::from_bits(h.began_at.load(Ordering::Relaxed)) / f64::from(h.audio.sample_rate.max(1)) * rate;
            let _ = events.send(AudioEvent::FilePreviewStarted { request: p.request, from, rate, repeat: Some(repeat) });
        }
        // RT は `ended` を立ててから手放す。**手放したかを先に見る** (逆だと、間に終わった物を、終わりに気付かずに捨てる)。
        let request = self.pending.as_ref().map(|p| p.request);
        let mut ended = false;
        self.held.retain(|h| {
            let in_use = Arc::strong_count(h) > 1;
            std::sync::atomic::fence(Ordering::Acquire);
            ended |= Some(h.request) == request && h.ended.load(Ordering::Acquire);
            in_use
        });
        if let Some(request) = request.filter(|_| ended) {
            self.pending = None;
            let _ = events.send(AudioEvent::FilePreviewEnded { request });
        }
        if self.pending.is_some() || !self.held.is_empty() {
            self.last_used = Instant::now();
        } else if self.last_used.elapsed() > KEEP {
            self.last = None;
        }
        delivered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn pcm(request: u64, samples: Vec<f32>, sample_rate: u32, whole: bool) -> Arc<PreviewPcm> {
        let frames = samples.len() as u64;
        let audio = Arc::new(DecodedAudio { sample_rate, channels: 1, frames, samples: vec![samples] });
        Arc::new(PreviewPcm::new(request, audio, whole, None))
    }

    fn start(pcm: &Arc<PreviewPcm>, start_secs: f64) -> PreviewCommand {
        PreviewCommand::Start { pcm: Arc::clone(pcm), start_secs, gain: 1.0 }
    }

    fn render(rt: &mut FilePreviewRt, n: usize) -> Vec<f32> {
        let (mut l, mut r) = (vec![0.0; n], vec![0.0; n]);
        rt.mix(&mut l, &mut r, RATE, SongHeard::default());
        assert_eq!(l, r, "モノラルは両方へ");
        l
    }

    #[test]
    fn 頭だけで始めて続きを差し替えても継ぎ目が無い() {
        let all: Vec<f32> = (0..400).map(|i| (i as f32 * 0.07).sin()).collect();
        let (head, whole) = (pcm(1, all[..100].to_vec(), RATE, false), pcm(1, all.clone(), RATE, true));
        let mut rt = FilePreviewRt::default();
        rt.apply(start(&head, 0.0));
        let mut out = render(&mut rt, 64);
        rt.apply(PreviewCommand::Extend(Arc::clone(&whole)));
        out.extend(render(&mut rt, 400));
        assert!(out[..400].iter().zip(&all).all(|(a, b)| (a - b).abs() < 1e-6));
        assert!(out[400..].iter().all(|&s| s == 0.0));
        assert!(whole.ended.load(Ordering::Acquire) && !head.ended.load(Ordering::Acquire));
        assert_eq!((Arc::strong_count(&head), Arc::strong_count(&whole)), (1, 1), "RT は手放している");
    }

    #[test]
    fn 続きが遅れても終わったことにせず_届いたらそこから鳴る() {
        let all: Vec<f32> = (0..200).map(|i| i as f32).collect();
        let mut rt = FilePreviewRt::default();
        rt.apply(start(&pcm(1, all[..50].to_vec(), RATE, false), 0.0));
        assert!(render(&mut rt, 100)[50..].iter().all(|&s| s == 0.0));
        rt.apply(PreviewCommand::Extend(pcm(1, all, RATE, true)));
        assert!((render(&mut rt, 1)[0] - 50.0).abs() < 1e-3);
    }

    #[test]
    fn 素材の速さのまま鳴る() {
        let hz = 440.0;
        let src: Vec<f32> = (0..44_100).map(|i| (std::f32::consts::TAU * hz * i as f32 / 44_100.0).sin()).collect();
        let mut rt = FilePreviewRt::default();
        rt.apply(start(&pcm(1, src, 44_100, true), 0.0));
        let out = render(&mut rt, 24_000);
        let worst = out.iter().enumerate().map(|(i, s)| (s - (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin()).abs());
        assert!(worst.fold(0.0, f32::max) < 0.01);
    }

    #[test]
    fn 停止と途中からの頭出しは段差を作らない() {
        let dc = pcm(1, vec![1.0; 48_000], RATE, true);
        let mut rt = FilePreviewRt::default();
        rt.apply(start(&dc, 0.5));
        let mut out = vec![0.0];
        out.extend(render(&mut rt, 1_000));
        rt.apply(PreviewCommand::Stop);
        out.extend(render(&mut rt, 1_000));
        assert!(out.windows(2).all(|w| (w[1] - w[0]).abs() < 0.01));
        assert!((out[900] - 1.0).abs() < 1e-3 && out[2_000] == 0.0);
        assert_eq!(Arc::strong_count(&dc), 1);
        assert!(!dc.ended.load(Ordering::Acquire), "止めたのは終わりではない");
    }

    /// 128 BPM の 4 拍を 100 BPM の曲に合わせる: 待たずに、いちばん近い小節の頭に素材の頭が来る所から、曲の拍で、曲が止まるまで
    /// 繰り返す。
    #[test]
    fn ループはすぐに曲の拍で繰り返し_曲が止まればその回で終わる() {
        let sync = PreviewSync { bpm: 128.0, song_bpm: 100.0 };
        let beat = f64::from(RATE) * 60.0 / sync.bpm;
        let mut samples = vec![0.0f32; (beat * 4.0) as usize];
        for k in 0..4 {
            for i in 0..2_000 {
                let t = i as f32 / RATE as f32;
                samples[(k as f64 * beat) as usize + i] = (-t * 120.0).exp() * (t * 1_000.0 * std::f32::consts::TAU).sin();
            }
        }
        let audio = DecodedAudio { sample_rate: RATE, channels: 1, frames: samples.len() as u64, samples: vec![samples] };
        let (audio, cycle) = in_tempo(audio, sync, &|| true).unwrap();
        let song_beat = f64::from(RATE) * 60.0 / sync.song_bpm;
        assert!((cycle - song_beat * 4.0).abs() < 1e-6);
        let audio = Arc::new(audio);
        let buffers = |beats: f64| (song_beat * beats / 256.0) as usize;
        // 小節の頭の 1.5 拍後 / 1.25 拍前に選んだ。
        for late in [1.5, -1.25] {
            let pcm = Arc::new(PreviewPcm::new(1, Arc::clone(&audio), true, Some(cycle)));
            let mut rt = FilePreviewRt::default();
            rt.apply(start(&pcm, 0.0));
            let mut out = Vec::new();
            let mut run = |rt: &mut FilePreviewRt, buffers: usize, song: SongHeard| {
                for _ in 0..buffers {
                    let (mut l, mut r) = (vec![0.0; 256], vec![0.0; 256]);
                    rt.mix(&mut l, &mut r, RATE, song);
                    out.extend(l);
                }
            };
            // 曲がまだ聞こえていない。
            run(&mut rt, 2, SongHeard { rolling: true, bar: None });
            assert!(!pcm.began.load(Ordering::Acquire));
            run(&mut rt, buffers(6.0), SongHeard { rolling: true, bar: Some(late * 60.0 / sync.song_bpm) });
            assert!(pcm.began.load(Ordering::Acquire));
            let from = f64::from_bits(pcm.began_at.load(Ordering::Relaxed));
            assert!((from - (late * song_beat).rem_euclid(cycle)).abs() < 1e-3);
            run(&mut rt, buffers(4.0), SongHeard::default());
            let first = 2 * 256;
            assert!(out[..first].iter().all(|s| *s == 0.0));
            // 曲の拍 (`late` の次の拍から) の上だけに音がある。
            let next = late.ceil() - late;
            for k in 0..5 {
                let at = first + ((next + f64::from(k)) * song_beat) as usize;
                let loud = |range: std::ops::Range<usize>| out[range].iter().fold(0.0f32, |a, s| a.max(s.abs()));
                assert!(loud(at..at + 1_500) > 0.3, "{late}: {k} 拍目が無い");
                assert!(loud(at + 8_000..at + 20_000) < 0.1, "{late}: {k} 拍目の後ろに音がある");
            }
            assert!(pcm.ended.load(Ordering::Acquire) && !rt.is_on(), "曲が止まった後も続いている");
        }
    }
}
