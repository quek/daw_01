//! セルへの録音 1 つの共有面 ([`CellTakeCtl`]) と、結果を GUI へ返すスレッド (`docs/plan_session_cell_recording.md` §4.5 / §4.6)。
//!
//! いつ始まりいつ終わるかは描画側 (`crate::launcher` の録音の台帳) が決め、出した音に合わせて印を打つ。録音ごとのスレッドが
//! それを読んで `AudioEvent::CellTakeProgress` にし、終わったら `CellTakeFinished` を必ず 1 回返す。オーディオの録音では、同じ
//! スレッドが取り込んだ音をメモリへ移す ([`MemoryTake`])。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::audio_take::AudioTakeResult;
use common::cell_take::{CellTakeAudio, CellTakeEnd, CellTakeFinished, CellTakeMark, CellTakeProgress, CellTakeRequest};
use common::protocol::{AudioEvent, ProjectKey};
use tokio::sync::mpsc::UnboundedSender;

use super::cell_capture::{CellSet, TakeSpans};
use super::memory_take::MemoryTake;
use super::{RecHub, TakeLane, TapTake};
use crate::audio_source::TakeMemory;
use crate::device::clock::{DeviceClock, ns_per_frame};

/// 印を読む間隔。
const POLL: Duration = Duration::from_millis(10);
/// 波形の山を GUI へ送る間隔。
const PEAKS_EVERY: Duration = Duration::from_millis(100);
/// 閉じるよう頼んでから描画側の返事を、終わってから残りの取り込みを、これだけ待つ (デバイスが止まっていると来ない)。
const ABANDON_AFTER: Duration = Duration::from_secs(1);
/// 最後の印が聞こえてから、その前に弾いた音が GUI に届くまで待つ間。
const LAST_NOTES: Duration = Duration::from_millis(30);
/// 終わりが聞こえるのを待つ上限。
const MAX_HEARING: Duration = Duration::from_secs(2);
/// 読まれるまで置いておける印の数。
const MARKS: usize = 256;

/// 描画側が打つ印。時刻はフレームと時計で持ち、読む側が直す ([`timed`])。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeardMark {
    /// 始まりからの拍と、始まりから出たフレーム数。
    pub beat: f64,
    pub frame: u64,
    /// 聞こえるデバイスのフレーム (出力のレイテンシと遅延補償を足した後)。
    pub heard_frame: u64,
    pub clock: DeviceClock,
}

/// 印 1 つの置き場 (`beat` / `frame` / `heard_frame` / `zero_ns` / `epoch`)。
type MarkCell = [AtomicU64; 5];

/// 録音 1 つの共有面。描画側は確保も解放もしない: 最後の参照は [`RecHub`] が持つ。
#[derive(Debug)]
pub struct CellTakeCtl {
    pub take_id: u64,
    pub project: ProjectKey,
    pub track_id: u32,
    pub clip_id: u32,
    /// 今すぐ閉じる (`CutCellTake` / project を閉じた)。
    cut: AtomicBool,
    marks: Box<[MarkCell]>,
    written: AtomicU64,
    read: AtomicU64,
    /// 終わり方 ([`encode_end`])。`0` = まだ。
    end: AtomicU64,
    length_bits: AtomicU64,
    /// オーディオの録音の、取り込む範囲。
    pub audio: Option<TakeSpans>,
}

impl CellTakeCtl {
    #[must_use]
    pub fn new(project: ProjectKey, request: &CellTakeRequest) -> Self {
        Self {
            take_id: request.take_id,
            project,
            track_id: request.track_id,
            clip_id: request.clip_id,
            cut: AtomicBool::new(false),
            marks: (0..MARKS).map(|_| MarkCell::default()).collect(),
            written: AtomicU64::new(0),
            read: AtomicU64::new(0),
            end: AtomicU64::new(0),
            length_bits: AtomicU64::new(0),
            audio: request.audio.as_ref().map(|_| TakeSpans::new()),
        }
    }

