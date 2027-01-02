//! ノートの「鳴るときのずれ」([`NoteFeel`]、ピアノロールの Strum / Humanize) と、ずれを足した後に鳴る区間。
//!
//! 書いた位置と強さ ([`Note::start_beat`] / [`Note::velocity`]) は変えない。編集・和音の検出・コードへの追従・窓の門
//! ([`Clip::sounding_note_len`]) は書いた位置で決まり、**音を出すもの** (再生・書き出し・歌の合成・MIDI の書き出し) だけが
//! [`played_spans`] → [`Clip::played_span`] を通した区間を見る。
//!
//! ずれるのは始まりだけで、終わりは書いたまま。

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

use super::note_room::Span;
use super::{Clip, MIN_NOTE_LEN_BEATS, Note, at_or_after};

/// 書いた位置・強さからのずれ。既定 (全部 0) は保存しない。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
#[serde(default)]
pub struct NoteFeel {
    /// ストラムの遅れ (拍、0 以上)。
    pub strum: f64,
    /// ヒューマナイズのタイミングのずれ (拍、負 = 早い)。
    pub timing: f64,
    /// ヒューマナイズの強さのずれ。
    pub velocity: i8,
}

impl NoteFeel {
    #[must_use]
    pub fn is_none(&self) -> bool {
        *self == Self::default()
    }

    /// 始まりのずれ (拍)。
    #[must_use]
    pub fn shift(&self) -> f64 {
        self.strum + self.timing
    }

    /// 書いた強さ `written` を鳴らす強さ (1..=127)。
    #[must_use]
    pub fn played_velocity(&self, written: u8) -> u8 {
        if self.velocity == 0 {
            return written;
        }
        written.saturating_add_signed(self.velocity).clamp(1, 127)
    }

    /// 外から来た値を使える範囲へ収める。
    pub(super) fn sanitize(&mut self) {
        self.strum = if self.strum.is_finite() { self.strum.max(0.0) } else { 0.0 };
        self.timing = if self.timing.is_finite() { self.timing } else { 0.0 };
    }
}

impl Note {
    /// 鳴らす強さ (1..=127)。
    #[must_use]
    pub fn played_velocity(&self) -> u8 {
        self.feel.played_velocity(self.velocity)
    }
}

/// `notes` のそれぞれが鳴る区間 (中身の拍、並びは `notes` のまま)。ずれたノートが 1 つも無ければ空 (= 書いたまま)。
///
/// 遅れても自分の終わりは越えない。同じ高さの次のノートが早まれば、手前のノートはそこで終わる (重ねると、後から来る
/// ノートオフが次の音まで止める)。
#[must_use]
pub fn played_spans(notes: &[Note]) -> Vec<Span> {
    if notes.iter().all(|n| n.feel.shift() == 0.0) {
        return Vec::new();
    }
    let written = |i: usize| (notes[i].start_beat, notes[i].start_beat + notes[i].duration_beats);
    let mut out: Vec<Span> = (0..notes.len())
        .map(|i| {
            let (start, end) = written(i);
            (latest_start(start + notes[i].feel.shift(), start, end), end)
        })
        .collect();
    let mut order: Vec<usize> = (0..notes.len()).filter(|&i| !notes[i].muted).collect();
    order.sort_by(|&a, &b| notes[a].pitch.cmp(&notes[b].pitch).then(notes[a].start_beat.total_cmp(&notes[b].start_beat)));
    for pair in order.windows(2) {
        let (prev, next) = (pair[0], pair[1]);
        // 書いた位置で重なっているもの (割った片の隠れたノート) は、別々の窓で鳴る。
        if notes[prev].pitch == notes[next].pitch && at_or_after(written(next).0, written(prev).1) {
            out[next].0 = out[next].0.max((out[prev].0 + MIN_NOTE_LEN_BEATS).min(written(next).0));
            out[prev].1 = out[prev].1.min(out[next].0);
        }
    }
    out
}

