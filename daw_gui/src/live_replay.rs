//! 画面ごとの動画書き出しで、音の前段の記録 (`common::live_sidecar`) と WAV から、再生中と同じ表示値を作る
//! (`docs/plan_daw_screen_mv.md` §5.4)。測る式も弾道も再生中と同じもの ([`LiveReadouts::update_levels`]・
//! [`MasterAnalyzer`]・[`SpectrumAnalyzer`]) を、実時間ではなく出すコマの時刻で進める。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;
use std::sync::Arc;

use common::audio_bridge::{LauncherRowSnapshot, NativeReadout};
use common::live_sidecar::{LiveReader, LiveValue};
use common::model::Song;

use crate::master_meter::MasterAnalyzer;
use crate::master_meter::settings::{MeterControl, MeterSettings};
use crate::master_meter::spectrum::SpectrumAnalyzer;
use crate::state::live_readouts::{Levels, LiveReadouts};

/// 表示値を書く先。
pub(crate) struct Shown<'a> {
    pub live: &'a mut LiveReadouts,
    pub launcher_rows: &'a mut Vec<(u64, LauncherRowSnapshot)>,
}

/// 場所 (トラック / device) ごとの、直近のブロックで測った値。ブロックの来ないコマ (ブロックよりコマが細かい) では、これが
/// 続いているものとして扱う。
#[derive(Default)]
struct Measured {
    /// 今のコマの番号。
    frame: u64,
    tracks: BTreeMap<u32, (u64, [f32; 2])>,
    /// 内蔵 device の値。
    native: BTreeMap<u64, (u64, NativeReadout)>,
    /// 減衰量 (正の dB)。
    limiter_gr: (u64, [f32; 1]),
}

/// 同じコマに入るブロックは、大きいほうを残す。
fn hold<const N: usize>(slot: &mut (u64, [f32; N]), frame: u64, new: [f32; N]) {
    let kept = if slot.0 == frame { slot.1 } else { [0.0; N] };
    *slot = (frame, std::array::from_fn(|i| kept[i].max(new[i])));
}

pub(crate) struct LiveReplay {
    record: LiveReader,
    wav: hound::WavReader<BufReader<File>>,
    /// WAV から読み終えたサンプル。
    read: u64,
    /// 前のコマの時刻 (秒)。
    at: f64,
    control: MeterControl,
    master: MasterAnalyzer,
    eqs: BTreeMap<u64, SpectrumAnalyzer>,
    measured: Measured,
}

impl LiveReplay {
    pub(crate) fn open(wav: &Path, settings: MeterSettings) -> Result<Self, String> {
        let record = LiveReader::open(&common::live_sidecar::sidecar_path(wav))
            .map_err(|e| format!("メーターの記録を開けません: {e}"))?;
        let wav = hound::WavReader::open(wav).map_err(|e| format!("音声を開けません: {e}"))?;
        let master = MasterAnalyzer::new(wav.spec().sample_rate);
        Ok(Self {
            record,
            wav,
            read: 0,
            at: 0.0,
            control: MeterControl { settings, active: true, ..MeterControl::default() },
            master,
            eqs: BTreeMap::new(),
            measured: Measured::default(),
        })
    }

    /// 書き出しの頭から `secs` 秒のコマの表示値にする。`secs` は進むだけ。
    pub(crate) fn advance(&mut self, secs: f64, song: &Song, shown: Shown<'_>) -> Result<(), String> {
        #[allow(clippy::cast_possible_truncation)]
        let dt = (secs - self.at) as f32;
        self.at = secs;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let upto = (secs * f64::from(self.wav.spec().sample_rate)).round() as u64;
        let Shown { live, launcher_rows } = shown;
        self.replay_record(upto, live, launcher_rows).map_err(|e| format!("メーターの記録を読めません: {e}"))?;
        let m = &self.measured;
        let tracks: Vec<_> = m.tracks.iter().map(|(id, (_, [l, r]))| (*id, *l, *r)).collect();
        let native: Vec<_> = m.native.iter().map(|(id, (_, readout))| (*id, *readout)).collect();
        let levels =
            Levels { tracks: Some(&tracks), native: Some(&native), limiter_gr_db: -m.limiter_gr.1[0] };
        live.update_levels(song, levels, dt);
        let frames = self.read_wav(upto).map_err(|e| format!("音声を読めません: {e}"))?;
        live.master_meter =
            self.master.tick(&self.control, self.wav.spec().sample_rate, &frames, dt, false, true).clone();
        Ok(())
    }

    fn replay_record(
        &mut self,
        upto: u64,
        live: &mut LiveReadouts,
        launcher_rows: &mut Vec<(u64, LauncherRowSnapshot)>,
    ) -> io::Result<()> {
        let (sample_rate, settings) = (self.wav.spec().sample_rate, &self.control.settings);
        let (eqs, measured) = (&mut self.eqs, &mut self.measured);
        measured.frame += 1;
        let frame = measured.frame;
        let mut spectra = BTreeSet::new();
        self.record.advance(upto.cast_signed(), |_, value| match value {
            LiveValue::Track { id, l, r } => hold(measured.tracks.entry(id).or_default(), frame, [l, r]),
            LiveValue::Native { id, readout } => {
                let slot = measured.native.entry(id).or_default();
                *slot = (frame, if slot.0 == frame { slot.1.merged(readout) } else { readout });
            }
            LiveValue::LimiterGr(db) => hold(&mut measured.limiter_gr, frame, [-db]),
            LiveValue::Scope(block) => {
                eqs.entry(block.device_id)
                    .or_insert_with(|| SpectrumAnalyzer::new(sample_rate, settings))
                    .process(&block.frames().collect::<Vec<_>>());
                spectra.insert(block.device_id);
            }
            LiveValue::Fm4 { id, view } => {
                live.fm4.retain(|(shown, _)| *shown != id);
                if view.n_voices > 0 {
                    live.fm4.push((id, *view));
                }
            }
            LiveValue::Song { voices, rows } => (live.track_voices, *launcher_rows) = (voices, rows),
            LiveValue::Mods(mods) => live.mod_plane = mods,
        })?;
        for id in spectra {
            live.device_spectra.insert(id, Arc::from(eqs[&id].display_db()));
        }
        Ok(())
    }

