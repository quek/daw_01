//! 録音の書き手スレッド: 取り込み ring を WAV (32-bit float) へ書く。
//!
//! 録音 1 回につき 1 スレッド (録音が終わったら結果を GUI へ返して消える)。ファイルを作るのも、書くのも、
//! 閉じるのもここ — RT (描画側 / tap) は I/O をしない。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::audio_take::{AudioTakeFailure, AudioTakePeaks, AudioTakeProgress, AudioTakeResult, AudioTakesFinished};
use common::protocol::AudioEvent;

use super::TakeCtl;
use super::take_wav::{PeakMeter, TakeWav};

/// ring を読む間隔。
pub(super) const POLL: Duration = Duration::from_millis(10);
/// 録音中の波形の山を GUI へ送る間隔。
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// WAV のヘッダを書き直す間隔 (途中で落ちても、ここまでは読めるファイルが残る)。
pub(super) const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// 録音の終わりを頼まれてから、取り込みがこれだけ進まなければ待つのをやめる
/// (stream が止まっている。入出力のレイテンシぶんの取り込みは数十 ms で済む)。
const ABANDON_AFTER: Duration = Duration::from_secs(1);

/// 書き先 1 つ (トラック 1 本)。
pub struct TakeFile {
    track_id: u32,
    channels: u16,
    rx: rtrb::Consumer<f32>,
    dropped: Arc<AtomicU64>,
    wav: TakeWav,
    peaks: PeakMeter,
}

impl TakeFile {
    pub(super) fn new(
        track_id: u32,
        path: PathBuf,
        channels: u16,
        rx: rtrb::Consumer<f32>,
        dropped: Arc<AtomicU64>,
    ) -> Self {
        let (wav, peaks) = (TakeWav::new(path, channels), PeakMeter::new(usize::from(channels)));
        Self { track_id, channels, rx, dropped, wav, peaks }
    }

    pub(super) fn open(&mut self, sample_rate: u32) {
        self.wav.open(sample_rate);
    }

    /// ring に溜まっている分を書き、読んだフレーム数を返す。書けなくなった後は読み捨てる (tap を詰まらせない)。
    pub(super) fn drain(&mut self) -> u64 {
        let ch = usize::from(self.channels.max(1));
        // 読むのは必ずフレーム単位。
        let n = self.rx.slots() / ch * ch;
        let Ok(chunk) = self.rx.read_chunk(n) else { return 0 };
        let (a, b) = chunk.as_slices();
        let samples = || a.iter().chain(b).copied();
        if self.wav.write(samples()) {
            self.peaks.feed(samples());
        }
        chunk.commit_all();
        (n / ch) as u64
    }

    /// 前に取り出してから増えた山 (無ければ `None`)。
    pub(super) fn take_peaks(&mut self) -> Option<AudioTakePeaks> {
        self.peaks.take().map(|peaks| AudioTakePeaks { track_id: self.track_id, peaks })
    }

    /// 前に取り出した後で書けなくなっていれば、その理由。
    fn take_failure(&mut self) -> Option<AudioTakeFailure> {
        self.wav.take_failure().map(|error| AudioTakeFailure { track_id: self.track_id, error })
    }

    fn flush(&mut self) {
        self.wav.flush();
    }

    /// WAV を閉じて結果にする。
    fn finish(self) -> AudioTakeResult {
        self.wav.finish(self.track_id, self.dropped.load(Ordering::Relaxed))
    }
}

/// 書き手スレッドを起こす。スレッドを作れなければ、その場で空の結果を返す。
pub(super) fn spawn(
    ctl: Arc<TakeCtl>,
    files: Vec<TakeFile>,
    sample_rate: u32,
    out_tx: tokio::sync::mpsc::UnboundedSender<AudioEvent>,
) {
    let spawned = std::thread::Builder::new().name("audio-take-writer".into()).spawn({
        let ctl = Arc::clone(&ctl);
        let out_tx = out_tx.clone();
        move || {
            let result = run(&ctl, files, sample_rate, &out_tx);
            let _ = out_tx.send(AudioEvent::AudioTakesFinished { project: ctl.project, result: Box::new(result) });
        }
    });
    if let Err(e) = spawned {
        tracing::error!(error = ?e, "failed to spawn audio take writer");
        ctl.abandoned.store(true, Ordering::Release);
        let result = AudioTakesFinished {
            take_id: ctl.take_id,
            sample_rate,
            segments: Vec::new(),
            segments_dropped: 0,
            takes: Vec::new(),
        };
        let _ = out_tx.send(AudioEvent::AudioTakesFinished { project: ctl.project, result: Box::new(result) });
    }
}

/// 取り込みが終わるまで ring を WAV へ書き続け、結果を組む。録っている間は、波形の山と区間と、書けなくなったトラックを
/// 小刻みに `out_tx` へ送る (増えていなければ送らない)。
fn run(
    ctl: &TakeCtl,
    mut files: Vec<TakeFile>,
    sample_rate: u32,
    out_tx: &tokio::sync::mpsc::UnboundedSender<AudioEvent>,
) -> AudioTakesFinished {
    for f in &mut files {
        f.open(sample_rate);
    }
    let mut idle_since: Option<Instant> = None;
    let mut flushed = Instant::now();
    let mut progressed = Instant::now();
    let mut sent_segments = 0;
    loop {
        // 「終わった」を読んでから ring を空にする (逆順だと、最後の block を取りこぼす)。
        let done = ctl.captured.load(Ordering::Acquire) || ctl.abandoned.load(Ordering::Acquire);
        let moved: u64 = files.iter_mut().map(TakeFile::drain).sum();
        if done {
            break;
        }
        if moved > 0 {
            idle_since = None;
        } else if ctl.stop_requested() && idle_since.get_or_insert_with(Instant::now).elapsed() > ABANDON_AFTER {
            // stream が止まっていて、残りが届かない。tap に手放させて、ここまでで閉じる。
            ctl.abandoned.store(true, Ordering::Release);
            continue;
        }
        if flushed.elapsed() > FLUSH_EVERY {
            files.iter_mut().for_each(TakeFile::flush);
            flushed = Instant::now();
        }
        if progressed.elapsed() > PROGRESS_EVERY {
            progressed = Instant::now();
            let new_segments = ctl.segments_from(sent_segments);
            sent_segments += new_segments.len();
            let tracks: Vec<AudioTakePeaks> = files.iter_mut().filter_map(TakeFile::take_peaks).collect();
            let failures: Vec<AudioTakeFailure> = files.iter_mut().filter_map(TakeFile::take_failure).collect();
            if !new_segments.is_empty() || !tracks.is_empty() || !failures.is_empty() {
                let progress = AudioTakeProgress { take_id: ctl.take_id, sample_rate, new_segments, tracks, failures };
                let _ = out_tx
                    .send(AudioEvent::AudioTakeProgress { project: ctl.project, progress: Box::new(progress) });
            }
        }
        std::thread::sleep(POLL);
    }
    AudioTakesFinished {
        take_id: ctl.take_id,
        sample_rate,
        segments: ctl.segments_from(0),
        segments_dropped: ctl.segments_dropped.load(Ordering::Relaxed),
        takes: files.into_iter().map(TakeFile::finish).collect(),
    }
}
