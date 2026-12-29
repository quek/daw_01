//! take を、source の窓の外に残っている素材へどこまで伸ばせるか ([`Song::source_reach`])。

use super::{AudioEvent, ClipKey, RawTempos, Song};
use crate::audio_render::TempoMap;

/// 1 つの take の、素材の残りの読み方。
pub struct SourceReach<'t> {
    /// 伸縮率が決まらない退化した take を読む速さ (1 拍の frame)。
    pub(super) native_fpb: f64,
    /// ファイルの frame 数。
    pub(super) file_frames: u64,
    /// 元の速さで読む take だけ。
    raw: Option<RawReach<'t>>,
}

/// 元の速さで読む take の両端。拍ではなく流れた時間で進むので、その場所のテンポで決まる。
struct RawReach<'t> {
    tempo: &'t TempoMap<'static>,
    /// take の頭と尻の拍 (アレンジは曲の拍)。
    ends: (f64, f64),
    /// take の頭の手前 / 尻の先で読む素材が、source の窓からはみ出している frame。負なら、窓の中に余りがある。
    over: (f64, f64),
    /// 1 秒に進む frame。
    rate: f64,
}

impl SourceReach<'_> {
    /// 伸縮率だけで決まる take の読み方 (拍で伸び縮みする take、または置き場の無い event)。
    #[must_use]
    pub fn by_beats(native_fpb: f64, file_frames: u64) -> Self {
        Self { native_fpb, file_frames, raw: None }
    }

    /// take `e` の端の先に、素材が残っている拍。`spare` = source の窓の外に残っている frame。
    pub(super) fn room(&self, e: &AudioEvent, at_end: bool, spare: u64) -> f64 {
        let Some(raw) = &self.raw else {
            return super::audio_take::frames_as_beats(spare, e.take_frames_per_beat(self.native_fpb));
        };
        #[allow(clippy::cast_precision_loss)]
        let spare = spare as f64;
        let (end, over) = if at_end { (raw.ends.1, raw.over.1) } else { (raw.ends.0, raw.over.0) };
        let secs = ((spare - over) / raw.rate).max(0.0);
        if at_end { raw.tempo.beat_after(end, secs) - end } else { end - raw.tempo.beat_after(end, -secs) }
    }

    /// take を端の先へ `beats` 拍伸ばすとき、source の窓へ足す frame と、実際に伸ばせる拍。伸ばせなければ `None`。
    pub(super) fn extension(&self, e: &AudioEvent, at_end: bool, beats: f64, spare: u64) -> Option<(u64, f64)> {
        let Some(raw) = &self.raw else {
            return super::audio_take::take_extension(beats, e.take_frames_per_beat(self.native_fpb), spare);
        };
        let granted = beats.min(self.room(e, at_end, spare));
        if granted.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            return None;
        }
        let (secs, over) = if at_end {
            (raw.tempo.seconds_between(raw.ends.1, raw.ends.1 + granted), raw.over.1)
        } else {
            (raw.tempo.seconds_between(raw.ends.0 - granted, raw.ends.0), raw.over.0)
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let frames = (over + secs * raw.rate).ceil().max(0.0) as u64;
        Some((frames.min(spare), granted))
    }
}

impl Song {
    /// クリップ `key` の event `e` の take を、素材の残りへ伸ばすときの読み方。音源が無ければ伸ばせない。
    pub(super) fn source_reach<'t>(&self, tempos: &'t RawTempos, key: ClipKey, e: &AudioEvent) -> SourceReach<'t> {
        let Some((source, clip)) = self.media.audio_sources.get(&e.source_id).zip(self.clip_by_key(key)) else {
            return SourceReach::by_beats(0.0, 0);
        };
        let native_fpb = f64::from(source.sample_rate) * 60.0 / f64::from(self.bpm.max(1.0));
        let is_cell = self.is_session_clip(key);
        let raw = e.reads_in_real_time().then(|| {
            let tempo = tempos.for_clip(is_cell);
            let start = e.take_start_in_clip_beats() + if is_cell { 0.0 } else { clip.content_origin_beat() };
            let ends = (start, start + e.take_length_beats());
            let rate = e.raw_rate(source.sample_rate);
            let advance = |a: f64, b: f64| tempo.seconds_between(start + a, start + b) * rate;
            let head = clip.raw_start(e, &advance);
            #[allow(clippy::cast_precision_loss)]
            let window = e.source_window_frames() as f64;
            RawReach { tempo, ends, over: (-head, head + advance(0.0, e.take_length_beats()) - window), rate }
        });
        SourceReach { native_fpb, file_frames: source.frames, raw }
    }
}
