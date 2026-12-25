//! 音の可視化の sidecar (`docs/plan_daw_screen_mv.md` P4)。動画書き出しの前段 (音声の freewheel) が、可視化
//! device が映す音 (トラックの post-fader / master) を WAV と同じ窓で記録し、WAV の隣に書く。動画の後段は
//! これを読んで live と同じ絵を描く (live は `device_scope_bridge` の slot から同じ音を読む)。
//!
//! 中身は device ごとの mono (L+R の平均) の i16 列。サンプル 0 = WAV のサンプル 0。

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAGIC: u32 = 0x5649_5332; // "VIS2"

/// 1 本の書き出しぶん。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct VisSidecar {
    pub sample_rate: u32,
    /// 書き出し範囲ちょうどの長さ (サンプル)。列はその後ろに減衰の余韻も持つ。
    pub range_len: u64,
    /// `(可視化 device の id, mono の i16 列)`。
    pub taps: Vec<(u64, Vec<i16>)>,
}

impl VisSidecar {
    #[must_use]
    pub fn sidecar_path(wav: &Path) -> PathBuf {
        wav.with_extension("vis")
    }

    /// `wav` の範囲の**直前**だけを書き出した記録の置き場所 (曲の途中からの動画書き出し)。
    #[must_use]
    pub fn lead_path(wav: &Path) -> PathBuf {
        wav.with_extension("lead.vis")
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        let mut f = io::BufWriter::new(std::fs::File::create(path)?);
        f.write_all(&MAGIC.to_le_bytes())?;
        f.write_all(&self.sample_rate.to_le_bytes())?;
        f.write_all(&self.range_len.to_le_bytes())?;
        f.write_all(&u32::try_from(self.taps.len()).unwrap_or(u32::MAX).to_le_bytes())?;
        for (id, samples) in &self.taps {
            f.write_all(&id.to_le_bytes())?;
            f.write_all(&u64::try_from(samples.len()).unwrap_or(u64::MAX).to_le_bytes())?;
            for s in samples {
                f.write_all(&s.to_le_bytes())?;
            }
        }
        f.flush()
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        let bytes = std::fs::read(path)?;
        let mut c = io::Cursor::new(bytes.as_slice());
        let mut b4 = [0u8; 4];
        let mut b8 = [0u8; 8];
        c.read_exact(&mut b4)?;
        if u32::from_le_bytes(b4) != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "vis: bad magic"));
        }
        c.read_exact(&mut b4)?;
        let sample_rate = u32::from_le_bytes(b4);
        c.read_exact(&mut b8)?;
        let range_len = u64::from_le_bytes(b8);
        c.read_exact(&mut b4)?;
        let n_taps = u32::from_le_bytes(b4) as usize;
        let mut taps = Vec::new();
        for _ in 0..n_taps {
            c.read_exact(&mut b8)?;
            let id = u64::from_le_bytes(b8);
            c.read_exact(&mut b8)?;
            let n = usize::try_from(u64::from_le_bytes(b8)).unwrap_or(usize::MAX);
            // ヘッダの数を信じて確保しない: 残りの bytes で上限を切る (壊れた / 悪意あるファイル)。
            let remaining = bytes.len().saturating_sub(usize::try_from(c.position()).unwrap_or(usize::MAX)) / 2;
            if n > remaining {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "vis: truncated"));
            }
            let mut samples = Vec::with_capacity(n);
            let mut b2 = [0u8; 2];
            for _ in 0..n {
                c.read_exact(&mut b2)?;
                samples.push(i16::from_le_bytes(b2));
            }
            taps.push((id, samples));
        }
        Ok(Self { sample_rate, range_len, taps })
    }
}

/// f32 (±1) を i16 へ。
#[must_use]
pub fn to_i16(x: f32) -> i16 {
    #[allow(clippy::cast_possible_truncation)]
    let v = (x.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("vis_sidecar_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.vis");
        let s = VisSidecar { sample_rate: 48_000, range_len: 2, taps: vec![(7, vec![0, 100, -100]), (9, vec![])] };
        s.write(&path).unwrap();
        assert_eq!(VisSidecar::read(&path).unwrap(), s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
