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
}

/// 取り込む音。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImportedSound {
    /// 音声のファイル (録った音の切り出しも)。
    File,
    /// テンポの分かっているループ。曲のどこに置いても、その拍の数だけの長さになる (繰り返す長さは [`loop_beats`])。
    Loop { bpm: f32 },
    /// 動画と対で置く音声。映像は実時間で進むので、音も元の速さのまま鳴らす (テンポに付いて来ると、口と声がずれる)。
    OfVideo,
}

/// `secs` が、`bpm` でちょうど何拍か (2 拍以上、半端はファイルの端の丸めの分だけ許す)。
#[must_use]
pub fn whole_beats(secs: f64, bpm: f64) -> Option<f64> {
    let beats = secs * bpm / 60.0;
    let whole = beats.round();
    (whole >= 2.0 && (beats - whole).abs() <= 0.03 + beats * 0.0015).then_some(whole)
}

/// `secs` のループが、`bpm` で何拍ごとに繰り返すか。端の丸めや余韻があっても、拍の数ちょうどで戻る。試聴と、曲へ入れる長さが
/// 同じになるように、両方ここで決める。
#[must_use]
pub fn loop_beats(secs: f64, bpm: f64) -> f64 {
    (secs * bpm / 60.0).round().max(1.0)
}

/// 曲の上で実時間で鳴った音の、拍での姿と、新しく置くときの鳴らし方。
#[derive(Debug, Clone, PartialEq)]
pub struct NaturalSpan {
    pub length_beats: f64,
    /// 既定は [`StretchMode::NEW_CLIP`]。テンポを変調で揺らす曲のアレンジでは、どの拍で鳴ったかを後から求められないので、元の速さのまま。
    pub stretch_mode: StretchMode,
    /// 音の頭からの拍と素材の位置。直線で足りれば (テンポが一定なら) 空。
    pub markers: Vec<BeatMarker>,
}

impl NaturalSpan {
    fn straight(length_beats: f64) -> Self {
        Self { length_beats, stretch_mode: StretchMode::NEW_CLIP, markers: Vec::new() }
    }

    /// 元の速さのまま鳴らす。
    fn raw(self) -> Self {
        Self { stretch_mode: StretchMode::Raw, markers: Vec::new(), ..self }
    }

    /// 短い音は元の速さのまま ([`FOLLOWS_TEMPO_FROM_BARS`])。
    fn for_import(self, time_sig: (u8, u8)) -> Self {
        let bars = self.length_beats / beats_per_bar(time_sig);
        if bars < FOLLOWS_TEMPO_FROM_BARS - BAR_SLACK { self.raw() } else { self }
    }
}

impl Song {
    /// 取り込んだファイル (`frames` フレーム) を曲の `start_beat` (`None` = ランチャーのセル) に置くときの、長さと鳴らし方。
    /// **取り込みの既定を決める唯一の口** — アレンジ・ランチャー帯・Mixer のセル・オーディオエディタ・動画の対の音声が全部ここを通る。
    #[must_use]
    pub fn imported_span(&self, sound: ImportedSound, start_beat: Option<f64>, sample_rate: u32, frames: u64) -> NaturalSpan {
        let natural = || self.natural_span(start_beat, sample_rate, 0, frames);
        match sound {
            ImportedSound::File => natural().for_import(self.time_sig),
            ImportedSound::OfVideo => natural().raw(),
            ImportedSound::Loop { bpm } => {
                #[allow(clippy::cast_precision_loss)]
                let (secs, bpm) = (frames as f64 / f64::from(sample_rate.max(1)), f64::from(bpm));
                NaturalSpan::straight(whole_beats(secs, bpm).unwrap_or(secs * bpm / 60.0))
            }
        }
    }

