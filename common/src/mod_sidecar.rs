//! docs/plan_modulation.md §7: modulation envelope sidecar.
//!
//! Video export can't read the live `AudioBridge` modulation plane (the audio
//! engine isn't running during the GUI's offline frame render). So the offline
//! audio export (`daw_audio::export`) bakes each `ModSource`'s value per render
//! buffer into a sidecar file written next to the WAV; the video renderer
//! (`daw_gui::render_video`) reads it back and samples it at each frame's beat,
//! feeding the same `§2` composition the live preview uses. One implementation,
//! three paths (preview / bake / sample) → no drift.
//!
//! **キーは `ModSource::id`** (`docs/plan_rmd_88_89_cross_modulation.md` §4-5、
//! アーキ不変条件 1)。以前は列が `Song::mod_sources` の**位置**で、書き出し後に
//! ソースを 1 つ消してから動画を描くと列が丸ごとずれて別のソースの値で絵が動いた。
//! magic を `MOD2` に上げてあるので旧 sidecar は読めない — 派生物なので書き出しを
//! やり直せば再生成される。
//!
//! Layout (little-endian):
//! `MAGIC u32 | n_sources u32 | n_buffers u32 | ids[n_sources] u32 |
//!  beats[n_buffers] f32 | scalars[n_buffers * n_sources] f32`
//! (scalars は row-major `[buffer][slot]`、slot の意味は `ids[slot]`)。

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::mod_plane::ModPlane;

const MAGIC: u32 = 0x4d4f_4432; // "MOD2"

/// Baked per-buffer modulator scalars over an export, keyed by beat (行) と
/// `ModSource::id` (列)。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ModEnvSidecar {
    /// 列の意味 — slot → `ModSource::id`。
    pub ids: Vec<u32>,
    /// Ascending beat of each recorded buffer (export `playhead_beats`).
    pub beats: Vec<f32>,
    /// Row-major scalars: `beats.len() * ids.len()`, `[buffer][slot]`.
    pub scalars: Vec<f32>,
}

impl ModEnvSidecar {
    /// `ids` は engine の compile 順 (`Schedule::follower_keys`)。空 = 記録しない。
    #[must_use]
    pub fn new(ids: Vec<u32>) -> Self {
        Self {
            ids,
            beats: Vec::new(),
            scalars: Vec::new(),
        }
    }

    /// 列数 (= ソース数)。
    #[must_use]
    pub fn n_sources(&self) -> usize {
        self.ids.len()
    }

    /// Append one buffer's `(beat, per-slot value)` row. `values.len()` must
    /// equal `ids.len()`.
    pub fn push(&mut self, beat: f32, values: &[f32]) {
        debug_assert_eq!(values.len(), self.ids.len());
        self.beats.push(beat);
        self.scalars.extend_from_slice(values);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() || self.beats.is_empty()
    }

    /// Fill `out` with the values of the latest recorded buffer whose beat is
    /// `<= beat` (step / sample-and-hold, matching the live block-rate plane)。
    /// `out` は `ids` を持った値面になる (空の sidecar では空の面)。
    pub fn sample_at(&self, beat: f64, out: &mut ModPlane) {
        self.fill(self.beats.partition_point(|b| f64::from(*b) <= beat), out);
    }

    /// `end` 拍より手前の、最後の行の値 (`end` ちょうどの行は、LFO などが次の周の頭へ跳んでいる)。行の拍は積み上げた値を
    /// f32 に丸めてあるので、`end` と見分けのつかない隣の値までは `end` ちょうどとみなす。
    #[allow(clippy::cast_possible_truncation)]
    pub fn sample_before(&self, end: f64, out: &mut ModPlane) {
        let end = (end as f32).next_down();
        self.fill(self.beats.partition_point(|b| *b < end), out);
    }

    /// 先頭から `rows` 行の、最後の行の値で `out` を満たす (0 行なら最初の行)。
    fn fill(&self, rows: usize, out: &mut ModPlane) {
        out.clear();
        if self.is_empty() {
            return;
        }
        let n = self.ids.len();
        let idx = rows.saturating_sub(1);
        let start = idx * n;
        let Some(row) = self.scalars.get(start..start + n) else {
            return;
        };
        for (id, v) in self.ids.iter().zip(row.iter()) {
            out.push(*id, *v);
        }
    }

