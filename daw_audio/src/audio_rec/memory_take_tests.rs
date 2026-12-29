//! 録りながら鳴らす録音の書き手を、tap から通す。入力の値は [`super::tests`] と同じ「デバイスのフレーム番号」。

use std::path::Path;

use super::memory_take::MemoryTake;
use super::tests::{TempWav, read_wav, sample};
use super::*;
use crate::audio_source::{AudioSourceBuffer, TakeMemory};

const BLOCK: usize = 128;
const SR: u32 = 48_000;
/// 取り込みを始めるデバイスのフレーム (block の途中)。
const START: u64 = 200;

/// ステレオ 1 本の録音: tap → ring → [`MemoryTake`]。
struct Rig {
    tap: RecorderTap,
    ctl: Arc<TakeCtl>,
    take: MemoryTake,
    /// 鳴らす側が読む物。
    heard: AudioSourceBuffer,
    device_frame: u64,
}

impl Rig {
    fn new(path: &Path, limit: u64) -> Self {
        let (memory, writer) = TakeMemory::allocate(SR, 2, limit).unwrap();
        let (mut hub, tap) = channel();
        let ctl = Arc::new(TakeCtl::new(1, ProjectKey(1)));
        ctl.start.store(START, Ordering::Release);
        let (tx, rx) = rtrb::RingBuffer::new(SR as usize * 2);
        let dropped = Arc::new(AtomicU64::new(0));
        let lane = TakeLane { left: 0, right: 1, stereo: true, tx, gap: 0, dropped: Arc::clone(&dropped) };
        assert!(hub.take_tx.push(TakeSet { ctl: Arc::clone(&ctl), lanes: vec![lane], next: NOT_SET }).is_ok());
        let take = MemoryTake::new(9, path.to_path_buf(), rx, dropped, writer);
        Self { tap, ctl, take, heard: AudioSourceBuffer::recording(path.to_path_buf(), memory), device_frame: 0 }
    }

    fn callbacks(&mut self, n: usize) {
        for _ in 0..n {
            let d = self.device_frame;
            let chans: Vec<Vec<f32>> = (0..2u16).map(|c| (0..BLOCK as u64).map(|i| sample(c, d + i)).collect()).collect();
            self.tap.capture_block(d, BLOCK, |ch| chans.get(usize::from(ch)).map(Vec::as_slice));
            self.device_frame += BLOCK as u64;
        }
    }

    /// 鳴らす側から、頭の `frames` フレームだけが録ったとおりに読める。
    fn assert_heard(&self, frames: u64) {
        for ch in 0..2u16 {
            let plane = self.heard.plane(usize::from(ch));
            assert_eq!(plane.len() as u64, frames, "ch {ch}");
            assert!(plane.iter().zip(START..).all(|(&s, d)| s == sample(ch, d)), "ch {ch}");
        }
    }

    /// デバイスの今の位置までに録れるはずのフレーム数。
    fn captured(&self) -> u64 {
        self.device_frame - START
    }
}

fn assert_wav(path: &Path, frames: u64) {
    let (spec, samples) = read_wav(path);
    assert_eq!((spec.channels, spec.sample_rate, spec.bits_per_sample), (2, SR, 32));
    assert_eq!(samples.len() as u64, frames * 2);
    for (frame, d) in samples.as_chunks::<2>().0.iter().zip(START..) {
        assert_eq!(*frame, [sample(0, d), sample(1, d)], "デバイスのフレーム {d}");
    }
}