    pub fn cut(&self) {
        self.cut.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cut(&self) -> bool {
        self.cut.load(Ordering::Acquire)
    }

    fn cell(&self, at: u64) -> &MarkCell {
        &self.marks[(at % MARKS as u64) as usize]
    }

    /// 印を 1 つ置く (描画側だけが呼ぶ)。`false` = 満杯。
    pub fn push_mark(&self, m: HeardMark) -> bool {
        let at = self.written.load(Ordering::Relaxed);
        if at - self.read.load(Ordering::Acquire) >= MARKS as u64 {
            return false;
        }
        let words = [m.beat.to_bits(), m.frame, m.heard_frame, m.clock.zero_ns.to_bits(), u64::from(m.clock.epoch)];
        for (cell, word) in self.cell(at).iter().zip(words) {
            cell.store(word, Ordering::Relaxed);
        }
        self.written.store(at + 1, Ordering::Release);
        true
    }

    /// 置いてある印を `out` へ移す (結果を返すスレッドだけが呼ぶ)。
    pub fn drain_marks(&self, out: &mut Vec<HeardMark>) {
        let written = self.written.load(Ordering::Acquire);
        for at in self.read.load(Ordering::Relaxed)..written {
            let [beat, frame, heard_frame, zero_ns, epoch] = std::array::from_fn(|k| self.cell(at)[k].load(Ordering::Relaxed));
            #[allow(clippy::cast_possible_truncation)]
            let clock = DeviceClock { zero_ns: f64::from_bits(zero_ns), epoch: epoch as u32 };
            out.push(HeardMark { beat: f64::from_bits(beat), frame, heard_frame, clock });
        }
        self.read.store(written, Ordering::Release);
    }

    #[cfg(test)]
    pub fn marks_written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// 終わった (描画側が 1 回だけ呼ぶ。印と取り込む範囲を全部置いてから)。
    pub fn finish(&self, end: CellTakeEnd) {
        let (code, length) = match end {
            CellTakeEnd::Looped { length_beats } => (1, length_beats),
            CellTakeEnd::Closed { length_beats } => (2, length_beats),
            CellTakeEnd::Withdrawn => (3, 0.0),
            CellTakeEnd::Refused => (4, 0.0),
        };
        self.length_bits.store(length.to_bits(), Ordering::Relaxed);
        self.end.store(code, Ordering::Release);
    }

    #[must_use]
    pub fn end(&self) -> Option<CellTakeEnd> {
        let code = self.end.load(Ordering::Acquire);
        let length_beats = f64::from_bits(self.length_bits.load(Ordering::Relaxed));
        match code {
            0 => None,
            1 => Some(CellTakeEnd::Looped { length_beats }),
            2 => Some(CellTakeEnd::Closed { length_beats }),
            3 => Some(CellTakeEnd::Withdrawn),
            _ => Some(CellTakeEnd::Refused),
        }
    }
}

/// 印の時刻を出す。当て始めの時計は起きた回の遅れを含むので ([`DeviceClock`])、次の印の時計の方が早ければそちらを使う。
#[must_use]
pub fn timed(marks: &[HeardMark], sample_rate: u32) -> Vec<CellTakeMark> {
    let zero = |i: usize| {
        let own = marks[i].clock;
        let next = marks.get(i + 1).map(|m| m.clock).filter(|c| c.epoch == own.epoch);
        next.map_or(own.zero_ns, |c| c.zero_ns.min(own.zero_ns))
    };
    let mut last = 0;
    let time = |(i, m): (usize, &HeardMark)| {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ns = (zero(i) + m.heard_frame as f64 * ns_per_frame(sample_rate)).max(0.0) as u64;
        last = last.max(ns);
        CellTakeMark { beat: m.beat, frame: m.frame, heard_ns: last }
    };
    marks.iter().enumerate().map(time).collect()
}

/// 始めた録音。
pub struct StartedCell {
    /// 描画側へ届ける共有面。
    pub ctl: Arc<CellTakeCtl>,
    /// 録りながら鳴らすメモリ。仮のセルの載った曲が届く前に、素材の表へ置く。
    pub memory: Option<Arc<TakeMemory>>,
}

impl RecHub {
    /// `StartCellTake`: 結果を返すスレッドを起こし、オーディオなら取り込み口を tap へ届ける。始められなければ、その場で断りの
    /// 返事をする。
    pub fn start_cell(
        &mut self,
        project: ProjectKey,
        request: &CellTakeRequest,
        sample_rate: u32,
        out_tx: UnboundedSender<AudioEvent>,
    ) -> Option<StartedCell> {
        let ctl = Arc::new(CellTakeCtl::new(project, request));
        let started = self.open_audio(&ctl, request.audio.as_ref(), sample_rate).and_then(|audio| {
            let memory = audio.as_ref().map(|(_, memory)| Arc::clone(memory));
            let spawned = std::thread::Builder::new().name("cell-take".into()).spawn({
                let (ctl, out_tx) = (Arc::clone(&ctl), out_tx.clone());
                move || run(&ctl, audio.map(|(take, _)| take), sample_rate, &out_tx)
            });
            spawned.map(|_| memory).map_err(|e| format!("録音のスレッドを作れません: {e}"))
        });
        match started {
            Ok(memory) => {
                self.cells.push(Arc::clone(&ctl));
                Some(StartedCell { ctl, memory })
            }
            Err(error) => {
                tracing::error!(%error, "cannot start a cell take");
                if let Some(spans) = &ctl.audio {
                    spans.abandon();
                }
                let refused = |a: &CellTakeAudio| AudioTakeResult {
                    track_id: request.track_id,
                    path: a.path.clone(),
                    frames: 0,
                    dropped_frames: 0,
                    error: Some(error.clone()),
                };
                let wav = request.audio.as_ref().map(refused);
                let result = CellTakeFinished { take_id: request.take_id, end: CellTakeEnd::Refused, marks: Vec::new(), wav };
                let _ = out_tx.send(AudioEvent::CellTakeFinished { project, result: Box::new(result) });
                None
            }
        }
    }

