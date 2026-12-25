//! 抽象図形が反応する「音の特徴」 (`docs/plan_vis_figures.md` §3)。
//!
//! 音の列 (いまの時刻で終わる mono) を 10 ms ごとの列に分け、列ごとに帯域の強さ (dB) を測ってキャッシュする。
//! フレームごとの値 (音域ごとの強さ・立ち上がり・行) は、**直前 [`READ_SECS`] 秒の列だけから毎回計算し直す** —
//! 前のフレームの状態を持たないので、シークしても、書き出しの fps が違っても、同じ音からは同じ値になる。
//!
//! 音量は自動で揃える: 直前の一番強い音を基準 (ゆっくり下がる) にして、そこからの差で 0..1 にする。音域ごとにも
//! 揃えるので、低音の無いトラック (歌など) でも「低域」が動く。

use std::collections::VecDeque;
use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

use crate::chord_audio_detect::ChromaMeter;

pub const BANDS: usize = 48;
/// 帯の範囲 (Hz、log 等間隔)。
const F_LO: f32 = 40.0;
const F_HI: f32 = 14_000.0;
/// 1 秒の列の数。
const COLS_PER_SEC: u32 = 100;
/// 絵に使う、遡る長さ (秒)。
pub const WINDOW_SECS: f32 = 8.0;
/// その前に、音量の基準を立ち上げるのに読む長さ (秒)。絵には使わない。
const WARMUP_SECS: f32 = 2.5;
/// 読む音の長さ (秒)。
pub const READ_SECS: f32 = WINDOW_SECS + WARMUP_SECS;
/// 0..1 に写す dB の幅。
const RANGE_DB: f32 = 44.0;
/// 音量の基準が下がる速さ (dB / 秒) と下限。
const REF_FALL_DB: f32 = 2.5;
const REF_FLOOR_DB: f32 = -46.0;
const SILENCE_DB: f32 = -120.0;
/// chroma は 1 回の FFT が長いので、列をこの数だけ飛ばして測る。
const CHROMA_STRIDE: i64 = 4;

struct Col {
    k: i64,
    /// 帯ごとの最大振幅 (dB、高域ほど持ち上げてある)。
    db: [f32; BANDS],
    chroma: [f32; 12],
}

/// 音の立ち上がり 1 つ。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Onset {
    /// 何秒前か。
    pub age: f32,
    /// 0..1。
    pub strength: f32,
    /// 音の高さの重心 (0 = 低い、1 = 高い)。
    pub tone: f32,
    /// 粒の散り方を変えるための番号 (曲の中の位置)。
    pub id: u32,
}

/// いまの瞬間の特徴 (全部 0..1)。
#[derive(Debug, Clone, Default)]
pub struct Features {
    pub loud: f32,
    pub low: f32,
    pub mid: f32,
    pub high: f32,
    /// ゆっくりした音量 (約 1 秒)。
    pub swell: f32,
    /// 音の高さの重心 (ゆっくり)。
    pub tone: f32,
    pub bands: Vec<f32>,
    /// 戻りの遅い帯の強さ (山の頂点の印)。
    pub hold: Vec<f32>,
    /// 新しい順。
    pub onsets: Vec<Onset>,
}

/// device 1 つぶんの解析器。
#[derive(Default)]
pub struct Analyzer {
    sample_rate: u32,
    hop: u64,
    fft: Option<(Arc<dyn RealToComplex<f32>>, Vec<f32>)>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    chroma: Option<ChromaMeter>,
    cols: VecDeque<Col>,
    /// 列ごとの帯の強さ (0..1、古い順。`cols` と同じ並び)。フレームごとに作り直す。
    norm: Vec<[f32; BANDS]>,
    /// 最後の列からいままでの秒。
    lag: f32,
    /// 列の番号に足すと「曲の頭からの列」になる数 ([`Self::anchor`])。
    origin: i64,
    /// 前回の [`Self::anchor`] の曲の時刻。
    anchored_at: Option<f64>,
}

