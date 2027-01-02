//! 中身 (と、ファイルに埋まっている印) から分かること。

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use common::audio_decode::{DecodeError, decode_mono_head};
use realfft::RealFftPlanner;

use super::{Key, Shape, Tag, TagSet, is_whole_beats};

/// 聴く長さ (秒)。曲や長い録音は頭だけで決める。
const HEAD_SECS: f64 = 40.0;
/// 長さを数える上限 (秒)。
const MAX_SECS: f64 = 3_600.0;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SoundFacts {
    pub secs: f32,
    pub shape: Option<Shape>,
    /// 音の様子からの種類 (短い打楽器だけ)。
    pub tags: TagSet,
    /// ファイルの印 (ACID) の拍数からの BPM。
    pub marked_bpm: Option<f32>,
    pub marked_key: Option<Key>,
    pub guessed_bpm: Option<f32>,
    pub guessed_key: Option<Key>,
    /// 鳴っている音名の bit (0 = C)。
    pub heard: u16,
}

impl SoundFacts {
    #[must_use]
    pub fn hears(&self, tonic: u8) -> bool {
        self.heard & 1 << (tonic % 12) != 0
    }
}

pub fn listen(path: &Path, keep_going: &dyn Fn() -> bool) -> Result<SoundFacts, DecodeError> {
    let head = decode_mono_head(path, HEAD_SECS, MAX_SECS, keep_going)?;
    let secs = (head.frames as f64 / f64::from(head.sample_rate.max(1))) as f32;
    Ok(judge(&head.samples, head.sample_rate, secs, acid(path).unwrap_or_default()))
}

/// 音 (モノラル) から見立てる。`secs` = ファイル全体の長さ。
fn judge(samples: &[f32], sample_rate: u32, secs: f32, acid: Acid) -> SoundFacts {
    let flux = Flux::of(samples, sample_rate);
    let guessed = flux.tempo(secs);
    let rings_out = rings_out(samples);
    let shape = match (acid.one_shot, acid.beats) {
        (true, _) => Some(Shape::OneShot),
        (false, Some(_)) => Some(Shape::Loop),
        _ if secs < 1.0 => Some(Shape::OneShot),
        _ if guessed.is_some_and(|g| g.fits_length) && !rings_out => Some(Shape::Loop),
        _ if rings_out && flux.hits <= 2 && secs < 12.0 => Some(Shape::OneShot),
        _ => None,
    };
    let chroma = crate::chord_audio_detect::chroma(&[samples.to_vec()], sample_rate);
    let top = chroma.iter().copied().fold(0.0, f64::max);
    let heard = (0..12).filter(|&i| top > 0.0 && chroma[i] > top * 0.35).fold(0, |bits, i| bits | 1 << i);
    SoundFacts {
        secs,
        shape,
        tags: if secs < 1.5 && flux.hits <= 2 { drum(samples, sample_rate) } else { TagSet::default() },
        marked_bpm: acid.beats.map(|b| b as f32 * 60.0 / secs).filter(|bpm| (50.0..=220.0).contains(bpm)),
        marked_key: acid.root.map(|tonic| Key { tonic, minor: None }),
        guessed_bpm: guessed.map(|g| g.bpm),
        guessed_key: key_of(&chroma),
        heard,
    }
}

/// 最後が無音へ消えているか (ループは鳴ったまま切れている)。
fn rings_out(samples: &[f32]) -> bool {
    let rms = |s: &[f32]| (s.iter().map(|x| x * x).sum::<f32>() / s.len().max(1) as f32).sqrt();
    let tail = samples.len() / 20;
    let loudest = samples.chunks(tail.max(1)).map(rms).fold(0.0, f32::max);
    rms(&samples[samples.len() - tail..]) < loudest * 0.02
}

// ---- 速さ ----

#[derive(Debug, Clone, Copy)]
struct Tempo {
    bpm: f32,
    /// 長さがちょうど拍で割れる。
    fits_length: bool,
}

/// 音の立ち上がりの並び。
struct Flux {
    /// 1 秒あたりの数。
    rate: f32,
    values: Vec<f32>,
    /// はっきりした立ち上がりの数。
    hits: usize,
}

