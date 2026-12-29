//! オーディオ入力の録音 (r.md #156) の wire 型。
//!
//! 音そのものは wire を渡らない (不変条件 2): GUI が書き先のパスを渡し ([`AudioTakeSpec`])、
//! engine が WAV を書き、終わったら「どのトラックの・どの拍から・何フレーム書いたか」を返す
//! ([`AudioTakesFinished`])。
//!
//! 録っている間のファイルは [`UNFINISHED_TAKE_SUFFIX`] の名前で、クリップになったときに GUI が普通の名前を足し、クリップの
//! 載った曲 (控えか保存) を書けてからこの名前を消す。
//! **この名前のファイルは、どの掃除も消さない** — クリップになれなかった録音 (録音中に落ちた / engine が応答しない) は、
//! この名前のまま残る。

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use bincode::{Decode, Encode};

use crate::model::TrackInput;

/// 録音するトラック 1 本ぶんの指示。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AudioTakeSpec {
    pub track_id: u32,
    /// 取り込む入力 (録音を始めた時点のトラックの入力。録音中に入力を替えても、この録音は替わらない)。
    pub input: TrackInput,
    /// 書き先の WAV (絶対パス。32-bit float、デバイスのサンプルレート)。engine が作る。
    pub path: PathBuf,
}

/// 録音 1 回 (同時に録るトラックの組) の指示。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AudioTakeRequest {
    /// GUI が振る通し番号。[`AudioTakesFinished::take_id`] で対応を取る。
    pub take_id: u64,
    pub takes: Vec<AudioTakeSpec>,
}

/// トラック 1 本ぶんの結果。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AudioTakeResult {
    pub track_id: u32,
    pub path: PathBuf,
    /// WAV に書けたフレーム数。`error` が無くて `0` = 何も録れなかった (ファイルは engine が消してある)。`error` があれば
    /// 意味が無い (途中まで書けたファイルは残してある。長さは [`recover_take`] で読む)。
    pub frames: u64,
    /// 取り込みが間に合わず無音で埋めたフレーム数 (`frames` に含む。位置はずれない)。
    pub dropped_frames: u64,
    /// ファイルを作れなかった / 書けなかった理由。
    pub error: Option<String>,
}

/// 録音の中で、曲の位置が連続している 1 区間。ループの折り返しや seek で区切れる。
#[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
pub struct AudioTakeSegment {
    /// WAV の中の開始フレーム。次の区間の `file_frame` (最後の区間は WAV の末尾) までがこの区間。
    pub file_frame: u64,
    /// その音が鳴っていた曲の位置 (拍)。入出力のレイテンシと先読みぶんは engine が補正済み。
    pub start_beat: f64,
}

/// 録音中の波形の山 1 つが覆うフレーム数 (WAV の先頭から数える)。
pub const TAKE_PEAK_FRAMES: u32 = 512;

/// 録音中の途中経過: レーンに伸びていく波形の材料。音は運ばない — 山の高さだけを、増えた分だけ小刻みに送る
/// (1 トラック 1 秒あたり 100 byte 弱)。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AudioTakeProgress {
    pub take_id: u64,
    /// WAV のサンプルレート。
    pub sample_rate: u32,
    /// 前の便から増えた区間 ([`AudioTakesFinished::segments`] と同じ物)。
    pub new_segments: Vec<AudioTakeSegment>,
    pub tracks: Vec<AudioTakePeaks>,
    /// 前の便の後で WAV に書けなくなったトラック (1 本につき 1 度だけ)。ほかのトラックは録り続けている。
    pub failures: Vec<AudioTakeFailure>,
}

/// トラック 1 本が、ここから先を録れなくなった。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AudioTakeFailure {
    pub track_id: u32,
    /// 理由。録り終えたときの [`AudioTakeResult::error`] と同じ文。
    pub error: String,
}

/// トラック 1 本ぶんの、前の便から増えた山。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AudioTakePeaks {
    pub track_id: u32,
    /// [`TAKE_PEAK_FRAMES`] フレームごとの、全 ch の絶対値の最大 (`0..=1` を `0..=255` に刻んだもの)。
    pub peaks: Vec<u8>,
}

/// 録音 1 回が終わった (停止 / パンチアウト / count-in の取り消し)。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct AudioTakesFinished {
    pub take_id: u64,
    /// WAV のサンプルレート。
    pub sample_rate: u32,
    /// 区間 (WAV の先頭から順)。録音が始まる前に取り消されたら空。
    pub segments: Vec<AudioTakeSegment>,
    /// 覚え切れずに捨てた区間の数 (ループを回し続けたとき。捨てた区間の音は直前の区間に続けて入っている)。
    pub segments_dropped: u32,
    pub takes: Vec<AudioTakeResult>,
}

/// 録っている間と、クリップになれなかった録音のファイル名の終わり。
pub const UNFINISHED_TAKE_SUFFIX: &str = ".unfinished.wav";

/// 録っている最中か、クリップになれなかった録音のファイルか。
#[must_use]
pub fn is_unfinished_take(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.as_encoded_bytes().ends_with(UNFINISHED_TAKE_SUFFIX.as_bytes()))
}

/// [`is_unfinished_take`] のファイル `path` がクリップになったときの名前。
#[must_use]
pub fn finished_take_name(path: &Path) -> Option<PathBuf> {
    let stem = path.file_name()?.to_str()?.strip_suffix(UNFINISHED_TAKE_SUFFIX)?;
    Some(path.with_file_name(format!("{stem}.wav")))
}