/// 帯 `i` の下端の周波数。
fn band_hz(i: usize) -> f32 {
    F_LO * (F_HI / F_LO).powf(i as f32 / BANDS as f32)
}

/// 帯 `i` の中心が `hz` より下か。
fn below(i: usize, hz: f32) -> bool {
    band_hz(i) < hz
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 上がるときは即座に、下がるときは `release` 秒の時定数で追う値の、いまの値。最後の列からの端数 `lag` 秒は、鳴り続けて
/// いる音 (最後の列) には掛けず、前から残っている分だけを下げる (掛けると、一定の音でもコマごとに揺れる)。
fn envelope(xs: impl Iterator<Item = f32>, release: f32, lag: f32) -> f32 {
    let fall = (-1.0 / (COLS_PER_SEC as f32 * release)).exp();
    let (before, last) = xs.fold((0.0f32, 0.0f32), |(e, last), x| (last.max(e) * fall, x));
    last.max(before * (-lag / release).exp())
}

/// 音量の基準に入れる重み。窓の古い端で 0 から立ち上げる — 大きい音が窓から出た瞬間に基準が跳ばないように。
fn reference_weight(i: usize) -> f32 {
    smoothstep(0.0, WARMUP_SECS * COLS_PER_SEC as f32, i as f32)
}

impl Analyzer {
    /// 列の番号を曲の時刻に結びつける (行の区切りと立ち上がりの番号が、再生のたび・live と書き出しで同じ場所に来る)。
    /// 曲の時刻と音の届く時刻は少し揺れるので、大きくずれた (シーク・再生の開始) ときだけ結び直す。止まっている
    /// 間は結び直さない (音だけが進む)。
    pub fn anchor(&mut self, song_secs: f64, end: u64, sample_rate: u32) {
        const SLACK: i64 = 15;
        let moved = self.anchored_at.replace(song_secs) != Some(song_secs);
        let cols = |secs: f64| (secs * f64::from(COLS_PER_SEC)).round() as i64;
        let want = cols(song_secs) - cols(end as f64 / f64::from(sample_rate.max(1)));
        if moved && (want - self.origin).abs() > SLACK {
            self.origin = want;
        }
    }

    /// 絶対サンプル `end` で終わる `samples` まで列を進める。`want_chroma` = 和音の強さも測る。
    pub fn update(&mut self, samples: &[f32], end: u64, sample_rate: u32, want_chroma: bool) {
        let sample_rate = sample_rate.max(8_000);
        if self.sample_rate != sample_rate {
            *self = Self {
                sample_rate,
                hop: u64::from(sample_rate / COLS_PER_SEC),
                origin: self.origin,
                anchored_at: self.anchored_at,
                ..Self::default()
            };
        }
        if want_chroma && self.chroma.is_none() {
            self.chroma = Some(ChromaMeter::new(sample_rate));
            self.cols.clear();
        }
        let (planned, window) = self.fft.get_or_insert_with(|| {
            // 約 43 ms (48 kHz で 2048)。低域の分解能と立ち上がりの速さの折り合い。
            let n = ((sample_rate as f32 * 0.04) as usize).next_power_of_two();
            let window = (0..n).map(|k| crate::master_meter::settings::SpectrumWindow::Hann.coefficient(k, n)).collect();
            (RealFftPlanner::new().plan_fft_forward(n), window)
        });
        let k_end = (end / self.hop) as i64;
        let n_cols = (READ_SECS * COLS_PER_SEC as f32) as i64;
        let k_start = k_end - n_cols + 1;
        // 巻き戻った (書き出しのやり直し) なら作り直す。
        if self.cols.back().is_some_and(|c| c.k > k_end) {
            self.cols.clear();
        }
        while self.cols.front().is_some_and(|c| c.k < k_start) {
            self.cols.pop_front();
        }
        let first = self.cols.back().map_or(k_start, |c| c.k + 1).max(k_start);
        for k in first..=k_end {
            let back = (end as i64 - k * self.hop as i64) as usize;
            let mut col = Col { k, db: [SILENCE_DB; BANDS], chroma: [0.0; 12] };
            if k > 0 && back < samples.len() {
                let upto = &samples[..samples.len() - back];
                measure(planned.as_ref(), window, upto, sample_rate, &mut self.input, &mut self.output, &mut col.db);
                if let Some(chroma) = self.chroma.as_mut().filter(|_| want_chroma) {
                    col.chroma = match self.cols.back() {
                        Some(prev) if k % CHROMA_STRIDE != 0 => prev.chroma,
                        _ => chroma.measure(upto),
                    };
                }
            }
            self.cols.push_back(col);
        }
        self.lag = (end as i64 - k_end * self.hop as i64) as f32 / sample_rate as f32;
        self.normalize();
    }

    /// 列の dB を、その時点までの一番強い音を基準に 0..1 へ写す。
    fn normalize(&mut self) {
        self.norm.clear();
        let mut reference = REF_FLOOR_DB;
        for (i, col) in self.cols.iter().enumerate() {
            let peak = col.db.iter().copied().fold(SILENCE_DB, f32::max);
            let weighted = REF_FLOOR_DB + (peak - REF_FLOOR_DB).max(0.0) * reference_weight(i);
            reference = weighted.max(reference - REF_FALL_DB / COLS_PER_SEC as f32).max(REF_FLOOR_DB);
            // 無音に近い所の雑音は持ち上げない。
            let gate = smoothstep(-76.0, -58.0, peak);
            self.norm.push(col.db.map(|db| ((db - reference) / RANGE_DB + 1.0).clamp(0.0, 1.0) * gate));
        }
    }

    /// 窓の中がずっと無音か。
    pub fn is_silent(&self) -> bool {
        self.norm.iter().all(|n| n.iter().all(|v| *v <= 0.0))
    }

    pub fn features(&self) -> Features {
        let lag = self.lag;
        let range = |lo: f32, hi: f32| -> Vec<f32> {
            let ids: Vec<usize> = (0..BANDS).filter(|&i| !below(i, lo) && below(i, hi)).collect();
            let mut reference = 0.0f32;
            self.norm
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let level = (ids.iter().map(|&i| n[i] * n[i]).sum::<f32>() / ids.len().max(1) as f32).sqrt();
                    // 音域の中でも、直前の一番強い所を 1 に揃える (下限つき — 鳴っていない音域は動かさない)。
                    reference = (level * reference_weight(i)).max(reference * 0.9988).max(0.22);
                    (level / reference).min(1.0).powf(1.8)
                })
                .collect()
        };
        let (low, mid, high, all) = (range(0.0, 170.0), range(170.0, 2_400.0), range(2_400.0, 1e9), range(0.0, 1e9));
        let band_env = |release: f32| -> Vec<f32> {
            (0..BANDS)
                .map(|i| envelope(self.norm.iter().skip(self.norm.len().saturating_sub(200)).map(|n| n[i]), release, lag))
                .collect()
        };
        // ゆっくりした量は、過去ほど軽い重み付き平均。
        let slow = |xs: &[f32], secs: f32| -> f32 {
            let (mut num, mut den) = (0.0f32, 0.0f32);
            for (i, x) in xs.iter().rev().enumerate() {
                let t = i as f32 / (COLS_PER_SEC as f32 * secs);
                // 立ち上がりを丸める (t = 0 で重み 0 の山なり)。
                let w = t * (-t * 2.0).exp();
                num += x * w;
                den += w;
            }
            if den > 0.0 { num / den } else { 0.0 }
        };
        let tones: Vec<f32> = self
            .norm
            .iter()
            .map(|n| {
                let sum: f32 = n.iter().map(|v| v * v).sum();
                let at: f32 = n.iter().enumerate().map(|(i, v)| v * v * i as f32).sum();
                if sum > 0.05 { at / sum / (BANDS - 1) as f32 } else { 0.4 }
            })
            .collect();
        Features {
            loud: envelope(all.iter().copied(), 0.22, lag),
            low: envelope(low.iter().copied(), 0.28, lag),
            mid: envelope(mid.iter().copied(), 0.24, lag),
            high: envelope(high.iter().copied(), 0.16, lag),
            swell: slow(&all, 0.7),
            tone: slow(&tones, 0.9),
            bands: band_env(0.17),
            hold: band_env(0.75),
            onsets: self.onsets(),
        }
    }

    /// 音の立ち上がり (帯の強さの増え方の山)。新しい順。
    fn onsets(&self) -> Vec<Onset> {
        const STEP: usize = 2;
        /// 山と判定するのに見る前後の列の数。後ろは少なく (いま鳴った音にすぐ反応する)。
        const BEFORE: usize = 4;
        const AFTER: usize = 2;
        /// この間隔 (列) より近い、強い山の後ろの弱い山は採らない。
        const GAP: usize = 9;
        let n = self.norm.len();
        let rise = |i: usize| -> f32 {
            if i < STEP {
                return 0.0;
            }
            self.norm[i].iter().zip(&self.norm[i - STEP]).map(|(a, b)| (a - b).max(0.0)).sum::<f32>() / BANDS as f32
        };
        let flux: Vec<f32> = (0..n).map(rise).collect();
        let mut out: Vec<Onset> = Vec::new();
        // 山の候補 (間隔を見る前)。
        let mut peaks: Vec<usize> = Vec::new();
        for i in BEFORE..n.saturating_sub(AFTER) {
            let x = flux[i];
            let recent = &flux[i.saturating_sub(50)..i];
            let mean = recent.iter().sum::<f32>() / recent.len().max(1) as f32;
            let is_peak = flux[i - BEFORE..i].iter().all(|v| *v < x) && flux[i + 1..=i + AFTER].iter().all(|v| *v <= x);
            if !is_peak || x < mean * 1.6 + 0.035 {
                continue;
            }
            // すぐ前にはっきり強い候補があれば採らない (同じくらいなら、細かい連打として両方採る)。採ったかどうかではなく候補だけで決めるので、古い山が窓から出ても
            // 新しい山の採否は変わらない。
            let crowded = peaks.iter().rev().take_while(|p| i - **p < GAP).any(|p| flux[*p] > x * 1.3);
            peaks.push(i);
            if crowded {
                continue;
            }
            let (mut num, mut den) = (0.0f32, 0.0f32);
            for (b, (a, p)) in self.norm[i].iter().zip(&self.norm[i - STEP]).enumerate() {
                let d = (a - p).max(0.0) * a;
                num += d * b as f32;
                den += d;
            }
            out.push(Onset {
                age: self.age(i),
                strength: smoothstep(0.02, 0.26, x),
                tone: if den > 0.0 { num / den / (BANDS - 1) as f32 } else { 0.5 },
                // 80 ms 刻み。再生では曲の時刻と音のずれが数十 ms 残るので、書き出しと散り方が違うことはある。
                id: ((self.cols[i].k + self.origin).div_euclid(8)) as u32,
            });
        }
        out.reverse();
        out
    }

    /// `i` 番目の列が何秒前か。
    fn age(&self, i: usize) -> f32 {
        (self.norm.len() - 1 - i) as f32 / COLS_PER_SEC as f32 + self.lag
    }

    /// 帯の強さを `rows` 行 (0 = いま積もっている行、以降は古い順) と、いまの行の進み (0..1)、いまの行の番号。
    /// `row_at` は曲の時刻 (秒) → 曲頭からの行数。行はこの行数で区切るので、時間が進むと行がそのまま奥へ流れる。
    pub fn rows(&self, rows: usize, row_at: impl Fn(f64) -> f64) -> (Vec<[f32; BANDS]>, f32, f32) {
        let mut out = vec![[0.0f32; BANDS]; rows];
        let Some(last) = self.cols.back() else { return (out, 0.0, 0.0) };
        let secs = |k: i64| (k + self.origin) as f64 / f64::from(COLS_PER_SEC);
        let head = row_at(secs(last.k) + f64::from(self.lag));
        let now = head.floor();
        for (col, norm) in self.cols.iter().zip(&self.norm).rev() {
            let row = (now - row_at(secs(col.k)).floor()) as usize;
            let Some(dst) = out.get_mut(row) else { break };
            for (d, v) in dst.iter_mut().zip(norm) {
                *d = d.max(*v);
            }
        }
        (out, (head - now) as f32, now as f32)
    }

    /// `ages` (小さい順、秒) のそれぞれの時点での 12 音の強さ (0..1、いちばん強い音が基準)。
    /// `release` 秒の時定数で入れ替わる。
    pub fn chroma_at(&self, ages: &[f32], release: f32) -> Vec<[f32; 12]> {
        let n = self.cols.len();
        // 各時点の列の番号 (その列まで進めた値を写す)。1 回なめるだけで全部の時点を取る。
        let stops: Vec<usize> =
            ages.iter().map(|age| n.saturating_sub(1 + ((age - self.lag).max(0.0) * COLS_PER_SEC as f32) as usize)).collect();
        let mut out = vec![[0.0f32; 12]; ages.len()];
        let mut reference = 0.004f32;
        let mut env = [0.0f32; 12];
        let follow = 1.0 - (-1.0 / (COLS_PER_SEC as f32 * release)).exp();
        for (i, col) in self.cols.iter().enumerate() {
            for (e, c) in env.iter_mut().zip(col.chroma) {
                *e += (c - *e) * follow;
            }
            let mut sorted = env;
            sorted.sort_unstable_by(f32::total_cmp);
            let top = sorted[11];
            reference = top.max(reference * 0.998).max(0.004);
            for (dst, _) in out.iter_mut().zip(&stops).filter(|(_, stop)| **stop == i) {
                // 倍音と響きの残りは 下位に沈む。6 番目の強さを 0 にして、鳴っている数音だけを残す。
                let floor = sorted[6];
                *dst = env.map(|e| smoothstep(0.04, 0.45, (e - floor) / (reference - floor).max(0.004)));
            }
        }
        out
    }
}

