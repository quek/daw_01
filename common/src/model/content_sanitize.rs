//! 外から来たクリップの中身 (クリップボード) の値を、使える値にする。

use super::load_normalize::finite_in;
use super::{
    AudioEvent, ClipContent, EVENT_GAIN_DB, FORMANT_SEMITONES_LIMIT, FULL_NOTE_PROBABILITY, Note, PITCH_SEMITONES_LIMIT, clamp_semitones,
    sort_automation_points,
};

impl ClipContent {
    /// 使えない要素を捨て、ほかの値を値域へ収める。映像は触らない。
    pub fn sanitize(&mut self) {
        match self {
            Self::Midi(m) => sanitize_notes(&mut m.notes),
            Self::Audio(a) => sanitize_audio_events(&mut a.events),
            Self::Automation(a) => {
                // 点の値は target 依存で値域不明なので clamp せず、非有限の点だけ落とす。
                a.points.retain(|p| p.time_beat.is_finite() && p.value.is_finite());
                sort_automation_points(&mut a.points);
            }
            Self::Text(_) | Self::Image(_) | Self::Video(_) => self.sanitize_pictures(),
        }
    }
}

/// 開始と長さ (拍) が使えるか。負の開始は正当 (左端を外へ伸ばしたクリップの中身)。
fn usable(start: f64, len: f64) -> bool {
    start.is_finite() && len.is_finite() && len > 0.0
}

/// 外から来たノートのうち使えないものを捨て、音高・強さ・発音確率を値域へ収める。
pub fn sanitize_notes(notes: &mut Vec<Note>) {
    notes.retain_mut(|n| {
        n.pitch = n.pitch.min(127);
        n.velocity = n.velocity.clamp(1, 127);
        n.probability = n.probability.min(FULL_NOTE_PROBABILITY);
        n.feel.sanitize();
        usable(n.start_beat, n.duration_beats)
    });
}

/// 外から来たオーディオの event のうち使えないもの (音源の終わりが始まりより前のものも) を捨て、ほかの値を値域へ収める。
pub fn sanitize_audio_events(events: &mut Vec<AudioEvent>) {
    events.retain_mut(|e| {
        e.gain_db = finite_in(e.gain_db, *EVENT_GAIN_DB.start(), *EVENT_GAIN_DB.end(), 0.0);
        e.pan = finite_in(e.pan, -1.0, 1.0, 0.0);
        // 範囲は setter / inspector と同じ定数を引く (割れていると、コピー&ペーストするだけで値が静かに切られる)。
        e.pitch_semitones = clamp_semitones(e.pitch_semitones, PITCH_SEMITONES_LIMIT);
        e.formant_semitones = clamp_semitones(e.formant_semitones, FORMANT_SEMITONES_LIMIT);
        for beats in [
            &mut e.fade_in_beats,
            &mut e.fade_out_beats,
            &mut e.fade_in_lead_beats,
            &mut e.fade_out_trail_beats,
        ] {
            *beats = if beats.is_finite() { beats.max(0.0) } else { 0.0 };
        }
        // take の頭と尻は負もとる (素材が見えている所より短い)。
        for beats in [&mut e.take_head_beats, &mut e.take_tail_beats] {
            *beats = if beats.is_finite() { *beats } else { 0.0 };
        }
        usable(e.event_start_in_clip_beats, e.event_length_beats) && e.source_start_frames <= e.source_end_frames
    });
}