impl Flux {
    fn of(samples: &[f32], sample_rate: u32) -> Self {
        const LEN: usize = 1_024;
        let hop = (sample_rate as usize / 100).max(1);
        let rate = sample_rate as f32 / hop as f32;
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(LEN);
        let (mut input, mut out) = (fft.make_input_vec(), fft.make_output_vec());
        let window: Vec<f32> = (0..LEN).map(|i| (std::f32::consts::PI * i as f32 / LEN as f32).sin()).collect();
        let mut before = vec![0.0f32; out.len()];
        let mut values = Vec::with_capacity(samples.len() / hop + 1);
        for start in (0..samples.len()).step_by(hop) {
            for (i, (slot, window)) in input.iter_mut().zip(&window).enumerate() {
                *slot = samples.get(start + i).copied().unwrap_or(0.0) * window;
            }
            if fft.process(&mut input, &mut out).is_err() {
                break;
            }
            let mut rise = 0.0;
            for (bin, last) in out.iter().zip(&mut before) {
                let level = (1.0 + 100.0 * bin.norm()).ln();
                rise += (level - *last).max(0.0);
                *last = level;
            }
            values.push(rise);
        }
        let top = values.iter().copied().fold(0.0, f32::max);
        let near = (rate * 0.06) as usize;
        let is_hit = |&i: &usize| {
            let (a, b) = (i.saturating_sub(near), (i + near + 1).min(values.len()));
            values[i] > top * 0.35 && values[a..b].iter().all(|v| *v <= values[i])
        };
        let hits = (0..values.len()).filter(is_hit).count();
        let mean = values.iter().sum::<f32>() / values.len().max(1) as f32;
        for v in &mut values {
            *v -= mean;
        }
        Self { rate, values, hits }
    }

    /// `secs` 離れたところとの似かた (1 = 同じ)。
    fn likeness(&self, secs: f32) -> f32 {
        let at = secs * self.rate;
        let (lag, part) = (at as usize, at.fract());
        let v = &self.values;
        if lag + 2 >= v.len() {
            return 0.0;
        }
        let n = v.len() - lag - 1;
        let sum: f32 = (0..n).map(|i| v[i] * (v[i + lag] * (1.0 - part) + v[i + lag + 1] * part)).sum();
        let power = v.iter().map(|x| x * x).sum::<f32>() * n as f32 / v.len() as f32;
        if power > 0.0 { sum / power } else { 0.0 }
    }

    fn tempo(&self, secs: f32) -> Option<Tempo> {
        if self.hits < 3 || secs < 1.0 {
            return None;
        }
        let score = |bpm: f32| {
            let beat = 60.0 / bpm;
            let fit = self.likeness(beat) + 0.5 * self.likeness(beat * 2.0) + 0.5 * self.likeness(beat * 4.0) + 0.5 * self.likeness(beat * 0.5);
            let octaves = (bpm / 120.0).log2();
            fit * (-octaves * octaves * 1.2).exp()
        };
        // ループは拍でちょうど切れている。
        let whole = [4.0f32, 8.0, 16.0, 32.0, 64.0, 12.0, 24.0].map(|beats| beats * 60.0 / secs);
        let best = |list: &mut dyn Iterator<Item = f32>| {
            list.filter(|bpm| (65.0..=180.0).contains(bpm)).map(|bpm| (score(bpm), bpm)).max_by(|a, b| a.0.total_cmp(&b.0))
        };
        let cut = best(&mut whole.into_iter());
        let free = best(&mut (0..460).map(|i| 65.0 + i as f32 * 0.25));
        match (cut, free) {
            (Some((a, bpm)), Some((b, _))) if secs < 70.0 && a > 0.25 && a > b * 0.7 => Some(Tempo { bpm, fits_length: true }),
            (_, Some((b, bpm))) if b > 0.6 && secs > 8.0 => Some(Tempo { bpm, fits_length: is_whole_beats(secs, bpm) }),
            _ => None,
        }
    }
}

// ---- 調 ----

/// 長調と短調の、主音からの音の出やすさ。
const MAJOR: [f64; 12] = [1.0, 0.0, 0.6, 0.0, 0.8, 0.5, 0.0, 0.9, 0.0, 0.6, 0.0, 0.5];
const MINOR: [f64; 12] = [1.0, 0.0, 0.5, 0.8, 0.0, 0.5, 0.0, 0.9, 0.5, 0.0, 0.5, 0.2];

