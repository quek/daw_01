//! 鳴らす素材の音の置き場。decode 済みのファイルと、録音しながら鳴らすメモリ ([`TakeMemory`]) を、同じ
//! [`AudioSourceBuffer`] として読ませる (`docs/plan_session_cell_recording.md` §4.4)。

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;

/// 素材 1 つの音 (ch ごとに並ぶ)。recv loop・decode の worker・描画が `Arc` で共有し、描画は中身を写さない。
pub struct AudioSourceBuffer {
    /// **このバッファの同一性**: 曲が指す、解決済みの絶対パス。
    ///
    /// `AudioClipRenderer::sources` の key である `AudioSourceId` は
    /// **Song スコープの名前**でしかない (`IdAllocators::next_audio_source_id`
    /// は project ごとに 1 から再採番される)。id 一致だけで前 renderer の
    /// バッファを再利用すると、別 project を開いたとき **前の project の音源が
    /// 鳴る**。再利用の可否はこの origin の一致で判定する (= キャッシュの
    /// 同一性はキャッシュされた値自身が持つ)。
    pub origin: PathBuf,
    pub sample_rate: u32,
    pcm: Pcm,
}

enum Pcm {
    /// decode 済み。
    Decoded(Vec<Vec<f32>>),
    /// 録音しながら鳴らす (録り終えた後も、同じ音なので decode し直さずにこのまま読む)。
    Take(Arc<TakeMemory>),
}

impl AudioSourceBuffer {
    /// 全部そろっている音 (`planes[ch][frame]`)。
    pub fn decoded(origin: PathBuf, sample_rate: u32, planes: Vec<Vec<f32>>) -> Self {
        Self { origin, sample_rate, pcm: Pcm::Decoded(planes) }
    }

    /// 録音中のメモリを、曲が `origin` と呼んでいる素材として読む。
    pub fn recording(origin: PathBuf, memory: Arc<TakeMemory>) -> Self {
        Self { origin, sample_rate: memory.sample_rate, pcm: Pcm::Take(memory) }
    }

    /// ch 1 本の、いま読める所まで (無い ch は空)。録音中は呼ぶたびに伸びうるので、1 回の描画では 1 度だけ取る。
    /// 終わりより先は無音として扱う。RT 安全 (atomic の load 1 つだけ)。
    #[inline]
    pub fn plane(&self, ch: usize) -> &[f32] {
        match &self.pcm {
            Pcm::Decoded(planes) => planes.get(ch).map_or(&[], Vec::as_slice),
            Pcm::Take(memory) => memory.plane(ch),
        }
    }

    #[cfg(test)]
    pub fn frames(&self) -> u64 {
        self.plane(0).len() as u64
    }
}

/// Decode an audio file into a planar `AudioSourceBuffer`. Delegates format
/// handling to `common::audio_decode` (symphonia), so daw_audio plays back
/// every format the GUI can import — WAV / AIFF / FLAC / MP3 / OGG / M4A
/// (r.md #19). File-backed sources are decoded **independently per process**
/// (no bulk PCM crosses the IPC wire — arch invariant #2 / §6.1 / §8.3); this
/// is the audio engine's copy of that decode.
pub fn decode_audio(path: &Path) -> Result<AudioSourceBuffer> {
    let decoded = common::audio_decode::decode_audio_file(path)
        .map_err(|e| anyhow::anyhow!("decode {}: {e}", path.display()))?;
    Ok(AudioSourceBuffer::decoded(path.to_path_buf(), decoded.sample_rate, decoded.samples))
}

/// 録音しながら鳴らすメモリ 1 本ぶん。書くのは [`TakeMemoryWriter`] 1 つだけで、書けた長さを `published` で公開する。
/// **公開した所は二度と書き換えない**ので、公開した範囲の slice は書き手が動いている間も読んでよい。
///
/// 上限の長さを最初に 0 のページとして借りる。実際に使うのは書いた所だけで、ページに最初に触るのは書き手
/// (RT は公開された範囲しか読まない)。
pub struct TakeMemory {
    sample_rate: u32,
    /// ch ごとの先頭。どれも `layout` で確保してある。
    planes: Vec<NonNull<f32>>,
    /// ch 1 本ぶんのフレーム数 (1 以上)。
    capacity: usize,
    layout: Layout,
    /// 全 ch で書き終えたフレーム数。
    published: AtomicUsize,
}

// SAFETY: 中身は `f32` だけで、公開した範囲は誰も書かず、未公開の範囲に触るのは `TakeMemoryWriter` 1 つだけ。
unsafe impl Send for TakeMemory {}
// SAFETY: 同上。公開は Release、読む側は Acquire なので、公開された範囲の書き込みは必ず見える。
unsafe impl Sync for TakeMemory {}

impl TakeMemory {
    /// `frames` フレームぶんを借りる (off-RT)。取れなければ、録音を始められない理由を返す (process は落とさない)。
    #[cfg_attr(not(test), expect(dead_code, reason = "セルへのオーディオの録音 (plan_session_cell_recording §10 の 5) が使う"))]
    pub fn allocate(sample_rate: u32, channels: u16, frames: u64) -> std::result::Result<(Arc<Self>, TakeMemoryWriter), String> {
        let denied = || format!("録音のためのメモリを確保できません ({channels} ch、{frames} フレーム)");
        let capacity = usize::try_from(frames).map_err(|_| denied())?;
        let layout = Layout::array::<f32>(capacity).map_err(|_| denied())?;
        if channels == 0 || capacity == 0 {
            return Err(denied());
        }
        // 途中の ch で取れなければ、そこまでの分は `Drop` が返す。
        let mut memory =
            Self { sample_rate, planes: Vec::with_capacity(usize::from(channels)), capacity, layout, published: AtomicUsize::new(0) };
        for _ in 0..channels {
            // SAFETY: `layout` の大きさは 0 でない (`capacity` は 1 以上)。
            let plane = unsafe { alloc_zeroed(layout) };
            memory.planes.push(NonNull::new(plane.cast()).ok_or_else(denied)?);
        }
        let memory = Arc::new(memory);
        Ok((Arc::clone(&memory), TakeMemoryWriter { memory, written: 0 }))
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.planes.len()
    }