    /// 素材の `source_start` から `frames` フレームを、曲の `start_beat` から実時間で鳴らしたときの姿。`None` はランチャーのセル:
    /// 曲のどこで鳴るか決まらないので、曲の基本のテンポで測る。
    #[must_use]
    pub fn natural_span(&self, start_beat: Option<f64>, sample_rate: u32, source_start: u64, frames: u64) -> NaturalSpan {
        if sample_rate == 0 {
            return NaturalSpan::straight(0.0);
        }
        let sr = f64::from(sample_rate);
        #[allow(clippy::cast_precision_loss)]
        let secs = frames as f64 / sr;
        let at_base = || NaturalSpan::straight(secs * f64::from(self.bpm.max(1.0)) / 60.0);
        let Some(start_beat) = start_beat else { return at_base() };
        let modulated = crate::tempo_map::has_tempo_modulation(self);
        if !crate::tempo_map::has_tempo_automation(self) {
            return if modulated { at_base().raw() } else { at_base() };
        }
        let tempo = TempoMap::from_song(self);
        let end = tempo.seconds_to_beat(tempo.beat_to_seconds(start_beat) + secs);
        let nodes = tempo.marks_between(start_beat, end).chain([end]).map(|beat| (beat - start_beat, tempo.seconds_between(start_beat, beat)));
        let marks = straight_marks(std::iter::once((0.0, 0.0)).chain(nodes), MARKER_TOLERANCE_SECS);
        let length_beats = end - start_beat;
        if modulated {
            return NaturalSpan::straight(length_beats).raw();
        }
        if marks.len() <= 2 {
            return NaturalSpan::straight(length_beats);
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let marker = |(locked_beat, at): (f64, f64)| BeatMarker { source_frame: source_start + (at * sr).round() as u64, locked_beat };
        NaturalSpan { markers: marks.into_iter().map(marker).collect(), ..NaturalSpan::straight(length_beats) }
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

/// Stretch の event が従う拍の印。印の無い event は、take の両端に印があるのと同じ (直線)。`source` = source 窓 (frame)。
#[must_use]
pub fn marks_of(markers: &[BeatMarker], source: (u64, u64), take_beats: f64) -> std::borrow::Cow<'_, [BeatMarker]> {
    if markers.len() >= 2 {
        return markers.into();
    }
    vec![BeatMarker { source_frame: source.0, locked_beat: 0.0 }, BeatMarker { source_frame: source.1, locked_beat: take_beats }].into()
}

/// 拍の印 `markers` ([`marks_of`]、`locked_beat` の昇順) のとおりに読む音が、曲のいまのテンポで元の速さのまま鳴らしたのと同じか。同じなら、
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
            let span = curved.natural_span(Some(start), SR, from, frames);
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
        let plain = Song { bpm: 120.0, ..Song::default() }.natural_span(Some(3.0), SR, 0, 36_000);
        assert_eq!(plain, NaturalSpan::straight(1.5));
        let flat = song(&[(0.0, 90.0), (32.0, 90.0)]).natural_span(Some(4.0), SR, 0, 96_000);
        assert!((flat.length_beats - 3.0).abs() < 1e-9 && flat.markers.is_empty(), "{flat:?}");
    }

    /// セルは曲の基本のテンポで測る (小節に合わせてループするので、変調で揺れる曲でもテンポに付いて来る)。変調で揺れるアレンジの音は、
    /// どの拍で鳴ったか分からないので、元の速さのまま。
    #[test]
    fn セルと_テンポを変調する曲() {
        let mut song = song(&[(0.0, 60.0), (32.0, 180.0)]);
        assert_eq!(song.natural_span(None, SR, 0, 96_000), NaturalSpan::straight(4.0));
        let before = song.natural_span(Some(2.0), SR, 0, 480_000);
        assert!(before.stretch_mode == StretchMode::Stretch && !before.markers.is_empty());
        song.song_mod_routings.push(crate::model::ModRouting {
            id: 1,
            target: AutomationTarget::SongTempo,
            source_id: 1,
            depth: 0.2,
            polarity: Default::default(),
            enabled: true,
        });
        let raw = song.natural_span(Some(2.0), SR, 0, 480_000);
        assert_eq!((raw.stretch_mode, raw.length_beats, raw.markers.len()), (StretchMode::Raw, before.length_beats, 0));
        assert_eq!(song.imported_span(ImportedSound::File, Some(2.0), SR, 480_000).stretch_mode, StretchMode::Raw);
        assert_eq!(song.imported_span(ImportedSound::File, None, SR, 480_000), NaturalSpan::straight(20.0));
    }

    #[test]
    fn 取り込んだ音は_1_小節からテンポに付いて来る() {
        let mode = |beats| NaturalSpan::straight(beats).for_import((4, 4)).stretch_mode;
        let short = [mode(0.5), mode(3.5)];
        assert_eq!(short, [StretchMode::Raw; 2]);
        assert_eq!([mode(3.999), mode(4.0), mode(30.0)], [StretchMode::Stretch; 3]);
        assert_eq!(NaturalSpan::straight(3.0).for_import((3, 4)).stretch_mode, StretchMode::Stretch);
    }
}
