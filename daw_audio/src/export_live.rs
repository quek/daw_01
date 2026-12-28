//! 画面ごとの動画書き出しの前段で、画面の表示値を記録する (`docs/plan_daw_screen_mv.md` §5.4)。値の出どころは live の
//! publish (`ProjectRt::publish_meters` / `LauncherBlock::publish`) と同じで、行き先だけが WAV の隣のファイルになる。

use std::io;
use std::path::Path;

use common::audio_bridge::{LauncherRowSnapshot, NativeReadout, VoiceSnapshot};
use common::fm4_view::Fm4ViewRecorder;
use common::live_sidecar::{LiveValue, LiveWriter, ScopeBlock};
use common::mod_plane::ModPlane;

use crate::graph::TapLatency;

/// 描き終えた 1 ブロックの表示値。
pub(crate) struct LiveBlock {
    pub frames: usize,
    /// `(track id, L, R)`、曲のトラック順。
    pub peaks: Vec<(u32, f32, f32)>,
    pub readouts: Vec<(u64, NativeReadout)>,
    pub limiter_gr_db: f32,
    pub voices: Vec<(u32, VoiceSnapshot)>,
    /// ブロックの終わりの拍で解いた行。
    pub rows: Vec<(u64, LauncherRowSnapshot)>,
    /// ブロックの頭の値。
    pub mods: ModPlane,
}

pub(crate) struct LiveRecorder {
    out: LiveWriter,
    /// 通った音を録る device (`ScreenDevices::spectra`)。
    spectra: Vec<u64>,
    fm4: Option<Fm4ViewRecorder>,
    /// WAV の長さ (余韻を除く)。
    range_len: i64,
}

impl LiveRecorder {
    pub(crate) fn create(path: &Path, spectra: &[u64], fm4: Option<Fm4ViewRecorder>, range_len: u64) -> io::Result<Self> {
        Ok(Self { out: LiveWriter::create(path)?, spectra: spectra.to_vec(), fm4, range_len: range_len.cast_signed() })
    }

    pub(crate) fn devices(&self) -> impl Iterator<Item = u64> + '_ {
        self.spectra.iter().copied()
    }

    /// `start` = ブロックの頭の曲の位置、`scopes` = EQ を通った音の `(終わりの位置, device id, 音)`。位置はどれも
    /// WAV の頭から。
    pub(crate) fn record(
        &mut self,
        start: i64,
        b: LiveBlock,
        scopes: &[(i64, u64, Vec<[f32; 2]>)],
        latency: &TapLatency,
    ) -> io::Result<()> {
        if start - i64::from(latency.master) >= self.range_len {
            return Ok(());
        }
        let end = start + b.frames as i64;
        let heard = |latency: u32| end - i64::from(latency);
        for ((id, l, r), latency) in b.peaks.into_iter().zip(&latency.tracks) {
            self.out.push(heard(*latency), LiveValue::Track { id, l, r });
        }
        for (id, readout) in b.readouts {
            let latency = latency.devices.get(&id).copied().unwrap_or(0);
            self.out.push(heard(latency), LiveValue::Native { id, readout });
        }
        self.out.push(heard(latency.master), LiveValue::LimiterGr(b.limiter_gr_db));
        for (at, id, frames) in scopes {
            self.out.push(*at, LiveValue::Scope(ScopeBlock::new(*id, frames)));
        }
        if let Some(fm4) = &mut self.fm4 {
            fm4.read(|id, view| {
                let at = heard(latency.devices.get(&id).copied().unwrap_or(0));
                // 変わったときだけ来るので、頭のコマに掛かるブロックまでの中身は頭にも置く (後から来たものが残る)。
                if at <= b.frames as i64 {
                    self.out.push(0, LiveValue::Fm4 { id, view: Box::new(view) });
                }
                if at > 0 {
                    self.out.push(at, LiveValue::Fm4 { id, view: Box::new(view) });
                }
            });
        }
        // 曲の位置で決まる値。頭のコマには、まだ終わりの来ていない最初のブロックの状態を出す。
        self.out.push(start, LiveValue::Mods(b.mods));
        if start == 0 {
            self.out.push(0, LiveValue::Song { voices: b.voices.clone(), rows: b.rows.clone() });
        }
        self.out.push(end, LiveValue::Song { voices: b.voices, rows: b.rows });
        // 次のブロックが置く、いちばん早い位置まで。
        self.out.write_before(heard(latency.master))
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        self.out.finish()
    }
}
