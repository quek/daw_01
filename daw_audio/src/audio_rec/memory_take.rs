//! 録りながら鳴らす録音の書き手 (`docs/plan_session_cell_recording.md` §4.4)。2 段に分ける:
//!
//! 1. [`MemoryTake::drain`]: 取り込み ring を、鳴らすためのメモリ ([`crate::audio_source::TakeMemory`]) へ書いて
//!    長さを公開する。I/O をしない。
//! 2. 別のスレッド ([`write_behind`]): 公開された範囲をメモリから読んで WAV へ書く。
//!
//! 2 段目がディスクで詰まっても・書けなくなっても、1 段目は進み、鳴る音は欠けない。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Instant;

use common::audio_take::{AudioTakePeaks, AudioTakeResult};

use super::take_wav::{PeakMeter, TakeWav};
use super::writer::{FLUSH_EVERY, POLL};
use crate::audio_source::{TakeMemory, TakeMemoryWriter};

/// 録音 1 本 (トラック 1 つ) の書き手。`finish` せずに捨てても、2 段目のスレッドは残りを書いて終わる。
pub struct MemoryTake {
    track_id: u32,
    path: PathBuf,
    rx: rtrb::Consumer<f32>,
    dropped: Arc<AtomicU64>,
    memory: TakeMemoryWriter,
    peaks: PeakMeter,
    /// 落とすと 2 段目が「もう増えない」と知る。
    growing: Sender<()>,
    wav: std::io::Result<JoinHandle<TakeWav>>,
}

impl MemoryTake {
    /// 2 段目のスレッドを起こす (ファイルを作るのもそのスレッド)。`rx` に流れる音の ch 数は `memory` と同じ。
    /// スレッドを作れなくても、鳴らす方は進む (理由は [`finish`](Self::finish) が返す)。
    pub fn new(track_id: u32, path: PathBuf, rx: rtrb::Consumer<f32>, dropped: Arc<AtomicU64>, memory: TakeMemoryWriter) -> Self {
        let (growing, closed) = std::sync::mpsc::channel();
        let wav = std::thread::Builder::new().name("audio-take-wav".into()).spawn({
            let (memory, path) = (Arc::clone(memory.memory()), path.clone());
            move || write_behind(&memory, path, &closed)
        });
        let peaks = PeakMeter::new(memory.memory().channels());
        Self { track_id, path, rx, dropped, memory, peaks, growing, wav }
    }

    /// ring に溜まっている分をメモリへ書いて公開し、ring から読んだフレーム数を返す。メモリの上限を超えた分は捨てる。
    pub fn drain(&mut self) -> u64 {
        let ch = self.memory.memory().channels();
        let n = self.rx.slots() / ch * ch;
        let Ok(chunk) = self.rx.read_chunk(n) else { return 0 };
        let (a, b) = chunk.as_slices();
        let samples = || a.iter().chain(b).copied();
        let kept = self.memory.append(samples());
        self.peaks.feed(samples().take(kept * ch));
        chunk.commit_all();
        (n / ch) as u64
    }

    /// メモリの上限まで録った (この先の音は捨てられる)。
    pub fn is_full(&self) -> bool {
        self.memory.is_full()
    }

    /// 前に取り出してから増えた波形の山 (無ければ `None`)。
    pub fn take_peaks(&mut self) -> Option<AudioTakePeaks> {
        self.peaks.take().map(|peaks| AudioTakePeaks { track_id: self.track_id, peaks })
    }

    /// ここまでを録音の全部として、WAV を書き終わるまで待つ (ディスクが詰まっていれば、その間ずっと)。
    pub fn finish(self) -> AudioTakeResult {
        let Self { track_id, path, dropped, growing, wav, .. } = self;
        drop(growing);
        let dropped = dropped.load(Ordering::Relaxed);
        let error = match wav.map(JoinHandle::join) {
            Ok(Ok(wav)) => return wav.finish(track_id, dropped),
            Ok(Err(_)) => "WAV を書くスレッドが落ちました".to_string(),
            Err(e) => format!("WAV を書くスレッドを作れません: {e}"),
        };
        tracing::error!(path = %path.display(), %error, "audio take: wav stage failed");
        AudioTakeResult { track_id, path, frames: 0, dropped_frames: dropped, error: Some(error) }
    }
}

/// 2 段目: 公開された範囲を WAV へ書き続ける。`closed` の相手が居なくなったら、残りを書いて返す。書けなくなったら
/// その場で返す (鳴らす方には関わらない)。
fn write_behind(memory: &TakeMemory, path: PathBuf, closed: &Receiver<()>) -> TakeWav {
    let channels = memory.channels();
    let mut wav = TakeWav::new(path, u16::try_from(channels).unwrap_or(u16::MAX));
    wav.open(memory.sample_rate());
    let mut written = 0;
    let mut flushed = Instant::now();
    while !wav.is_failed() {
        // 「もう増えない」を見てから公開された長さを読む (逆順だと、最後の分を取りこぼす)。
        let last = closed.recv_timeout(POLL) == Err(RecvTimeoutError::Disconnected);
        let planes: Vec<&[f32]> = (0..channels).map(|ch| memory.plane(ch)).collect();
        // 先に取った ch ほど短い。
        let ready = planes.first().map_or(0, |p| p.len());
        wav.write((written..ready).flat_map(|i| planes.iter().map(move |p| p[i])));
        written = ready;
        if last {
            break;
        }
        if flushed.elapsed() > FLUSH_EVERY {
            wav.flush();
            flushed = Instant::now();
        }
    }
    wav
}
