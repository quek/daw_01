//! handler::arrange_zoom — アレンジの横ズームの範囲 (px / 拍)。
//!
//! 上限は「1 サンプルが [`ARRANGE_MAX_PX_PER_SAMPLE`] px」 を、曲で一番遅いテンポ (1 拍が最も多くの
//! サンプルを持つ所) と engine のサンプルレートで px / 拍 に直した値。テンポカーブがあっても
//! 曲のどこでもサンプル単位まで寄れる (速い所ではそれより少し寄れる)。

use crate::app_types::{ARRANGE_MAX_PX_PER_SAMPLE, ARRANGE_ZOOM_MIN};
use crate::state::AppData;

impl AppData {
    /// アレンジの横ズームが取れる範囲 `(min, max)` (px / 拍)。ホイール / 状態の復元 / Fit / Z が
    /// すべてここで clamp する。
    #[must_use]
    pub fn arrange_zoom_range(&self) -> (f32, f32) {
        let secs_per_beat = match self.tempo_map_cached().as_ref() {
            Some(m) => m.max_seconds_per_beat(),
            None => 60.0 / f64::from(self.cur.song_doc.song().bpm.max(1.0)),
        };
        let samples_per_beat = secs_per_beat * f64::from(self.ipc.sample_rate.max(1));
        #[allow(clippy::cast_possible_truncation)]
        let max = (samples_per_beat * ARRANGE_MAX_PX_PER_SAMPLE) as f32;
        (ARRANGE_ZOOM_MIN, max.max(ARRANGE_ZOOM_MIN))
    }

    /// `zoom` を [`Self::arrange_zoom_range`] に収める。
    #[must_use]
    pub fn clamp_arrange_zoom(&self, zoom: f32) -> f32 {
        let (lo, hi) = self.arrange_zoom_range();
        zoom.clamp(lo, hi)
    }
}