/// 同じ音階でない 2 番目の候補との差が小さければ `None`。素材集の名前 (615 本) と比べて、答えたものの約 7 割が当たる線
/// (答えるのは約半分)。外れの多くは 5 度違い。
fn key_of(chroma: &[f64; 12]) -> Option<Key> {
    const SURE: f64 = 0.12;
    /// 素材は短調のものが多い。
    const MINOR_FIRST: f64 = 0.07;
    let top = chroma.iter().copied().fold(0.0, f64::max);
    if top <= 0.0 {
        return None;
    }
    // 強い音 1 つに引っ張られないように、平らにする。
    let heard = chroma.map(|c| (c / top).powf(0.4));
    let mut all: Vec<(f64, Key)> = (0..12u8)
        .flat_map(|tonic| [(MAJOR, false, 0.0), (MINOR, true, MINOR_FIRST)].map(|(shape, minor, first)| (tonic, shape, minor, first)))
        .map(|(tonic, shape, minor, first)| {
            let turned: [f64; 12] = std::array::from_fn(|i| shape[(i + 12 - usize::from(tonic)) % 12]);
            (correlation(&heard, &turned) + first, Key { tonic, minor: Some(minor) })
        })
        .collect();
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (score, key) = all[0];
    let other = all.iter().find(|(_, k)| !k.fits(key)).map_or(0.0, |(s, _)| *s);
    (score - other >= SURE).then_some(key)
}

fn correlation(a: &[f64; 12], b: &[f64; 12]) -> f64 {
    let mean = |v: &[f64; 12]| v.iter().sum::<f64>() / 12.0;
    let (ma, mb) = (mean(a), mean(b));
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        ab += (x - ma) * (y - mb);
        aa += (x - ma) * (x - ma);
        bb += (y - mb) * (y - mb);
    }
    if aa > 0.0 { ab / (aa * bb).sqrt() } else { 0.0 }
}

// ---- 打楽器 ----

/// 短い 1 発が、キックかハイハットらしいか。ほかの打楽器は互いに似ていて、音だけでは決められない。
fn drum(samples: &[f32], sample_rate: u32) -> TagSet {
    let (low, high, centre) = bands(samples, sample_rate);
    let mut out = TagSet::default();
    if low > 0.75 && centre < 400.0 {
        out.add(Tag::Kick);
    } else if high > 0.8 && centre > 6_000.0 {
        out.add(Tag::Hat);
    }
    out
}

/// 150 Hz より下と 4 kHz より上の強さの割合と、強さの重心 (Hz)。
fn bands(samples: &[f32], sample_rate: u32) -> (f32, f32, f32) {
    const LEN: usize = 2_048;
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(LEN);
    let (mut input, mut out) = (fft.make_input_vec(), fft.make_output_vec());
    let (mut low, mut high, mut all, mut centre) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for chunk in samples.chunks(LEN) {
        input.fill(0.0);
        for (i, (slot, x)) in input.iter_mut().zip(chunk).enumerate() {
            *slot = x * (std::f32::consts::PI * i as f32 / LEN as f32).sin();
        }
        if fft.process(&mut input, &mut out).is_err() {
            break;
        }
        for (k, bin) in out.iter().enumerate() {
            let (hz, power) = (k as f32 * sample_rate as f32 / LEN as f32, bin.norm_sqr());
            all += power;
            centre += power * hz;
            low += if hz < 150.0 { power } else { 0.0 };
            high += if hz > 4_000.0 { power } else { 0.0 };
        }
    }
    if all > 0.0 { (low / all, high / all, centre / all) } else { (0.0, 0.0, 0.0) }
}

// ---- ファイルの印 ----

/// WAV の `acid` チャンク。テンポの欄は既定値 (120) のままのものが多いので、拍の数だけを使う。
#[derive(Debug, Clone, Copy, Default)]
struct Acid {
    one_shot: bool,
    beats: Option<u32>,
    root: Option<u8>,
}