    /// The sidecar path for a given WAV path (`foo.wav` → `foo.modenv`).
    #[must_use]
    pub fn sidecar_path(wav: &Path) -> PathBuf {
        wav.with_extension("modenv")
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        let mut f = io::BufWriter::new(std::fs::File::create(path)?);
        f.write_all(&MAGIC.to_le_bytes())?;
        f.write_all(&u32::try_from(self.ids.len()).unwrap_or(u32::MAX).to_le_bytes())?;
        f.write_all(&u32::try_from(self.beats.len()).unwrap_or(u32::MAX).to_le_bytes())?;
        for id in &self.ids {
            f.write_all(&id.to_le_bytes())?;
        }
        for b in &self.beats {
            f.write_all(&b.to_le_bytes())?;
        }
        for s in &self.scalars {
            f.write_all(&s.to_le_bytes())?;
        }
        f.flush()
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        let bytes = std::fs::read(path)?;
        let mut c = io::Cursor::new(bytes.as_slice());
        let mut b4 = [0u8; 4];
        c.read_exact(&mut b4)?;
        if u32::from_le_bytes(b4) != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "modenv: bad magic"));
        }
        c.read_exact(&mut b4)?;
        let n_sources = u32::from_le_bytes(b4) as usize;
        c.read_exact(&mut b4)?;
        let n_buffers = u32::from_le_bytes(b4) as usize;
        // ヘッダの数だけ信じて `with_capacity` すると、壊れた / 悪意ある
        // sidecar の 4G 行で OOM する。ソース数に上限は置かず (曲の変調ソース数で決まる)、
        // ヘッダが宣言した本体の長さを checked 算術で求めて実ファイル長で先に弾く
        // (`timing.rs` の `MAX_SONG_BEATS` と同じ理由)。
        let need = n_buffers
            .checked_mul(n_sources)
            .and_then(|cells| cells.checked_add(n_sources))
            .and_then(|n| n.checked_add(n_buffers))
            .and_then(|n| n.checked_mul(4))
            .and_then(|n| n.checked_add(12));
        if need.is_none_or(|need| bytes.len() < need) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "modenv: ヘッダが宣言した長さに本体が足りない",
            ));
        }
        let mut ids = Vec::with_capacity(n_sources);
        for _ in 0..n_sources {
            c.read_exact(&mut b4)?;
            ids.push(u32::from_le_bytes(b4));
        }
        let mut beats = Vec::with_capacity(n_buffers);
        for _ in 0..n_buffers {
            c.read_exact(&mut b4)?;
            beats.push(f32::from_le_bytes(b4));
        }
        let n_scalars = n_buffers.saturating_mul(n_sources);
        let mut scalars = Vec::with_capacity(n_scalars);
        for _ in 0..n_scalars {
            c.read_exact(&mut b4)?;
            scalars.push(f32::from_le_bytes(b4));
        }
        Ok(Self { ids, beats, scalars })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_at_step_holds_and_clamps() {
        let mut s = ModEnvSidecar::new(vec![7, 3]);
        s.push(0.0, &[0.1, 0.2]);
        s.push(1.0, &[0.3, 0.4]);
        s.push(2.0, &[0.5, 0.6]);
        let mut out = ModPlane::default();
        s.sample_at(-1.0, &mut out); // before first → first row
        assert_eq!((out.scalar(7), out.scalar(3)), (0.1, 0.2));
        s.sample_at(1.5, &mut out); // between → last <= 1.5
        assert_eq!((out.scalar(7), out.scalar(3)), (0.3, 0.4));
        s.sample_at(99.0, &mut out); // past end → last row
        assert_eq!((out.scalar(7), out.scalar(3)), (0.5, 0.6));
    }

    /// 48 kHz・120 BPM・64 拍は 1024 サンプルの倍数なので、終わりちょうど (次の周の頭) の行がある。止める絵はその手前を引く。
    #[test]
    fn 終わりの手前の値は次の周へ跳ばない() {
        use crate::model::LfoShape;
        const STEPS: [f32; 4] = [1.0, 0.7, 0.4, 0.0];
        let mut s = ModEnvSidecar::new(vec![1, 2]);
        let mut beat = 0.0_f64;
        while beat < 66.0 {
            let phase = (beat / 4.0).fract();
            let saw = crate::modulators::lfo_shape_value(LfoShape::SawDown, phase);
            s.push(beat as f32, &[saw, STEPS[(phase * 4.0) as usize]]);
            beat += 1024.0 / 48_000.0 * 2.0;
        }
        let mut out = ModPlane::default();
        s.sample_at(64.0, &mut out);
        assert!(out.scalar(1) > 0.99 && out.scalar(2) == 1.0, "前提: ちょうどの行は次の周の頭");
        s.sample_before(64.0, &mut out);
        assert!((0.0..0.02).contains(&out.scalar(1)), "消えきる手前の値: {}", out.scalar(1));
        assert_eq!(out.scalar(2), 0.0, "最後の段のまま");
        s.sample_before(0.0, &mut out);
        assert!(out.scalar(1) > 0.99, "行が無ければ最初の行");
    }

    #[test]
    fn roundtrip_write_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = ModEnvSidecar::sidecar_path(&dir.path().join("take.wav"));
        let mut s = ModEnvSidecar::new(vec![42]);
        s.push(0.0, &[0.25]);
        s.push(0.5, &[0.75]);
        s.write(&path).unwrap();
        let back = ModEnvSidecar::read(&path).unwrap();
        assert_eq!(s, back);
    }

    /// r.md #89: **列は id で引く。** 書き出し後にソースを消しても、残った
    /// ソースの値は同じ id で同じ値のまま引ける (位置キーだとずれていた)。
    #[test]
    fn 列は位置ではなく_id_で引ける() {
        let mut s = ModEnvSidecar::new(vec![5, 8, 13]);
        s.push(0.0, &[0.1, 0.2, 0.3]);
        let mut out = ModPlane::default();
        s.sample_at(0.0, &mut out);
        assert_eq!(out.scalar(8), 0.2);
        assert_eq!(out.scalar(13), 0.3);
        // sidecar に無い id は 0 (= 変調なし)。位置キーなら別の列を拾っていた。
        assert_eq!(out.scalar(99), 0.0);
    }

    /// 壊れた / 悪意ある sidecar のヘッダで巨大確保しない。
    #[test]
    fn 壊れたヘッダでは確保せずに落ちる() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt.modenv");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&MAGIC.to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes()); // n_sources
        bytes.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // n_buffers (嘘)
        std::fs::write(&path, &bytes).unwrap();
        assert!(ModEnvSidecar::read(&path).is_err());
    }
}