/// 割る前に `note` が鳴り出す所 (中身の拍)。
pub(super) fn onset(note: &Note) -> f64 {
    latest_start(note.start_beat + note.feel.shift(), note.start_beat, note.start_beat + note.duration_beats)
}

/// `start` に書いて `end` で終わるノートの始まりを `want` にしたいとき、最短の長さが残る所。
fn latest_start(want: f64, start: f64, end: f64) -> f64 {
    want.min((end - MIN_NOTE_LEN_BEATS).max(start))
}

impl Clip {
    /// 中身の区間 `played` ([`played_spans`]) で鳴るノート `note` が、このクリップで実際に鳴る区間 (中身の拍)。鳴らすかは
    /// 書いた位置で決まり ([`Self::sounding_note_len`])、ずれて窓の外へ出た分は窓の端に寄せる。
    #[must_use]
    pub fn played_span(&self, note: &Note, played: Span) -> Option<Span> {
        self.sounding_note_len(note)?;
        let (lo, hi) = self.content_window();
        let start = latest_start(played.0.max(lo), note.start_beat, hi);
        let end = played.1.min(hi);
        (end > start).then_some((start, end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(pitch: u8, start_beat: f64, shift: f64) -> Note {
        let feel = NoteFeel { timing: shift, ..NoteFeel::default() };
        Note { pitch, start_beat, duration_beats: 1.0, velocity: 100, feel, ..Note::default() }
    }

    #[test]
    fn ずれは始まりだけを動かし同じ高さの隣とは重ならない() {
        assert!(played_spans(&[note(60, 0.0, 0.0), note(60, 1.0, 0.0)]).is_empty(), "ずれが無ければ書いたまま");
        // 遅れは自分の終わりの手前まで。
        assert_eq!(played_spans(&[note(60, 0.0, 0.25), note(64, 0.0, 9.0)]), [(0.25, 1.0), (1.0 - MIN_NOTE_LEN_BEATS, 1.0)]);
        // 早まった次の音の所で、同じ高さの手前の音が終わる。違う高さはそのまま。
        assert_eq!(played_spans(&[note(60, 1.0, -0.25), note(60, 0.0, 0.0), note(64, 0.0, 0.0)]), [(0.75, 2.0), (0.0, 0.75), (0.0, 1.0)]);
    }

    #[test]
    fn 窓の外へ出た分は端に寄せる() {
        let clip = Clip { length_beats: 4.0, content_offset_beats: 1.0, ..Clip::default() };
        let span = |n: &Note| clip.played_span(n, played_spans(std::slice::from_ref(n))[0]);
        assert_eq!(span(&note(60, 1.0, -0.5)), Some((1.0, 2.0)), "頭の音は消えない");
        assert_eq!(span(&note(60, 4.5, 0.9)), Some((5.0 - MIN_NOTE_LEN_BEATS, 5.0)));
        assert_eq!(span(&note(60, 0.5, 0.9)), None, "隠れたノートは遅れて窓に入っても鳴らない");
    }

    /// 鳴り出す前で割っても、鳴る所は 1 つのまま。伸縮すると、ずれも同じ倍率で縮む。
    #[test]
    fn 割っても伸縮しても鳴る所は変わらない() {
        let strummed = Note { id: 1, duration_beats: 4.0, feel: NoteFeel { strum: 1.8, timing: 0.0, velocity: 5 }, ..note(60, 0.0, 0.0) };
        let mut content = crate::model::MidiContent { notes: vec![strummed], next_note_id: 2, ..Default::default() };
        content.split_notes(|_| vec![1.0, 3.0], 0.0);
        let heard: Vec<_> = content.notes.iter().zip(played_spans(&content.notes)).filter(|(n, _)| !n.muted).collect();
        let heard: Vec<_> = heard.iter().map(|(n, span)| (*span, n.played_velocity())).collect();
        assert_eq!(heard, [((1.8, 3.0), 105), ((3.0, 4.0), 105)]);

        let mut content = crate::model::ClipContent::Midi(content);
        content.apply_time_stretch(0.5);
        assert_eq!(played_spans(content.notes().unwrap())[1], (0.9, 1.5));
    }
}
