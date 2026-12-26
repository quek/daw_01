//! 動画の前段の書き出しで、画面と映像が後から要るものを記録する口 (`docs/plan_daw_screen_mv.md` P4 / §5.4)。
//!
//! device を通った音は、live では schedule の `NodeOp::ScopeTap` と内蔵 device が `device_scope_bridge` の slot へ書く。
//! 書き出しはその書き先をここに差し替える (`NativeIo::scopes`) — 音を取る経路は live と同じ 1 本。
//!
//! 記録の位置は WAV のサンプル (0 = WAV の頭)。測る場所ごとの遅れ (`Schedule::tap_latency`) を引いて、同じ音が WAV に
//! 載る位置に置く。
//!
//! 書き出しは freewheel (RT の callback ではない) なので、slot ごとの `Mutex` で受ける (op は worker の
//! どの runner からも来うる)。

use std::io;
use std::sync::{Mutex, PoisonError};

use crate::export_live::{LiveBlock, LiveRecorder};
use crate::export_vis::VisRecorder;
use crate::graph::{DeviceScopeTap, ScopeSink, TapLatency};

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
