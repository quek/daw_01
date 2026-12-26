//! 書き出しの間に、可視化 device が映す音を記録する (`docs/plan_daw_screen_mv.md` P4)。
//!
//! 音は [`crate::export_taps::ExportTaps`] から、WAV の頭に揃えて来る。終わったら `common::vis_sidecar::VisSidecar` に
//! して WAV の隣に書く。

use common::model::Song;
use common::vis_sidecar::{VisSidecar, to_i16};

pub(crate) struct VisRecorder {
    taps: Vec<(u64, Vec<i16>)>,
    sample_rate: u32,
}

impl VisRecorder {
    /// 曲に可視化 device が 1 つも無ければ `None` (sidecar を書かない)。
    pub(crate) fn for_song(song: &Song, sample_rate: u32) -> Option<Self> {
        let visualizers = song.tracks.iter().flat_map(|t| common::video_fx::active_visualizers(song, t));
        let taps: Vec<_> = visualizers.map(|(p, _)| (p.id, Vec::new())).collect();
        (!taps.is_empty()).then_some(Self { taps, sample_rate })
    }

    pub(crate) fn devices(&self) -> impl Iterator<Item = u64> + '_ {
        self.taps.iter().map(|(id, _)| *id)
    }

    /// `devices` の `k` 番目を通った音の続き。
    pub(crate) fn push(&mut self, k: usize, frames: &[[f32; 2]]) {
        self.taps[k].1.extend(frames.iter().map(|[l, r]| to_i16(0.5 * (l + r))));
    }

    /// `range_len` = 書き出し範囲ちょうどのサンプル数 (余韻を除く)。
    pub(crate) fn finish(self, range_len: u64) -> VisSidecar {
        VisSidecar { sample_rate: self.sample_rate, range_len, taps: self.taps }
    }
}