    /// 上限の長さのメモリを借り、取り込み口を tap へ届ける (使うのは録った長さぶんだけ: [`TakeMemory`])。
    fn open_audio(
        &mut self,
        ctl: &Arc<CellTakeCtl>,
        audio: Option<&CellTakeAudio>,
        sample_rate: u32,
    ) -> Result<Option<(MemoryTake, Arc<TakeMemory>)>, String> {
        let Some(audio) = audio else { return Ok(None) };
        let (lane, rx) = TakeLane::open(audio.input, sample_rate).ok_or("オーディオ入力ではありません")?;
        let frames = u64::from(self.cell_secs) * u64::from(sample_rate);
        let (memory, writer) = TakeMemory::allocate(sample_rate, audio.input.file_channels(), frames)?;
        let dropped = Arc::clone(&lane.dropped);
        let set = CellSet { ctl: Arc::clone(ctl), lane, next: 0 };
        self.take_tx.push(TapTake::Cell(set)).map_err(|_| "同時に録れる数を超えました")?;
        Ok(Some((MemoryTake::new(ctl.track_id, audio.path.clone(), rx, dropped, writer), memory)))
    }

    /// project `project` の録音を閉じる (`take_id` = `None` なら全部)。
    pub fn cut_cells(&self, project: ProjectKey, take_id: Option<u64>) {
        for ctl in &self.cells {
            if ctl.project == project && take_id.is_none_or(|id| ctl.take_id == id) {
                ctl.cut();
            }
        }
    }

