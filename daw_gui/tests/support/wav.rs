//! 検査が DAW に渡す音源の WAV を書き、DAW が書き出した WAV を読んで測る。

use std::path::Path;

/// 音源の WAV のサンプルレート。書き出しは engine (audio device) のレートなので、違えば
/// 音源は resample される — 検査の判定は単発の sample ではなく区間で見る。
pub const SOURCE_SR: u32 = 48_000;

/// stereo 32-bit float の WAV を書く (L = R = `samples`)。
pub fn write_source_wav(path: &Path, samples: &[f32]) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: SOURCE_SR,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).expect("create source wav");
    for &s in samples {
        w.write_sample(s).expect("write sample");
        w.write_sample(s).expect("write sample");
    }
    w.finalize().expect("finalize source wav");
}

/// 音源の WAV の形を script に渡す `--arg` (`frames` / `sr`)。script は Song の `audio_sources` と
/// clip の長さをこれから組む (WAV の形の持ち主はこちら 1 か所)。WAV のパスは呼び出し側が足す。
pub fn source_shape_args(frames: usize) -> Vec<(&'static str, String)> {
    vec![("frames", frames.to_string()), ("sr", SOURCE_SR.to_string())]
}

/// 16-bit PCM mono の WAV を書く (`SOURCE_SR` で `secs` 秒)。`sample` = 時刻 (秒) の値 (-1..1)。
pub fn write_mono_wav(path: &Path, secs: f64, sample: impl Fn(f64) -> f64) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SOURCE_SR,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).expect("create wav");
    for i in 0..(f64::from(SOURCE_SR) * secs) as u32 {
        w.write_sample((sample(f64::from(i) / f64::from(SOURCE_SR)) * f64::from(i16::MAX)) as i16).expect("write sample");
    }
    w.finalize().expect("finalize wav");
}

/// [`write_mono_wav`] でサイン波を書く。
pub fn write_sine_wav(path: &Path, secs: f64, freq: f64, amp: f64) {
    write_mono_wav(path, secs, |t| (t * freq * std::f64::consts::TAU).sin() * amp);
}

/// 書き出しの WAV (stereo 32-bit float) を `(L, R)` で読む。
pub fn read_export(path: &Path) -> (Vec<f32>, Vec<f32>) {
    let reader = hound::WavReader::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(reader.spec().channels, 2, "書き出しは stereo のはず");
    let samples: Vec<f32> = reader.into_samples::<f32>().map(|s| s.expect("sample")).collect();
    samples.as_chunks::<2>().0.iter().map(|&[l, r]| (l, r)).unzip()
}

/// `x[range]` の絶対値の最大 (範囲が尽きていれば 0)。
pub fn peak(x: &[f32], range: std::ops::Range<usize>) -> f32 {
    let end = range.end.min(x.len());
    x.get(range.start.min(end)..end).unwrap_or_default().iter().fold(0.0, |m, s| m.max(s.abs()))
}

/// 書き出した WAV の左チャンネルとサンプルレート。書き出しは開いているデバイスのレートで出るので、48 kHz と決め打ちせず
/// header から読む。
pub fn left_channel(path: &Path) -> (Vec<f32>, f64) {
    let reader = hound::WavReader::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (channels, rate) = (usize::from(reader.spec().channels.max(1)), f64::from(reader.spec().sample_rate));
    let samples: Vec<f32> = reader.into_samples::<f32>().map(|s| s.expect("sample")).collect();
    (samples.chunks(channels).map(|c| c[0]).collect(), rate)
}

/// `[a, b)` 秒の音程 (Hz、上向きの零交差の数 / 秒)。音の切り替わる区間の端は呼び出し側で避ける。
pub fn pitch_hz(left: &[f32], rate: f64, a: f64, b: f64) -> f64 {
    let (i0, i1) = ((a * rate) as usize, ((b * rate) as usize).min(left.len()));
    let w = &left[i0..i1];
    let ups: Vec<usize> = (1..w.len()).filter(|&i| w[i - 1] < 0.0 && w[i] >= 0.0).collect();
    assert!(ups.len() > 10, "区間 {a}-{b} 秒がほぼ無音");
    (ups.len() - 1) as f64 * rate / (ups[ups.len() - 1] - ups[0]) as f64
}