fn acid(path: &Path) -> Option<Acid> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff).ok()?;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" {
        return None;
    }
    // 壊れたファイルで回り続けない。
    for _ in 0..64 {
        let mut head = [0u8; 8];
        file.read_exact(&mut head).ok()?;
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        if &head[..4] != b"acid" {
            file.seek(SeekFrom::Current(i64::from(len) + i64::from(len & 1))).ok()?;
            continue;
        }
        let mut body = [0u8; 16];
        file.read_exact(&mut body).ok()?;
        let flags = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
        let root = u16::from_le_bytes([body[4], body[5]]);
        let beats = u32::from_le_bytes([body[12], body[13], body[14], body[15]]);
        let one_shot = flags & 1 != 0;
        return Some(Acid {
            one_shot,
            beats: (!one_shot && (1..=4_096).contains(&beats)).then_some(beats),
            root: (flags & 2 != 0).then_some((root % 12) as u8),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// `bpm` の 8 分音符で鳴る、拍ごとに強い音の並び (`beats` 拍でちょうど切れる)。
    fn clicks(bpm: f32, beats: usize) -> Vec<f32> {
        let step = 60.0 / bpm * RATE as f32 * 0.5;
        let mut out = vec![0.0; (step * 2.0 * beats as f32).round() as usize];
        for k in 0..beats * 2 {
            let (from, level) = ((k as f32 * step) as usize, if k % 2 == 0 { 0.8 } else { 0.3 });
            for (i, x) in out[from..].iter_mut().take(6_000).enumerate() {
                let t = i as f32 / RATE as f32;
                *x += level * (-t * 30.0).exp() * (t * 900.0 * std::f32::consts::TAU).sin();
            }
        }
        out
    }

    fn hear(samples: &[f32]) -> SoundFacts {
        judge(samples, RATE, samples.len() as f32 / RATE as f32, Acid::default())
    }

    #[test]
    fn a_loop_tells_its_tempo_and_a_hit_does_not() {
        for (bpm, beats) in [(128.0, 16), (93.0, 8), (140.0, 32)] {
            let facts = hear(&clicks(bpm, beats));
            let heard = facts.guessed_bpm.unwrap_or_else(|| panic!("{bpm}: {facts:?}"));
            assert!((heard - bpm).abs() < 0.5, "{bpm} を {heard} と聴いた");
        }
        let kick: Vec<f32> = (0..24_000).map(|i| i as f32 / RATE as f32).map(|t| (-t * 12.0).exp() * (t * 55.0 * std::f32::consts::TAU).sin()).collect();
        let facts = hear(&kick);
        assert_eq!((facts.shape, facts.guessed_bpm), (Some(Shape::OneShot), None));
        assert!(facts.tags.has(Tag::Kick), "{facts:?}");
    }

    #[test]
    fn a_cadence_tells_its_key() {
        // Am - F - G - Am
        let chords = [[57, 60, 64], [53, 57, 60], [55, 59, 62], [57, 60, 64]];
        let samples: Vec<f32> = (0..RATE as usize * 4)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                chords[i / RATE as usize].iter().map(|n| (t * 440.0 * ((n - 69) as f32 / 12.0).exp2() * std::f32::consts::TAU).sin() * 0.2).sum()
            })
            .collect();
        let key = hear(&samples).guessed_key.expect("調");
        assert!(key.fits(Key { tonic: 9, minor: Some(true) }), "{key:?}");
    }

    #[test]
    fn the_acid_mark_gives_the_beats() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        let body = |flags: u32, root: u16, beats: u32| {
            let mut b = flags.to_le_bytes().to_vec();
            b.extend(root.to_le_bytes());
            b.extend([0; 6]);
            b.extend(beats.to_le_bytes());
            b.extend([0; 8]);
            b
        };
        for (flags, beats, want) in [(2, 8, (false, Some(8), Some(9))), (1, 8, (true, None, None))] {
            let body = body(flags, 57, beats);
            let mut file = b"RIFF\0\0\0\0WAVELIST\x03\0\0\0abc\0acid\x18\0\0\0".to_vec();
            file.extend(body);
            std::fs::write(&path, file).unwrap();
            let acid = acid(&path).unwrap();
            assert_eq!((acid.one_shot, acid.beats, acid.root), want);
        }
    }
}
