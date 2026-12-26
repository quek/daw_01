//! 動画の前段の書き出しで、画面と映像が後から要るものを記録する口 (`docs/plan_daw_screen_mv.md` P4 / §5.4)。
//!
//! device を通った音は、live では schedule の `NodeOp::ScopeTap` と内蔵 device が `device_scope_bridge` の slot へ書く。
//! 書き出しはその書き先をここに差し替える (`NativeIo::scopes`) — 音を取る経路は live と同じ 1 本。
//!
//! 記録の位置は WAV のサンプル (0 = WAV の頭)。測る場所はどれも合流の遅延補償より手前なので、そこまでの経路の遅延
//! ([`TapLatency`]) を引いて、同じ音が WAV に載る位置に置く。
//!
//! 書き出しは freewheel (RT の callback ではない) なので、slot ごとの `Mutex` で受ける (op は worker の
//! どの runner からも来うる)。

use std::collections::HashMap;
use std::io;
use std::sync::{Mutex, PoisonError};

use common::model::{Device, Song};
use common::protocol::RenderScope;

use crate::export_live::{LiveBlock, LiveRecorder};
use crate::export_vis::VisRecorder;
use crate::graph::{DeviceLatencies, DeviceScopeTap, Schedule, ScopeSink, program_latency};

/// 測る場所ごとの、曲の位置からの遅れ (サンプル)。
#[derive(Default)]
pub(crate) struct TapLatency {
    /// `song.tracks` と同じ並びの、トラックの出口。
    pub tracks: Vec<u32>,
    /// device id → その device の出口。
    pub devices: HashMap<u64, u32>,
    /// master の出口。どの場所の遅れもこれ以下。
    pub master: u32,
}

impl TapLatency {
    pub(crate) fn of(song: &Song, schedule: &Schedule, reported: &DeviceLatencies, sample_rate: u32) -> Self {
        const SCOPE: RenderScope = RenderScope::Mix;
        let mut devices = HashMap::new();
        let mut add = |chain: &[Device], out: u32| {
            let input = out.saturating_sub(program_latency(chain, reported, SCOPE));
            device_outputs(chain, input, reported, &mut devices);
        };
        for (track, &out) in song.tracks.iter().zip(&schedule.path_latency) {
            add(&track.devices, out);
        }
        let master = schedule.master_latency_samples;
        let limiter =
            if schedule.master_limiter_latency { common::model::limiter_lookahead_samples(sample_rate) } else { 0 };
        add(&song.master_fx_chain, master.saturating_sub(limiter));
        Self { tracks: schedule.path_latency.clone(), devices, master }
    }
}

/// `chain` (入口の遅れが `at`) の各 device の出口の遅れを `out` に足す。
fn device_outputs(chain: &[Device], mut at: u32, reported: &DeviceLatencies, out: &mut HashMap<u64, u32>) {
    for d in chain {
        if let Device::Parallel(p) = d {
            for c in &p.chains {
                device_outputs(&c.devices, at, reported, out);
            }
        }
        at = at.saturating_add(program_latency(std::slice::from_ref(d), reported, RenderScope::Mix));
        out.insert(d.id(), at);
    }
}

struct Tap {
    latency: u32,
    /// 今のブロックの音。
    block: Mutex<Vec<[f32; 2]>>,
}

/// 可視化 device の記録と、画面の表示の記録。
#[derive(Default)]
pub(crate) struct ExportTaps {
    /// 音を受ける device。前から順に `vis` の分、`live` の分。
    watch: Vec<u64>,
    taps: Vec<Tap>,
    latency: TapLatency,
    /// WAV のサンプル 0 の、曲の位置。
    song_start: u64,
    vis: Option<VisRecorder>,
    live: Option<LiveRecorder>,
}

impl ExportTaps {
    pub(crate) fn new(vis: Option<VisRecorder>, live: Option<LiveRecorder>, latency: TapLatency, song_start: u64) -> Self {
        let watch: Vec<u64> =
            vis.iter().flat_map(VisRecorder::devices).chain(live.iter().flat_map(LiveRecorder::devices)).collect();
        let tap = |id| Tap { latency: latency.devices.get(id).copied().unwrap_or(0), block: Mutex::default() };
        Self { taps: watch.iter().map(tap).collect(), watch, latency, song_start, vis, live }
    }

    pub(crate) fn tap(&self) -> Option<DeviceScopeTap<'_>> {
        (!self.watch.is_empty()).then_some(DeviceScopeTap { sink: self, watch: &self.watch })
    }

    /// 描き終えたブロックを記録する。
    pub(crate) fn record(&mut self, block: impl FnOnce() -> LiveBlock, start: u64) -> io::Result<()> {
        let start = start.cast_signed() - self.song_start.cast_signed();
        let n_vis = self.vis.as_ref().map_or(0, |v| v.devices().count());
        let mut scopes = Vec::new();
        for (k, (id, tap)) in self.watch.iter().zip(&mut self.taps).enumerate() {
            let frames = std::mem::take(tap.block.get_mut().unwrap_or_else(PoisonError::into_inner));
            // WAV の頭より前の音は捨てる。
            let at = start - i64::from(tap.latency);
            let skip = usize::try_from(-at).unwrap_or(0);
            let Some(heard) = frames.get(skip..).filter(|f| !f.is_empty()) else { continue };
            match &mut self.vis {
                Some(vis) if k < n_vis => vis.push(k, heard),
                _ => scopes.push((at + frames.len() as i64, *id, heard.to_vec())),
            }
        }
        match &mut self.live {
            Some(live) => live.record(start, block(), &scopes, &self.latency),
            None => Ok(()),
        }
    }

    pub(crate) fn finish(self) -> io::Result<Option<VisRecorder>> {
        self.live.map_or(Ok(()), LiveRecorder::finish)?;
        Ok(self.vis)
    }
}

impl ScopeSink for ExportTaps {
    fn write_block(&self, k: usize, l: &[f32], r: &[f32]) {
        let Some(tap) = self.taps.get(k) else { return };
        let mut block = tap.block.lock().unwrap_or_else(PoisonError::into_inner);
        block.extend(l.iter().zip(r).map(|(l, r)| [*l, *r]));
    }
}
