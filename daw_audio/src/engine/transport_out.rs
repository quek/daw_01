//! transport の観測値 (再生位置 / 走行中か / count-in の残り / 録音してよいか)。
//!
//! 出すのは **今デバイスへ渡しているブロック** の値 (`engine::pipeline`)。GUI の再生位置・映像プレビュー・字幕・MIDI 録音の
//! 位置合わせはどれもこの値から決まるので、描き溜めの深さによらず聞こえている音と揃う。

use common::audio_bridge::ProjectTelemetry;

/// 1 回分の transport の観測値。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransportSnapshot {
    pub playhead: u64,
    /// `playhead` の位置の曲の拍 (r.md #147 — engine が描画に使った拍。GUI はこれを再生位置に出す)。
    pub beat: f64,
    pub playing: bool,
    pub preroll: u64,
    pub recording_live: bool,
}

impl TransportSnapshot {
    pub fn publish(&self, slot: &ProjectTelemetry) {
        slot.set_playing(self.playing);
        slot.set_recording_live(self.recording_live);
        slot.set_preroll_remaining(self.preroll);
        slot.set_playhead_beat(self.beat);
        slot.set_playhead_samples(self.playhead);
    }
}
