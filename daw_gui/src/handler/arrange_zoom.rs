//! handler::arrange_zoom — アレンジ (とクリップエディタ) の横ズームの範囲 (px / 拍)。
//!
//! 上限は「1 サンプルが [`ARRANGE_MAX_PX_PER_SAMPLE`] px」 を、曲で一番遅いテンポ (1 拍が最も多くの
//! サンプルを持つ所) と engine のサンプルレートで px / 拍 に直した値。テンポカーブがあっても
//! 曲のどこでもサンプル単位まで寄れる (速い所ではそれより少し寄れる)。

use crate::app_types::{ARRANGE_MAX_PX_PER_SAMPLE, ARRANGE_ZOOM_MIN, MIN_AUDIO_EDITOR_VIEW_LEN_BEATS};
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

    /// クリップエディタ (Audio / Automation Editor) が幅 `width_px` で寄れる限界の表示幅 (拍)。
    /// アレンジのズーム上限 ([`Self::arrange_zoom_range`]) と同じ px / 拍 になる幅。
    #[must_use]
    pub fn clip_editor_min_view_len(&self, width_px: f32) -> f64 {
        let max_px_per_beat = f64::from(self.arrange_zoom_range().1);
        (f64::from(width_px) / max_px_per_beat).max(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS)
    }

    /// アレンジに見えている拍数。幅は前フレームの描画値 (まだ描いていなければ 0)。
    #[must_use]
    pub fn arrange_visible_beats(&self) -> f64 {
        f64::from(self.cur.peph.last_arrange_lanes_size.0 / self.cur.view.look.arrange_zoom_x.max(f32::MIN_POSITIVE))
    }

    /// `zoom` を [`Self::arrange_zoom_range`] に収める。
    #[must_use]
    pub fn clamp_arrange_zoom(&self, zoom: f32) -> f32 {
        let (lo, hi) = self.arrange_zoom_range();
        zoom.clamp(lo, hi)
    }
}
