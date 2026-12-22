//! 書き出しの間に、可視化 device が映す音を記録する (`docs/plan_daw_screen_mv.md` P4)。
//!
//! live は schedule の `NodeOp::ScopeTap` が `device_scope_bridge` の slot へ書く。書き出しは同じ op の
//! 書き先をこの記録に差し替える (`NativeIo::scopes`) — 映す音を取る経路は live と同じ 1 本。記録は WAV と
//! 同じ窓 (`write_start` から) で、終わったら `common::vis_sidecar::VisSidecar` にして WAV の隣に書く。
//!
//! 書き出しは freewheel (RT の callback ではない) なので、slot ごとの `Mutex` で受ける (op は worker の
//! どの runner からも来うる)。

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::device_scope_bridge::MAX_DEVICE_SCOPES;
use common::model::Song;
use common::vis_sidecar::{VisSidecar, to_i16};

use crate::graph::{DeviceScopeTap, ScopeSink};

pub(crate) struct VisRecorder {
    watch: [u64; MAX_DEVICE_SCOPES],
    /// この buffer で各 slot の頭から捨てるフレーム数 (`write_start` より前)。
    skip: AtomicUsize,
    slots: Vec<Mutex<Vec<i16>>>,
    sample_rate: u32,
}

impl VisRecorder {
    /// 曲に可視化 device が 1 つも無ければ `None` (sidecar を書かない)。多すぎる分 (slot の上限) は落とす。
    pub(crate) fn for_song(song: &Song, sample_rate: u32) -> Option<Self> {
        let mut watch = [0; MAX_DEVICE_SCOPES];
        let ids = song
            .tracks
            .iter()
            .flat_map(|t| common::model::plugins(&t.devices))
            .filter(|p| !p.bypassed && common::video_fx::visualizer_kind(&p.plugin_id).is_some())
            .map(|p| p.id);
        let mut n = 0;
        for (slot, id) in watch.iter_mut().zip(ids) {
            *slot = id;
            n += 1;
        }
        (n > 0).then(|| Self {
            watch,
            skip: AtomicUsize::new(0),
            slots: (0..n).map(|_| Mutex::new(Vec::new())).collect(),
            sample_rate,
        })
    }

    pub(crate) fn tap(&self) -> DeviceScopeTap<'_> {
        DeviceScopeTap { sink: self, watch: &self.watch }
    }

    /// 次の buffer が `block_start` から始まる: `write_start` より前の分は記録しない (WAV のサンプル 0 に揃える)。
    pub(crate) fn begin_block(&self, block_start: u64, write_start: u64) {
        let skip = usize::try_from(write_start.saturating_sub(block_start)).unwrap_or(usize::MAX);
        self.skip.store(skip, Ordering::Relaxed);
    }

    pub(crate) fn finish(self) -> VisSidecar {
        let taps = self
            .watch
            .iter()
            .zip(self.slots)
            .map(|(id, m)| (*id, m.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)))
            .collect();
        VisSidecar { sample_rate: self.sample_rate, taps }
    }
}

impl ScopeSink for VisRecorder {
    fn write_block(&self, k: usize, l: &[f32], r: &[f32]) {
        let Some(slot) = self.slots.get(k) else { return };
        let skip = self.skip.load(Ordering::Relaxed);
        let mut v = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        v.extend(l.iter().zip(r).skip(skip).map(|(a, b)| to_i16(0.5 * (a + b))));
    }
}
