//! 実時間で鳴った音 (録音・焼き込み・取り込んだファイル) を、曲の拍へ写す。
//!
//! テンポが一定なら、拍と音は 1 本の直線で結べる。テンポカーブの上では曲がるので、音のどこがどの拍で鳴ったかを拍の印
//! ([`BeatMarker`]) で残す。録ったときのテンポのままなら元の音をそのまま鳴らし ([`natural_shift`])、テンポを変えれば
//! 中身ごと付いて行く。

use super::{BeatMarker, Song, StretchMode, beats_per_bar};
use crate::tempo_map::TempoMap;

/// 取り込んだ音をテンポに付いて来させる長さの下限 (小節)。これより短い音 (効果音・単発) は元の速さのまま鳴らす。
pub const FOLLOWS_TEMPO_FROM_BARS: f64 = 1.0;

/// 下限ちょうどの長さで作ったループが、端数で短い側に落ちないための余裕 (小節)。
const BAR_SLACK: f64 = 0.01;

/// 印と印の間を直線で結んだときに許すずれ (秒)。
const MARKER_TOLERANCE_SECS: f64 = 0.000_25;

/// 元の速さで鳴らしたのと同じとみなすずれ (秒)。
pub const NATURAL_TOLERANCE_SECS: f64 = 0.001;

impl StretchMode {
    /// 新しく置く音声クリップの既定: テンポに付いて来る。元のテンポで鳴っている間は、音に手を加えない。
    pub const NEW_CLIP: Self = Self::Stretch;

    /// 取り込んだ `length_beats` 拍の音の既定。短い音は元の速さのまま ([`FOLLOWS_TEMPO_FROM_BARS`])。
    #[must_use]
    pub fn for_import(length_beats: f64, time_sig: (u8, u8)) -> Self {
        let bars = length_beats / beats_per_bar(time_sig);
        if bars < FOLLOWS_TEMPO_FROM_BARS - BAR_SLACK { Self::Raw } else { Self::NEW_CLIP }
    }
}

/// 曲の上で実時間で鳴った音の、拍での姿。
#[derive(Debug, Clone, PartialEq)]
pub struct NaturalSpan {
    pub length_beats: f64,
    /// 音の頭からの拍と素材の位置。直線で足りれば (テンポが一定なら) 空。
    pub markers: Vec<BeatMarker>,
}