    /// 描画側もスレッドも手放した録音を解放する。
    pub(super) fn release_cells(&mut self) {
        self.cells.retain(|ctl| Arc::strong_count(ctl) > 1);
    }
}

/// 終わるまで印と波形の山を送り続け、結果を返す。
fn run(ctl: &CellTakeCtl, mut audio: Option<MemoryTake>, sample_rate: u32, out_tx: &UnboundedSender<AudioEvent>) {
    let project = ctl.project;
    let mut marks = Vec::new();
    let mut waiting: Option<Instant> = None;
    let mut peaked = Instant::now();
    let end = loop {
        // 「終わった」「取り込み終えた」を読んでから取り出す (逆順だと、最後の分を取りこぼす)。
        let end = ctl.end();
        let captured = ctl.audio.as_ref().is_none_or(TakeSpans::is_captured);
        let known = marks.len();
        ctl.drain_marks(&mut marks);
        if audio.as_mut().is_some_and(|take| take.drain() > 0) {
            // 遅延補償の大きい曲では、終わりの後もしばらく音が届く。
            waiting = None;
        }
        if let Some(end) = end.filter(|_| captured) {
            break end;
        }
        let peaks = audio.as_mut().filter(|_| peaked.elapsed() > PEAKS_EVERY).and_then(MemoryTake::take_peaks);
        if marks.len() > known || peaks.is_some() {
            let from = if marks.len() > known { known.saturating_sub(1) } else { known };
            let new = timed(&marks, sample_rate).split_off(from);
            if peaks.is_some() {
                peaked = Instant::now();
            }
            let progress = CellTakeProgress { take_id: ctl.take_id, from: from as u32, marks: new, peaks: peaks.unwrap_or_default() };
            let _ = out_tx.send(AudioEvent::CellTakeProgress { project, progress: Box::new(progress) });
        }
        if (end.is_some() || ctl.is_cut()) && waiting.get_or_insert_with(Instant::now).elapsed() > ABANDON_AFTER {
            // デバイスが止まっていて、描画側が閉じられない / 残りが届かない。分かっている所まで。
            if let Some(spans) = &ctl.audio {
                spans.abandon();
            }
            let heard = || marks.last().map_or(CellTakeEnd::Withdrawn, |m| CellTakeEnd::Closed { length_beats: m.beat });
            break end.unwrap_or_else(heard);
        }
        std::thread::sleep(POLL);
    };
    let wav = audio.map(MemoryTake::finish);
    let marks = timed(&marks, sample_rate);
    if let Some(last) = marks.last() {
        // 出し終えても、聞こえるのは出力のレイテンシと遅延補償の後。それまでに弾いた音も、この録音に入る。
        let hearing = Duration::from_nanos(last.heard_ns.saturating_sub(common::mono_time::now_ns()));
        if !hearing.is_zero() {
            std::thread::sleep((hearing + LAST_NOTES).min(MAX_HEARING));
        }
    }
    let result = CellTakeFinished { take_id: ctl.take_id, end, marks, wav };
    let _ = out_tx.send(AudioEvent::CellTakeFinished { project, result: Box::new(result) });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> RecHub {
        super::super::channel().0
    }

    fn request(take_id: u64) -> CellTakeRequest {
        CellTakeRequest { take_id, track_id: 1, clip_id: 2, audio: None }
    }

    fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<AudioEvent>) -> AudioEvent {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(ev) = rx.try_recv() {
                return ev;
            }
            assert!(Instant::now() < until, "知らせが来ない");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// 印は打つたびに届き、終わりは全部の印と一緒に 1 回届く。描画側が手放すまで、共有面はここが持つ。
    #[test]
    fn 印と終わりが_gui_へ届く() {
        let mut hub = hub();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let project = ProjectKey(3);
        let ctl = hub.start_cell(project, &request(9), 48_000, tx).unwrap().ctl;
        let mark = |beat: f64| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let frame = (beat * 24_000.0) as u64;
            HeardMark { beat, frame, heard_frame: frame, clock: DeviceClock { zero_ns: 0.0, epoch: 1 } }
        };
        for (k, from) in [(0, 0), (1, 0), (2, 1)] {
            assert!(ctl.push_mark(mark(f64::from(k))));
            let AudioEvent::CellTakeProgress { project: to, progress } = next(&mut rx) else { panic!() };
            assert_eq!((to, progress.take_id, progress.from), (project, 9, from), "直前の印から送り直す");
            assert_eq!(progress.marks.last().unwrap().beat, f64::from(k));
        }
        ctl.push_mark(mark(4.0));
        let end = CellTakeEnd::Looped { length_beats: 4.0 };
        ctl.finish(end);
        let AudioEvent::CellTakeFinished { result, .. } = next(&mut rx) else { panic!() };
        assert_eq!((result.end, result.marks.len()), (end, 4));
        hub.release_cells();
        assert_eq!(hub.cells.len(), 1, "描画側がまだ持っている");
        drop(ctl);
        let until = Instant::now() + Duration::from_secs(5);
        while !hub.cells.is_empty() {
            assert!(Instant::now() < until, "解放されない");
            hub.release_cells();
        }
        assert!(rx.try_recv().is_err());
    }