    /// ch 1 本の、公開された範囲 (無い ch は空)。
    #[inline]
    pub fn plane(&self, ch: usize) -> &[f32] {
        let Some(plane) = self.planes.get(ch) else { return &[] };
        let len = self.published.load(Ordering::Acquire);
        // SAFETY: `len <= capacity` までは確保してあり (0 で初期化済み)、公開された範囲を書き換える者は居ない。
        // 確保は `self` と同じだけ生きる。
        unsafe { std::slice::from_raw_parts(plane.as_ptr(), len) }
    }
}

impl Drop for TakeMemory {
    fn drop(&mut self) {
        for plane in &self.planes {
            // SAFETY: `allocate` が同じ `layout` で確保した。
            unsafe { dealloc(plane.as_ptr().cast(), self.layout) };
        }
    }
}

/// [`TakeMemory`] のただ 1 つの書き手 (写せない)。
pub struct TakeMemoryWriter {
    memory: Arc<TakeMemory>,
    /// 書き終えて公開したフレーム数。
    written: usize,
}

impl TakeMemoryWriter {
    pub fn memory(&self) -> &Arc<TakeMemory> {
        &self.memory
    }

    /// 上限まで書いた (この先は [`append`](Self::append) が捨てる)。
    pub fn is_full(&self) -> bool {
        self.written == self.memory.capacity
    }

    /// ch が交互に並ぶ音を続きに書いて公開し、書いたフレーム数を返す。上限を超える分と、1 フレームに満たない
    /// 端数は捨てる。
    pub fn append(&mut self, interleaved: impl Iterator<Item = f32>) -> usize {
        let channels = self.memory.planes.len();
        let room = (self.memory.capacity - self.written) * channels;
        let mut samples = 0;
        for (i, s) in interleaved.take(room).enumerate() {
            let at = self.written + i / channels;
            // SAFETY: `at < capacity` (`take(room)`)。公開していない所なので読む者は居らず、書き手は自分だけ。
            unsafe { self.memory.planes[i % channels].add(at).write(s) };
            samples = i + 1;
        }
        let frames = samples / channels;
        self.written += frames;
        self.memory.published.store(self.written, Ordering::Release);
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(from: usize, to: usize) -> impl Iterator<Item = f32> {
        (from..to).flat_map(|i| [i as f32, -(i as f32)])
    }

    /// 書いている間に別のスレッドが読んでも、読めるのは書き終えた所だけで、中身は書いたとおり。前に取った範囲も
    /// 変わらない。
    #[test]
    fn 書いている間に読めるのは書き終えた所だけ() {
        const FRAMES: usize = 200_000;
        let (memory, mut writer) = TakeMemory::allocate(48_000, 2, FRAMES as u64).unwrap();
        let reader = std::thread::spawn({
            let buffer = AudioSourceBuffer::recording(PathBuf::from("/take.wav"), Arc::clone(&memory));
            move || {
                let mut seen = 0;
                while seen < FRAMES {
                    // R を先に取る: 1 フレームは全 ch を書いてから公開するので、後で取った L の方が短いことは無い。
                    let (r, l) = (buffer.plane(1), buffer.plane(0));
                    assert!(l.len() >= r.len() && r.len() >= seen);
                    assert!((seen..r.len()).all(|i| l[i] == i as f32 && r[i] == -(i as f32)));
                    seen = r.len();
                }
                (0..FRAMES).all(|i| buffer.plane(0)[i] == i as f32)
            }
        });
        let mut at = 0;
        while at < FRAMES {
            let to = (at + 997).min(FRAMES);
            assert_eq!(writer.append(stereo(at, to)), to - at);
            at = to;
        }
        assert!(reader.join().unwrap());
    }

    /// 上限を超えた分は書かず、そこまでの音はそのまま残る。
    #[test]
    fn 上限を超えた分は打ち切る() {
        let (memory, mut writer) = TakeMemory::allocate(48_000, 2, 10).unwrap();
        assert_eq!(writer.append(stereo(0, 7)), 7);
        assert!(!writer.is_full());
        assert_eq!(writer.append(stereo(7, 20)), 3);
        assert!(writer.is_full());
        assert_eq!(writer.append(stereo(20, 30)), 0);
        assert_eq!(memory.plane(0), (0..10).map(|i| i as f32).collect::<Vec<_>>());
        assert_eq!(memory.plane(1).len(), 10);
        assert!(memory.plane(2).is_empty(), "無い ch は空");
    }

    /// 取れない大きさは、落ちずに理由を返す (確保の計算で溢れる大きさも、OS が断る大きさも)。
    #[test]
    fn メモリが取れなければ理由を返す() {
        for frames in [u64::MAX, isize::MAX as u64 / 4, 0] {
            let reason = TakeMemory::allocate(48_000, 2, frames).err().expect("取れない");
            assert!(reason.contains("メモリ"), "{reason}");
        }
    }
}