impl Song {
    /// 素材の `source_start` から `frames` フレームを、曲の `start_beat` から実時間で鳴らしたときの姿。
    #[must_use]
    pub fn natural_span(&self, start_beat: f64, sample_rate: u32, source_start: u64, frames: u64) -> NaturalSpan {
        if sample_rate == 0 {
            return NaturalSpan { length_beats: 0.0, markers: Vec::new() };
        }
        let sr = f64::from(sample_rate);
        #[allow(clippy::cast_precision_loss)]
        let secs = frames as f64 / sr;
        if !crate::tempo_map::has_tempo_automation(self) {
            return NaturalSpan { length_beats: secs * f64::from(self.bpm) / 60.0, markers: Vec::new() };
        }
        let tempo = TempoMap::from_song(self);
        let end = tempo.seconds_to_beat(tempo.beat_to_seconds(start_beat) + secs);
        let nodes = tempo.marks_between(start_beat, end).chain([end]).map(|beat| (beat - start_beat, tempo.seconds_between(start_beat, beat)));
        let marks = straight_marks(std::iter::once((0.0, 0.0)).chain(nodes), MARKER_TOLERANCE_SECS);
        let length_beats = end - start_beat;
        if marks.len() <= 2 {
            return NaturalSpan { length_beats, markers: Vec::new() };
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let marker = |(locked_beat, at): (f64, f64)| BeatMarker { source_frame: source_start + (at * sr).round() as u64, locked_beat };
        NaturalSpan { length_beats, markers: marks.into_iter().map(marker).collect() }
    }
}

/// 折れ線 `nodes` (横の昇順) から、`slack` より離れない少ない点を選ぶ (両端は必ず入る)。
///
/// 点から先の点すべてを許す傾きの幅を狭めていき、入らなくなったら 1 つ前の点を選ぶ。
pub(super) fn straight_marks(nodes: impl IntoIterator<Item = (f64, f64)>, slack: f64) -> Vec<(f64, f64)> {
    let mut nodes = nodes.into_iter();
    let Some(first) = nodes.next() else { return Vec::new() };
    let (mut marks, mut last) = (vec![first], first);
    let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
    for next in nodes {
        if next.0 <= last.0 {
            continue;
        }
        let slope = |from: (f64, f64), slack: f64| (next.1 - from.1 + slack) / (next.0 - from.0);
        let mut from = marks[marks.len() - 1];
        if !(lo..=hi).contains(&slope(from, 0.0)) {
            marks.push(last);
            from = last;
            (lo, hi) = (f64::NEG_INFINITY, f64::INFINITY);
        }
        (lo, hi) = (lo.max(slope(from, -slack)), hi.min(slope(from, slack)));
        last = next;
    }
    if last != first {
        marks.push(last);
    }
    marks
}

/// 拍の印 `markers` (`locked_beat` の昇順) のとおりに読む音が、曲のいまのテンポで元の速さのまま鳴らしたのと同じか。同じなら、
/// 0 拍から元の速さで数えた位置に足すずれ (素材のフレーム。`source_start` から)。
///
/// `origin` = 印の 0 拍が居る曲の拍、`window` = 鳴らす範囲 (曲の拍)。
#[must_use]
pub fn natural_shift(
    tempo: &TempoMap,
    markers: &[BeatMarker],
    origin: f64,
    window: (f64, f64),
    sample_rate: u32,
    source_start: u64,
) -> Option<f64> {
    if sample_rate == 0 || tempo.is_modulated() || window.0 >= window.1 {
        return None;
    }
    let slack = NATURAL_TOLERANCE_SECS * f64::from(sample_rate);
    #[allow(clippy::cast_precision_loss)]
    let shift = |beat: f64| {
        let read = crate::audio_render::warp_source_frame(beat - origin, markers)? - source_start as f64;
        Some(read - tempo.seconds_between(origin, beat) * f64::from(sample_rate))
    };
    let first = shift(window.0)?;
    let inside = markers.iter().map(|m| origin + m.locked_beat).filter(|b| *b > window.0 && *b < window.1);
    let mut points = inside.chain(tempo.marks_between(window.0, window.1)).chain([window.1]);
    let same = points.all(|beat| shift(beat).is_some_and(|s| (s - first).abs() <= slack));
    // 録ったまま動かしていなければ、ずれは丸めだけ。
    same.then(|| if first.abs() <= slack { 0.0 } else { first.round() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_render::warp_source_frame;
    use crate::model::{
        AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint, AutomationTarget, ClipContent,
    };

    const SR: u32 = 48_000;

    /// テンポが `(拍, BPM)` を直線で結ぶ曲。
    fn song(points: &[(f64, f64)]) -> Song {
        let mut song = Song { bpm: 120.0, ..Song::default() };
        let point = |&(time_beat, value): &(f64, f64)| AutomationPoint { id: 0, time_beat, value, curve: AutomationCurve::Linear };
        let content = AutomationContent { points: points.iter().map(point).collect(), ..AutomationContent::default() };
        let content_id = song.alloc_content(ClipContent::Automation(content), String::new());
        let clip = AutomationClip { id: 1, name: String::new(), start_beat: 0.0, length_beats: 64.0, content_id, content_offset_beats: 0.0, color: None };
        song.song_lanes.push(AutomationLane { id: 1, clips: vec![clip], ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) });
        song
    }

    /// 印は、実時間で鳴った位置から 0.5 ms 以内を指し、同じ曲のテンポと合う。テンポを変えれば合わない。
    #[test]
    fn テンポカーブの上の音は_印で元の位置に戻る() {
        // 坂と、拍の格子に無い段差。
        for points in [&[(0.0, 60.0), (8.0, 120.0), (16.0, 90.0)][..], &[(0.0, 100.0), (6.3, 100.0), (6.3, 170.0), (16.0, 170.0)]] {
            let curved = song(points);
            let tempo = TempoMap::from_song(&curved);
            let (start, frames, from) = (1.5, 480_000, 1_000);
            let span = curved.natural_span(start, SR, from, frames);
            assert!((3..120).contains(&span.markers.len()), "{}", span.markers.len());
            for i in 0..=1_000 {
                let beat = span.length_beats * f64::from(i) / 1_000.0;
                let at = warp_source_frame(beat, &span.markers).unwrap() - from as f64;
                let want = tempo.seconds_between(start, start + beat) * f64::from(SR);
                assert!((at - want).abs() < 24.0, "拍 {beat}: {at} / {want}");
            }
            let window = (start, start + span.length_beats);
            let shift = |tempo: &TempoMap, origin: f64| natural_shift(tempo, &span.markers, origin, (origin, origin + 5.0), SR, from);
            assert_eq!(natural_shift(&tempo, &span.markers, start, window, SR, from), Some(0.0));
            assert_eq!(shift(&tempo, start + 2.0), None, "動かした先のテンポは違う");
            let other = song(&[(0.0, 60.0), (8.0, 130.0), (16.0, 90.0)]);
            assert_eq!(shift(&TempoMap::from_song(&other), start), None);
        }
    }

    #[test]
    fn テンポが一定なら印は要らない() {
        let plain = Song { bpm: 120.0, ..Song::default() }.natural_span(3.0, SR, 0, 36_000);
        assert_eq!(plain, NaturalSpan { length_beats: 1.5, markers: Vec::new() });
        let flat = song(&[(0.0, 90.0), (32.0, 90.0)]).natural_span(4.0, SR, 0, 96_000);
        assert!((flat.length_beats - 3.0).abs() < 1e-9 && flat.markers.is_empty(), "{flat:?}");
    }

    #[test]
    fn 取り込んだ音は_1_小節からテンポに付いて来る() {
        let mode = |beats| StretchMode::for_import(beats, (4, 4));
        let short = [mode(0.5), mode(3.5)];
        assert_eq!(short, [StretchMode::Raw; 2]);
        assert_eq!([mode(3.999), mode(4.0), mode(30.0)], [StretchMode::Stretch; 3]);
        assert_eq!(StretchMode::for_import(3.0, (3, 4)), StretchMode::Stretch);
    }
}
