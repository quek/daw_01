//! 画面ごとの動画書き出しの、live の表示の sidecar (`docs/plan_daw_screen_mv.md` §5.4)。音声の前段が engine の
//! 表示値をブロックごとに記録し、画面の後段が同じ時刻に読んで、再生中と同じメーターを描く。
//!
//! 位置は全部 **WAV のサンプル** (0 = WAV の頭)。出した音から測った値は、その音が WAV に載る位置に置く。曲の位置で決まる値
//! ([`LiveValue::Song`] / [`LiveValue::Mods`]) は GUI が再生位置と組にして解くので、同じ曲の位置に置く。
//!
//! 長い曲では大きくなるので、書き手も読み手も順に流す (全部をメモリに載せない)。遅延の違う値は前後して来るので、
//! 書き手が位置の順に並べてから書く。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use bincode::config::{Configuration, Fixint, Limit, LittleEndian};
use bincode::{Decode, Encode};

use crate::audio_bridge::{LauncherRowSnapshot, NativeReadout, VoiceSnapshot};
use crate::fm4_view::Fm4View;
use crate::mod_plane::ModPlane;

const MAGIC: u32 = 0x4c49_5633; // "LIV3"

/// 1 件の上限。壊れた長さを信じて確保しない。
const MAX_RECORD_BYTES: usize = 64 << 20;

const CONFIG: Configuration<LittleEndian, Fixint, Limit<MAX_RECORD_BYTES>> =
    bincode::config::standard().with_fixed_int_encoding().with_limit::<MAX_RECORD_BYTES>();

/// 画面に出す値 1 つ。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum LiveValue {
    /// ブロックの最大値 (`id` = track id)。位置はブロックの終わり。
    Track { id: u32, l: f32, r: f32 },
    /// 内蔵 device の表示用の値。位置はブロックの終わり。
    Native { id: u64, readout: NativeReadout },
    LimiterGr(f32),
    /// 位置は音の終わり。
    Scope(ScopeBlock),
    /// FM4 の中身。変わったときだけ置く。位置はブロックの終わり (WAV の頭に掛かるブロックまでのものは頭にも置く)。
    Fm4 { id: u64, view: Box<Fm4View> },
    Song {
        voices: Vec<(u32, VoiceSnapshot)>,
        /// `(行の key, 走行状態)`。
        rows: Vec<(u64, LauncherRowSnapshot)>,
    },
    Mods(ModPlane),
}

/// 同じ位置の値の組。
#[derive(Debug, Encode, Decode)]
struct LiveRecord {
    at: i64,
    values: Vec<LiveValue>,
}

/// device を通った後の音 1 ブロック。i16 はブロックのピークで正規化してある (0 dBFS を超えても潰れない)。
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct ScopeBlock {
    pub device_id: u64,
    peak: f32,
    samples: Vec<[i16; 2]>,
}

impl ScopeBlock {
    #[must_use]
    pub fn new(device_id: u64, frames: &[[f32; 2]]) -> Self {
        let peak = frames.iter().flatten().filter(|v| v.is_finite()).fold(0.0_f32, |p, v| p.max(v.abs()));
        let scale = if peak > 0.0 { 1.0 / peak } else { 0.0 };
        let samples = frames.iter().map(|f| f.map(|v| crate::vis_sidecar::to_i16(v * scale))).collect();
        Self { device_id, peak, samples }
    }

    pub fn frames(&self) -> impl Iterator<Item = [f32; 2]> + '_ {
        let scale = self.peak / f32::from(i16::MAX);
        self.samples.iter().map(move |f| f.map(|v| f32::from(v) * scale))
    }
}

#[must_use]
pub fn sidecar_path(wav: &Path) -> PathBuf {
    wav.with_extension("live")
}

pub struct LiveWriter {
    out: BufWriter<File>,
    /// まだ書いていない値。
    pending: BTreeMap<i64, Vec<LiveValue>>,
}

impl LiveWriter {
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut out = BufWriter::new(File::create(path)?);
        out.write_all(&MAGIC.to_le_bytes())?;
        Ok(Self { out, pending: BTreeMap::new() })
    }

    /// 位置 `at` に値を置く。WAV の頭より前の値は捨てる。
    pub fn push(&mut self, at: i64, value: LiveValue) {
        if at >= 0 {
            self.pending.entry(at).or_default().push(value);
        }
    }

    /// `at` より前を書き出す。この後の [`Self::push`] は `at` 以降だけ。
    pub fn write_before(&mut self, at: i64) -> io::Result<()> {
        let rest = self.pending.split_off(&at);
        for (at, values) in std::mem::replace(&mut self.pending, rest) {
            bincode::encode_into_std_write(LiveRecord { at, values }, &mut self.out, CONFIG)
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.write_before(i64::MAX)?;
        self.out.flush()
    }
}

/// 位置の順に読む。
pub struct LiveReader {
    input: BufReader<File>,
    /// 読んだがまだ時刻の来ていない記録。
    next: Option<LiveRecord>,
}

impl LiveReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut input = BufReader::new(File::open(path)?);
        let mut magic = [0; 4];
        input.read_exact(&mut magic)?;
        if u32::from_le_bytes(magic) != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "live: bad magic"));
        }
        Ok(Self { input, next: None })
    }

    /// まだ渡していない、位置 `upto` までの値を順に渡す。
    pub fn advance(&mut self, upto: i64, mut visit: impl FnMut(i64, LiveValue)) -> io::Result<()> {
        loop {
            if self.next.is_none() && !self.input.fill_buf()?.is_empty() {
                let record = bincode::decode_from_std_read(&mut self.input, CONFIG).map_err(io::Error::other)?;
                self.next = Some(record);
            }
            let Some(record) = self.next.take_if(|r| r.at <= upto) else { return Ok(()) };
            record.values.into_iter().for_each(|v| visit(record.at, v));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 遅延の違う値が前後して来ても、自分の位置で出てくる。
    #[test]
    fn values_come_out_at_their_own_position() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.live");
        let mut w = LiveWriter::create(&path).unwrap();
        for k in 1..=6 {
            w.push(k * 100, LiveValue::LimiterGr(0.0));
            w.push((k - 2) * 100, LiveValue::Track { id: 1, l: 0.5, r: 0.5 });
            w.write_before((k - 1) * 100).unwrap();
        }
        w.finish().unwrap();
        let mut r = LiveReader::open(&path).unwrap();
        let mut at = |upto| {
            let mut got = Vec::new();
            r.advance(upto, |at, v| got.push((at, matches!(v, LiveValue::Track { .. })))).unwrap();
            got
        };
        assert_eq!(at(0), [(0, true)]);
        assert_eq!(at(150), [(100, false), (100, true)]);
        assert_eq!(at(150), []);
        assert_eq!(at(350), [(200, false), (200, true), (300, false), (300, true)]);
        assert_eq!(at(9999), [(400, false), (400, true), (500, false), (600, false)]);
    }

    #[test]
    fn scope_block_keeps_samples_above_full_scale() {
        let frames: Vec<_> = ScopeBlock::new(5, &[[2.0, -1.0], [0.0, 0.5]]).frames().collect();
        for (got, want) in frames.iter().flatten().zip([2.0, -1.0, 0.0, 0.5]) {
            assert!((got - want).abs() < 1e-3, "{got} != {want}");
        }
    }
}