/// `dir` 直下の [`is_unfinished_take`] のファイルのうち、音が入っている (か、読めない) もの (名前順)。
#[must_use]
pub fn unfinished_takes_in(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut found: Vec<PathBuf> = entries
        .filter(|e| is_unfinished_take(Path::new(&e.file_name())))
        .map(|e| e.path())
        .filter(|p| !matches!(held_audio(p), Ok(None)))
        .collect();
    found.sort_unstable();
    found
}

/// 書き終わらなかった録音の WAV のヘッダを、実際に入っている音の長さに合わせ、フレーム数を返す (engine が落ちた / ディスクが
/// 一杯になったときは、ヘッダの長さと中身が合っていない)。ヘッダを直せなければ (ディスクが一杯だと、上書きも断られうる)、
/// ヘッダと中身の短い方を返す。音が入っていない / ファイルが無ければ 0。
///
/// # Errors
/// 開けない / 録音の WAV として読めない。
pub fn recover_take(path: &Path) -> io::Result<u64> {
    let Some(held) = held_audio(path)? else { return Ok(0) };
    let whole = |bytes: u64| bytes / held.block_align * held.block_align;
    let bytes = whole(held.bytes);
    if bytes == u64::from(held.in_header) || write_data_len(path, held.start, bytes).is_ok() {
        return Ok(bytes / held.block_align);
    }
    Ok(whole(bytes.min(u64::from(held.in_header))) / held.block_align)
}

/// WAV に実際に入っている音。
struct HeldAudio {
    /// 1 フレームのバイト数。
    block_align: u64,
    /// 音の始まりの位置。
    start: u64,
    /// ヘッダに書いてある長さ。
    in_header: u32,
    /// 入っている長さ。RIFF の長さは 32 bit なので、その範囲まで。
    bytes: u64,
}

/// `None` = 1 フレームも入っていない (ファイルが無い / 名前を予約しただけ / ヘッダの途中まで / ヘッダだけ)。
fn held_audio(path: &Path) -> io::Result<Option<HeldAudio>> {
    let parsed = File::open(path).and_then(|mut file| read_held_audio(&mut file));
    match parsed {
        Ok(held) => Ok((held.bytes >= held.block_align).then_some(held)),
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof) => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_held_audio(file: &mut File) -> io::Result<HeldAudio> {
    let len = file.metadata()?.len();
    let mut head = [0_u8; 12];
    file.read_exact(&mut head)?;
    if &head[..4] != b"RIFF" || &head[8..] != b"WAVE" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a WAV file"));
    }
    let mut block_align = 0_u64;
    loop {
        let mut chunk = [0_u8; 8];
        file.read_exact(&mut chunk)?;
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let start = file.stream_position()?;
        if &chunk[..4] == b"data" {
            if block_align == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "WAV without a format"));
            }
            let bytes = (len - start).min(u64::from(u32::MAX) - start);
            return Ok(HeldAudio { block_align, start, in_header: size, bytes });
        }
        if &chunk[..4] == b"fmt " {
            let mut fmt = [0_u8; 14];
            file.read_exact(&mut fmt)?;
            block_align = u64::from(u16::from_le_bytes([fmt[12], fmt[13]]));
        }
        file.seek(SeekFrom::Start(start + u64::from(size) + u64::from(size % 2)))?;
    }
}

/// 長さの欄だけを書く (ファイルは切り詰めない — 32 bit に収まらない録音の後ろも残す)。
fn write_data_len(path: &Path, start: u64, bytes: u64) -> io::Result<()> {
    let le = |n: u64| u32::try_from(n).map(u32::to_le_bytes).map_err(io::Error::other);
    let mut file = OpenOptions::new().write(true).open(path)?;
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&le(start + bytes - 8)?)?;
    file.seek(SeekFrom::Start(start - 4))?;
    file.write_all(&le(bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: hound::WavSpec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };

    fn take(path: &Path, frames: u32) {
        let mut w = hound::WavWriter::create(path, SPEC).unwrap();
        (0..frames * 2).for_each(|_| w.write_sample(0.5_f32).unwrap());
        w.finalize().unwrap();
    }

    /// 音の入っていないもの (名前を予約しただけ / ヘッダだけ) は、残っている録音に数えない。
    #[test]
    fn only_takes_with_audio_are_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str| tmp.path().join(format!("{name}{UNFINISHED_TAKE_SUFFIX}"));
        std::fs::write(file("reserved"), b"").unwrap();
        take(&file("header"), 0);
        take(&file("audio"), 1);
        take(&tmp.path().join("clip.wav"), 1);
        assert_eq!(unfinished_takes_in(tmp.path()), [file("audio")]);
        assert_eq!(recover_take(&file("reserved")).unwrap(), 0);
        assert_eq!(recover_take(&file("header")).unwrap(), 0);
    }

    /// WAV の長さは 32 bit。収まらない録音も、ヘッダを直すときに後ろを切り落とさない。
    #[test]
    fn a_take_longer_than_a_wav_can_say_is_not_truncated() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("long.unfinished.wav");
        take(&path, 1);
        let len = (1_u64 << 32) + 4_096;
        OpenOptions::new().write(true).open(&path).unwrap().set_len(len).unwrap();
        let frames = recover_take(&path).unwrap();
        assert!(frames * 8 > u64::from(u32::MAX) - 200, "{frames}");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), len);
        assert_eq!(u64::from(hound::WavReader::open(&path).unwrap().duration()), frames);
    }
}