    /// WAV の、前のコマから `upto` までの音。
    fn read_wav(&mut self, upto: u64) -> hound::Result<Vec<[f32; 2]>> {
        let n = usize::try_from(upto.saturating_sub(self.read)).unwrap_or(usize::MAX);
        self.read = upto;
        let samples = self.wav.samples::<f32>().take(n.saturating_mul(2)).collect::<Result<Vec<_>, _>>()?;
        Ok(samples.as_chunks::<2>().0.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use common::live_sidecar::{LiveWriter, ScopeBlock};
    use common::model::Track;

    use super::*;

    const SR: u32 = 48_000;
    const BLOCK: i64 = 1024;

    /// 1 秒目だけ鳴る (振幅 0.5) 2 秒の書き出し。
    fn recorded(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("a.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: SR,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let sound = |i: i64| if i < i64::from(SR) { 0.5 * (i as f32 * 0.13).sin() } else { 0.0 };
        let mut wav = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..2 * i64::from(SR) {
            wav.write_sample(sound(i)).unwrap();
            wav.write_sample(sound(i)).unwrap();
        }
        wav.finalize().unwrap();
        let mut live = LiveWriter::create(&common::live_sidecar::sidecar_path(&path)).unwrap();
        for at in (BLOCK..=2 * i64::from(SR)).step_by(BLOCK as usize) {
            let on = at <= i64::from(SR);
            let frames: Vec<_> = (at - BLOCK..at).map(|i| [sound(i); 2]).collect();
            live.push(at, LiveValue::Track { id: 1, l: if on { 0.5 } else { 0.0 }, r: 0.0 });
            live.push(at, LiveValue::Native { id: 9, readout: NativeReadout::GainReduction(if on { -6.0 } else { 0.0 }) });
            live.push(at, LiveValue::Scope(ScopeBlock::new(7, &frames)));
        }
        let voices = |n_voices| Box::new(common::fm4_view::Fm4View { n_voices, ..Default::default() });
        live.push(BLOCK, LiveValue::Fm4 { id: 8, view: voices(2) });
        live.push(i64::from(SR), LiveValue::Fm4 { id: 8, view: voices(0) });
        live.finish().unwrap();
        path
    }

    /// `fps` で `secs` 秒目まで進めた表示値。
    fn shown_at(wav: &Path, fps: f64, secs: f64) -> LiveReadouts {
        let song = Song { tracks: vec![Track { id: 1, ..Track::default() }], ..Song::default() };
        let mut replay = LiveReplay::open(wav, MeterSettings::default()).unwrap();
        let (mut live, mut rows) = (LiveReadouts::default(), Vec::new());
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        for n in 0..=(secs * fps).round() as u64 {
            let shown = Shown { live: &mut live, launcher_rows: &mut rows };
            replay.advance(n as f64 / fps, &song, shown).unwrap();
        }
        live
    }

    #[test]
    fn meters_follow_the_recorded_sound_at_any_frame_rate() {
        let dir = tempfile::tempdir().unwrap();
        let wav = recorded(dir.path());
        let loudest = |s: &LiveReadouts| s.device_spectra[&7].iter().copied().fold(f32::MIN, f32::max);
        let mut fallen = Vec::new();
        for fps in [24.0, 30.0, 60.0] {
            let on = shown_at(&wav, fps, 0.5);
            assert_eq!(on.track_peak_display, [(0.5, 0.0)], "{fps} fps");
            assert!((on.native_gr.get(9) - 6.0).abs() < 1e-4);
            assert!((on.master_meter.peak[0] - 0.5).abs() < 0.01, "{:?}", on.master_meter.peak);
            assert!(on.master_meter.loudness_running);
            assert_eq!(on.fm4.iter().map(|(id, v)| (*id, v.n_voices)).collect::<Vec<_>>(), [(8, 2)]);
            let off = shown_at(&wav, fps, 1.5);
            assert!(off.fm4.is_empty(), "鳴り止んだ FM4 は消える");
            assert!(loudest(&off) < loudest(&on) - 6.0, "スペクトラムも落ちる");
            fallen.push(off.track_peak_display[0].0);
        }
        // 落ち方は時間で決まり、コマの細かさに依らない (ブロックとコマの境目のずれは残る)。
        assert!(fallen.iter().all(|v| *v < 0.05 && *v > 0.0), "{fallen:?}");
        let ratio = fallen.iter().copied().fold(0.0, f32::max) / fallen.iter().copied().fold(1.0, f32::min);
        assert!(ratio < 1.5, "{fallen:?}");
    }
}
