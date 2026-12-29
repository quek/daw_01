//! セルへの録音 1 つの共有面 ([`CellTakeCtl`]) と、結果を GUI へ返すスレッド (`docs/plan_session_cell_recording.md` §4.5 / §4.6)。
//!
//! いつ始まりいつ終わるかは描画側 (`crate::launcher` の録音の台帳) が決め、出した音に合わせて印を打つ。録音ごとのスレッドが
//! それを読んで `AudioEvent::CellTakeProgress` にし、終わったら `CellTakeFinished` を必ず 1 回返す。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::cell_take::{CellTakeEnd, CellTakeFinished, CellTakeMark, CellTakeProgress, CellTakeRequest};
use common::protocol::{AudioEvent, ProjectKey};
use tokio::sync::mpsc::UnboundedSender;

use super::RecHub;
use crate::device::clock::{DeviceClock, ns_per_frame};

/// 印を読む間隔。
const POLL: Duration = Duration::from_millis(10);
/// 閉じるよう頼んでから、描画側の返事をこれだけ待つ (デバイスが止まっていると来ない)。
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
    pub fn has_marks(&self) -> bool {
        self.written.load(Ordering::Acquire) > 0
    }

    /// 終わった (描画側が 1 回だけ呼ぶ。印を全部置いてから)。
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

impl RecHub {
    /// `StartCellTake`: 結果を返すスレッドを起こす。戻り値は描画側へ届ける共有面。起こせなければ、その場で断りの返事をする。
    pub fn start_cell(
        &mut self,
        project: ProjectKey,
        request: &CellTakeRequest,
        sample_rate: u32,
        out_tx: UnboundedSender<AudioEvent>,
    ) -> Option<Arc<CellTakeCtl>> {
        let ctl = Arc::new(CellTakeCtl::new(project, request));
        let spawned = std::thread::Builder::new().name("cell-take".into()).spawn({
            let (ctl, out_tx) = (Arc::clone(&ctl), out_tx.clone());
            move || run(&ctl, sample_rate, &out_tx)
        });
        if let Err(e) = spawned {
            tracing::error!(error = ?e, "failed to spawn cell take thread");
            let result = CellTakeFinished { take_id: request.take_id, end: CellTakeEnd::Refused, marks: Vec::new() };
            let _ = out_tx.send(AudioEvent::CellTakeFinished { project, result: Box::new(result) });
            return None;
        }
        self.cells.push(Arc::clone(&ctl));
        Some(ctl)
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

/// 終わるまで印を送り続け、結果を返す。
fn run(ctl: &CellTakeCtl, sample_rate: u32, out_tx: &UnboundedSender<AudioEvent>) {
    let project = ctl.project;
    let mut marks = Vec::new();
    let mut cut_since: Option<Instant> = None;
    let end = loop {
        // 「終わった」を読んでから印を取り出す (逆順だと、最後の印を取りこぼす)。
        let end = ctl.end();
        let known = marks.len();
        ctl.drain_marks(&mut marks);
        if let Some(end) = end {
            break end;
        }
        if marks.len() > known {
            let from = known.saturating_sub(1);
            let new = timed(&marks, sample_rate).split_off(from);
            let progress = CellTakeProgress { take_id: ctl.take_id, from: from as u32, marks: new };
            let _ = out_tx.send(AudioEvent::CellTakeProgress { project, progress: Box::new(progress) });
        }
        if ctl.is_cut() && cut_since.get_or_insert_with(Instant::now).elapsed() > ABANDON_AFTER {
            // デバイスが止まっていて、描画側が閉じられない。分かっている所まで。
            break marks.last().map_or(CellTakeEnd::Withdrawn, |m| CellTakeEnd::Closed { length_beats: m.beat });
        }
        std::thread::sleep(POLL);
    };
    let marks = timed(&marks, sample_rate);
    if let Some(last) = marks.last() {
        // 出し終えても、聞こえるのは出力のレイテンシと遅延補償の後。それまでに弾いた音も、この録音に入る。
        let hearing = Duration::from_nanos(last.heard_ns.saturating_sub(common::mono_time::now_ns()));
        if !hearing.is_zero() {
            std::thread::sleep((hearing + LAST_NOTES).min(MAX_HEARING));
        }
    }
    let result = CellTakeFinished { take_id: ctl.take_id, end, marks };
    let _ = out_tx.send(AudioEvent::CellTakeFinished { project, result: Box::new(result) });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> RecHub {
        super::super::channel().0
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
        let ctl = hub.start_cell(project, &CellTakeRequest { take_id: 9, track_id: 1, clip_id: 2 }, 48_000, tx).unwrap();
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
        let ctl = hub.start_cell(ProjectKey(3), &CellTakeRequest { take_id: 9, track_id: 1, clip_id: 2 }, 48_000, tx).unwrap();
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

    /// デバイスが止まっていて描画側から返事が無くても、閉じる頼みには分かっている所までで返事をする。
    #[test]
    fn 描画側の返事が無くても閉じる() {
        let mut hub = hub();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let project = ProjectKey(3);
        let _held = hub.start_cell(project, &CellTakeRequest { take_id: 9, track_id: 1, clip_id: 2 }, 48_000, tx);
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