/// 録っている間に、書き手が読んだ所までが鳴らす側から読める。書き手が遅れている間は伸びず、追いつけば続きが正しい
/// 位置に入る。終われば同じ中身が WAV に入っている。
#[test]
fn 録りながら読めて_遅れても位置がずれず_wav_と同じ中身になる() {
    let wav = TempWav::new("memory");
    let mut rig = Rig::new(&wav.0, u64::from(SR));
    rig.callbacks(3);
    rig.assert_heard(0);
    let mut written = rig.take.drain();
    rig.assert_heard(rig.captured());

    // 書き手が 50 block 遅れる。
    let before = rig.captured();
    rig.callbacks(50);
    rig.assert_heard(before);
    written += rig.take.drain();
    rig.assert_heard(rig.captured());

    let end = START + 7_001;
    rig.ctl.end.store(end, Ordering::Release);
    rig.callbacks(10);
    written += rig.take.drain();
    rig.assert_heard(7_001);
    assert_eq!(written, 7_001);
    assert_eq!(rig.take.take_peaks().unwrap().peaks.len(), 7_001 / common::audio_take::TAKE_PEAK_FRAMES as usize);

    let result = rig.take.finish();
    assert_eq!((result.track_id, result.frames, result.dropped_frames, result.error), (9, 7_001, 0, None));
    assert_wav(&wav.0, 7_001);
}

/// 上限まで録ったら、その先は鳴らす側にも WAV にも入らない。
#[test]
fn 上限で打ち切っても_そこまでの音は両方に残る() {
    let wav = TempWav::new("memory_limit");
    let mut rig = Rig::new(&wav.0, 1_000);
    rig.callbacks(6);
    rig.take.drain();
    assert!(!rig.take.is_full());
    for _ in 0..5 {
        rig.callbacks(4);
        rig.take.drain();
    }
    assert!(rig.take.is_full());
    rig.assert_heard(1_000);
    let result = rig.take.finish();
    assert_eq!((result.frames, result.error), (1_000, None));
    assert_wav(&wav.0, 1_000);
}

/// WAV を作れない・途中で書けなくなる (`/dev/full`) のどちらでも、鳴らす方は最後まで録れる。理由は結果に載る。
#[test]
fn wav_が書けなくても鳴らす音は欠けない() {
    let blocked = TempWav::new("memory_not_a_dir");
    std::fs::write(&blocked.0, b"").unwrap();
    let full = TempWav::new("memory_full");
    std::os::unix::fs::symlink("/dev/full", &full.0).unwrap();
    for path in [blocked.0.join("take.wav"), full.0.clone()] {
        let mut rig = Rig::new(&path, u64::from(SR));
        for _ in 0..40 {
            rig.callbacks(5);
            rig.take.drain();
        }
        rig.assert_heard(rig.captured());
        assert!(rig.take.finish().error.is_some(), "{}", path.display());
    }
}

/// ディスクが詰まっていて、ファイルを開く所から返ってこない間も、鳴らす方は進む。詰まりが解ければ結果が返る。
/// (相手の居ない FIFO は、書く側が開く所で止まる)
#[test]
fn ディスクが詰まっている間も鳴らす音は進む() {
    use std::os::unix::ffi::OsStrExt;
    let fifo = TempWav::new("memory_stuck");
    let name = std::ffi::CString::new(fifo.0.as_os_str().as_bytes()).unwrap();
    // SAFETY: NUL 終端の文字列を渡すだけ。
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let mut rig = Rig::new(&fifo.0, u64::from(SR));
    for _ in 0..40 {
        rig.callbacks(5);
        rig.take.drain();
    }
    rig.assert_heard(rig.captured());
    let reader = std::thread::spawn({
        let path = fifo.0.clone();
        move || std::io::copy(&mut std::fs::File::open(path).unwrap(), &mut std::io::sink())
    });
    // FIFO には WAV のヘッダを書き直せないので、結果は失敗になる。
    assert!(rig.take.finish().error.is_some());
    reader.join().unwrap().unwrap();
}

/// `finish` を呼ばずに捨てても、そこまでの音は WAV に残る。
#[test]
fn 終わらせずに捨てても_wav_は閉じられる() {
    let wav = TempWav::new("memory_dropped");
    let mut rig = Rig::new(&wav.0, u64::from(SR));
    rig.callbacks(20);
    rig.take.drain();
    let frames = rig.captured();
    let Rig { take, heard, .. } = rig;
    drop((take, heard));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while hound::WavReader::open(&wav.0).map_or(0, |r| u64::from(r.duration())) < frames {
        assert!(std::time::Instant::now() < deadline, "WAV が閉じられない");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_wav(&wav.0, frames);
}