    /// 終わりは、最後の印が聞こえるまで知らせない (それまでに弾いた音が GUI に届く)。
    #[test]
    fn 終わりは聞こえてから届く() {
        let mut hub = hub();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ctl = hub.start_cell(ProjectKey(3), &request(9), 48_000, tx).unwrap().ctl;
        #[allow(clippy::cast_precision_loss)]
        let clock = DeviceClock { zero_ns: common::mono_time::now_ns() as f64, epoch: 1 };
        for (beat, frame) in [(0.0, 0), (1.0, 9_600)] {
            ctl.push_mark(HeardMark { beat, frame, heard_frame: frame, clock });
        }
        ctl.finish(CellTakeEnd::Closed { length_beats: 1.0 });
        let result = loop {
            if let AudioEvent::CellTakeFinished { result, .. } = next(&mut rx) {
                break result;
            }
        };
        assert!(common::mono_time::now_ns() >= result.marks[1].heard_ns);
    }

    /// 録れない頼みには、その場で理由を返す。
    #[test]
    fn 始められなければ理由を返す() {
        let mut hub = hub();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let audio = Some(CellTakeAudio { source_id: 1, input: common::model::TrackInput::Midi, path: "/nowhere/take.wav".into() });
        assert!(hub.start_cell(ProjectKey(3), &CellTakeRequest { audio, ..request(9) }, 48_000, tx).is_none());
        let AudioEvent::CellTakeFinished { result, .. } = next(&mut rx) else { panic!() };
        assert_eq!(result.end, CellTakeEnd::Refused);
        assert!(result.wav.unwrap().error.is_some());
    }

    /// デバイスが止まっていて描画側から返事が無くても、閉じる頼みには分かっている所までで返事をする。
    #[test]
    fn 描画側の返事が無くても閉じる() {
        let mut hub = hub();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let project = ProjectKey(3);
        let _held = hub.start_cell(project, &request(9), 48_000, tx);
        hub.cut_cells(project, None);
        let AudioEvent::CellTakeFinished { result, .. } = next(&mut rx) else { panic!() };
        assert_eq!(result.end, CellTakeEnd::Withdrawn);
    }

    /// 当て始めの時計が遅れていても、次の印が来れば前の印の時刻も直る。時計を当て直した後の印では、前の印を直さない。
    #[test]
    fn 印の時刻は次の印の時計で直る() {
        let mark = |beat: f64, heard_frame, zero_ns, epoch| HeardMark {
            beat,
            frame: heard_frame,
            heard_frame,
            clock: DeviceClock { zero_ns, epoch },
        };
        let marks = [mark(0.0, 0, 3e6, 1), mark(1.0, 48_000, 1e6, 1), mark(2.0, 48_001, 9e9, 2)];
        let ns: Vec<u64> = timed(&marks, 48_000).iter().map(|m| m.heard_ns).collect();
        assert_eq!(ns[..2], [1_000_000, 1_001_000_000]);
        assert!(ns[2] > 9_000_000_000);
        assert_eq!(timed(&marks[..1], 48_000)[0].heard_ns, 3_000_000);
    }
}
