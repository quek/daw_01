//! 録音の書き手が共有する部品: 書き先の WAV ([`TakeWav`]) と、録音中の波形の山 ([`PeakMeter`])。

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

use common::audio_take::{AudioTakeResult, TAKE_PEAK_FRAMES};

/// 1 つの WAV に入れる音のバイト数の上限。WAV の長さは 32 bit なので、越えるとヘッダの長さが一周する。ヘッダの分を空ける。
const MAX_DATA_BYTES: u64 = u32::MAX as u64 - 1_024;

/// 書き先の WAV 1 つ (32-bit float)。
pub(super) struct TakeWav {
    path: PathBuf,
    channels: u16,
    wav: Option<hound::WavWriter<BufWriter<File>>>,
    frames: u64,
    /// 書けるフレーム数の上限 ([`MAX_DATA_BYTES`])。
    max_frames: u64,
    error: Option<String>,
    /// `error` を [`Self::take_failure`] で渡した。
    told: bool,
}

impl TakeWav {
    pub(super) fn new(path: PathBuf, channels: u16) -> Self {
        let max_frames = MAX_DATA_BYTES / (u64::from(channels.max(1)) * size_of::<f32>() as u64);
        Self { path, channels, wav: None, frames: 0, max_frames, error: None, told: false }
    }

    pub(super) fn open(&mut self, sample_rate: u32) {
        let spec = hound::WavSpec {
            channels: self.channels,
            sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let made = self
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .map_err(|e| e.to_string())
            .and_then(|()| hound::WavWriter::create(&self.path, spec).map_err(|e| e.to_string()));
        match made {
            Ok(wav) => self.wav = Some(wav),
            Err(e) => self.fail(e),
        }
    }

    /// 書けなくなった: 以後は何も書かない。
    fn fail(&mut self, error: String) {
        tracing::error!(path = %self.path.display(), %error, "audio take: write failed");
        self.wav = None;
        self.error.get_or_insert(error);
    }

    pub(super) fn is_failed(&self) -> bool {
        self.error.is_some()
    }

    /// 書けなくなった理由。渡すのは 1 度だけ。
    pub(super) fn take_failure(&mut self) -> Option<String> {
        if std::mem::replace(&mut self.told, self.error.is_some()) { None } else { self.error.clone() }
    }

    /// ch が交互に並ぶ音 (フレーム単位) を続きに書く。書けなければ (前に書けなくなっていても) false。上限を越える分は書かず、
    /// 書けなくなったことにする。
    pub(super) fn write(&mut self, interleaved: impl Iterator<Item = f32>) -> bool {
        let Some(wav) = self.wav.as_mut() else { return false };
        let room = (self.max_frames - self.frames) * u64::from(self.channels.max(1));
        let mut samples = 0;
        for s in interleaved {
            if samples == room {
                self.fail("WAV に入る長さの上限 (4 GB) に達しました".into());
                return false;
            }
            if let Err(e) = wav.write_sample(s) {
                self.fail(e.to_string());
                return false;
            }
            samples += 1;
        }
        self.frames += samples / u64::from(self.channels.max(1));
        true
    }

    /// ここまでを読めるファイルにする (途中で落ちても残るように)。
    pub(super) fn flush(&mut self) {
        if let Some(Err(e)) = self.wav.as_mut().map(hound::WavWriter::flush) {
            self.fail(e.to_string());
        }
    }

    /// WAV を閉じて結果にする。1 フレームも録らなかったファイルは消す。書けなくなったファイルは残す — そこまでの音が
    /// 入っている (`common::audio_take::recover_take`)。
    pub(super) fn finish(mut self, track_id: u32, dropped_frames: u64) -> AudioTakeResult {
        if let Some(Err(e)) = self.wav.take().map(hound::WavWriter::finalize) {
            self.fail(e.to_string());
        }
        if self.frames == 0 && self.error.is_none() {
            let _ = std::fs::remove_file(&self.path);
        }
        AudioTakeResult { track_id, path: self.path, frames: self.frames, dropped_frames, error: self.error }
    }
}

/// 録音中の波形: 作りかけの山 (ここまでの最大と、溜めたフレーム数) と、まだ GUI へ送っていない山。
pub(super) struct PeakMeter {
    channels: usize,
    peak: f32,
    frames: u32,
    ready: Vec<u8>,
}

impl PeakMeter {
    pub(super) fn new(channels: usize) -> Self {
        Self { channels: channels.max(1), peak: 0.0, frames: 0, ready: Vec::new() }
    }

    /// ch が交互に並ぶ音 (フレーム単位) を足す。
    pub(super) fn feed(&mut self, interleaved: impl Iterator<Item = f32>) {
        for (i, s) in interleaved.enumerate() {
            self.peak = self.peak.max(s.abs());
            if (i + 1) % self.channels != 0 {
                continue;
            }
            self.frames += 1;
            if self.frames == TAKE_PEAK_FRAMES {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                self.ready.push((self.peak.clamp(0.0, 1.0) * 255.0).round() as u8);
                self.peak = 0.0;
                self.frames = 0;
            }
        }
    }

    /// 前に取り出してから増えた山 (無ければ `None`)。
    pub(super) fn take(&mut self) -> Option<Vec<u8>> {
        (!self.ready.is_empty()).then(|| std::mem::take(&mut self.ready))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_rec::tests::{TempWav, read_wav};

    /// 上限までの音は読めるファイルに残り、書けなくなった録音として、画面が長さをファイルから読む。
    #[test]
    fn 上限を越える音は書かずに失敗にする() {
        let file = TempWav::new("limit");
        let mut wav = TakeWav::new(file.0.clone(), 2);
        assert_eq!(wav.max_frames / 48_000 / 60, 3 * 60 + 6, "48 kHz ステレオで録れる分");
        wav.max_frames = 10;
        wav.open(48_000);
        let frames = |from: u16, to: u16| (from * 2..to * 2).map(f32::from);
        assert!(wav.write(frames(0, 6)));
        assert!(!wav.write(frames(6, 13)) && wav.is_failed());
        assert!(!wav.write(frames(13, 14)), "その後は書かない");
        let result = wav.finish(1, 0);
        assert!(result.error.is_some());
        assert_eq!(common::audio_take::recover_take(&file.0).unwrap(), 10);
        assert_eq!(read_wav(&file.0).1, frames(0, 10).collect::<Vec<_>>());
    }

    /// ちょうど上限までなら成功。
    #[test]
    fn 上限ちょうどは失敗にしない() {
        let file = TempWav::new("limit_exact");
        let mut wav = TakeWav::new(file.0.clone(), 1);
        wav.max_frames = 4;
        wav.open(48_000);
        assert!(wav.write((0..4_u8).map(f32::from)));
        let result = wav.finish(1, 0);
        assert_eq!((result.frames, result.error), (4, None));
    }
}