/// `upto` の末尾の窓の帯ごとの強さ (dB)。
fn measure(
    plan: &dyn RealToComplex<f32>,
    window: &[f32],
    upto: &[f32],
    sample_rate: u32,
    input: &mut Vec<f32>,
    output: &mut Vec<Complex<f32>>,
    db: &mut [f32; BANDS],
) {
    let n = window.len();
    input.clear();
    input.resize(n.saturating_sub(upto.len()), 0.0);
    input.extend_from_slice(&upto[upto.len().saturating_sub(n)..]);
    for (x, w) in input.iter_mut().zip(window) {
        *x *= w;
    }
    output.resize(n / 2 + 1, Complex::default());
    if plan.process(input, output).is_err() {
        return;
    }
    let bin = |hz: f32| ((hz * n as f32 / sample_rate as f32).round() as usize).clamp(1, n / 2);
    for (i, out) in db.iter_mut().enumerate() {
        let (lo, hi) = (band_hz(i), band_hz(i + 1));
        let b0 = bin(lo);
        let b1 = bin(hi).max(b0);
        let peak = output[b0..=b1].iter().map(|c| c.norm()).fold(0.0f32, f32::max) * 4.0 / n as f32;
        // 音楽は高域ほど弱いので、オクターブあたり 2.5 dB 持ち上げて釣り合わせる。
        let tilt = 2.5 * ((lo * hi).sqrt() / 200.0).log2().max(0.0);
        *out = (20.0 * peak.max(1e-6).log10() + tilt).max(SILENCE_DB);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    /// 0.5 秒ごとに減衰する低い音 (4 秒)。
    fn kicks(gain: f32) -> Vec<f32> {
        (0..SR * 4)
            .map(|i| {
                let t = (i % (SR / 2)) as f32 / SR as f32;
                gain * (std::f32::consts::TAU * 70.0 * t).sin() * (-t * 18.0).exp()
            })
            .collect()
    }

    fn analyzed(samples: &[f32], upto: usize) -> Analyzer {
        let mut a = Analyzer::default();
        a.update(&samples[..upto], upto as u64, SR, false);
        a
    }

    #[test]
    fn every_kick_is_one_onset() {
        let s = kicks(0.5);
        let onsets = analyzed(&s, s.len()).features().onsets;
        assert_eq!(onsets.len(), 8, "{onsets:?}");
        for pair in onsets.windows(2) {
            assert!((pair[1].age - pair[0].age - 0.5).abs() < 0.03, "{onsets:?}");
        }
    }

    /// 細かい連打 (79 ms 間隔) が窓より長く続いても、時間が進むだけで過去の立ち上がりが入れ替わらない。
    #[test]
    fn a_long_fast_roll_keeps_its_onsets() {
        let every = SR as usize * 79 / 1_000;
        let s: Vec<f32> = (0..SR as usize * 14)
            .map(|i| {
                let t = (i % every) as f32 / SR as f32;
                0.4 * (std::f32::consts::TAU * 5_000.0 * t).sin() * (-t * 90.0).exp()
            })
            .collect();
        let mut a = Analyzer::default();
        let mut last: Option<Vec<f32>> = None;
        for step in 0..60 {
            let end = SR as usize * 13 + step * 480;
            a.update(&s[..end], end as u64, SR, false);
            let at = end as f32 / SR as f32;
            // 直近と窓の端は出入りするので、その内側を見る。
            let times: Vec<f32> = a.features().onsets.iter().map(|o| at - o.age).filter(|t| (10.0..12.8).contains(t)).collect();
            assert!(times.len() > 15, "{times:?}");
            if let Some(last) = &last {
                let same = last.len() == times.len() && last.iter().zip(&times).all(|(a, b)| (a - b).abs() < 0.005);
                assert!(same, "step {step}: {last:?} -> {times:?}");
            }
            last = Some(times);
        }
    }

    /// 自動の音量: 34 dB 小さい同じ音でも、図形に届く強さはほぼ同じ。
    #[test]
    fn quiet_audio_moves_as_much_as_loud_audio() {
        let at = SR as usize * 3 + 2_400;
        let (loud, quiet) = (analyzed(&kicks(0.8), at).features(), analyzed(&kicks(0.016), at).features());
        assert!(loud.low > 0.5, "{loud:?}");
        assert!((loud.low - quiet.low).abs() < 0.15, "loud {} quiet {}", loud.low, quiet.low);
    }

    /// 少しずつ進めても (live)、途中から 1 回で計算しても (シーク / 書き出し)、同じ値になる。
    #[test]
    fn features_do_not_depend_on_how_we_got_here() {
        let s = kicks(0.5);
        let upto = SR as usize * 3 + 777;
        let mut stepped = Analyzer::default();
        let mut pos = 0;
        while pos < upto {
            pos = (pos + 1_601).min(upto);
            stepped.update(&s[..pos], pos as u64, SR, false);
        }
        let (a, b) = (stepped.features(), analyzed(&s, upto).features());
        assert_eq!(a.onsets, b.onsets);
        assert_eq!((a.loud, a.low, a.swell, a.bands), (b.loud, b.low, b.swell, b.bands));
    }

    #[test]
    fn silence_is_still() {
        let f = analyzed(&vec![0.0; SR as usize], SR as usize).features();
        assert_eq!((f.loud, f.low, f.mid, f.high, f.onsets.len()), (0.0, 0.0, 0.0, 0.0, 0));
    }
}
