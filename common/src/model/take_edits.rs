//! **take の写像を変える編集**の、クリップから見た口。元の速さで読む音は、鳴る場所のテンポで読む所が決まるので、event だけでは
//! 編集できない ([`super::raw_heads`])。

use std::collections::HashSet;

use super::{
    AudioContent, AudioEvent, BeatMarker, Clip, ClipContent, ClipKey, ContentId, RawHead, RawPlace, RawTempos, Song, StretchMode, at_or_after, audio_take::RawReading, edit_run, joined_run, piece_runs, spans_overlap,
};

/// 伸ばす前の音を拍の印に写すときに許すずれ (秒)。
const BAKE_TOLERANCE_SECS: f64 = 0.0005;

/// オーディオの event の端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeEdge {
    Head,
    Tail,
}

/// 写像を変える編集を掛けるクリップ。
struct RemapAt<'a> {
    key: ClipKey,
    content: ContentId,
    clip: &'a Clip,
    is_cell: bool,
    tempos: &'a RawTempos,
}

impl RemapAt<'_> {
    /// つないだ片 `e` の take を、`after` の読み方に替える前に、見えている窓へ詰め直す。
    fn rebase(&self, e: &mut AudioEvent, after: &AudioEvent, sample_rate: u32) {
        let turns = after.reversed != e.reversed;
        let slices = becomes_slice(e, after);
        if !e.reads_in_real_time() {
            let fpb = self.mean_frames_per_beat(sample_rate);
            if turns || slices || !after.reads_in_real_time() {
                e.rebase_take(fpb, after);
            } else if e.take_head_beats > 0.0 {
                // 元の速さで読むと、窓の終わりまでに要る素材の量が変わるので、尻は詰めない。
                e.own_head(e.frame_sounding_at(e.take_head_beats, fpb));
            }
            return;
        }
        let from_song = self.origin() + e.take_start_in_clip_beats();
        let native = |a: f64, b: f64| self.secs(from_song + a, from_song + b) * f64::from(sample_rate);
        let start = self.clip.raw_start(e, &|a, b| self.secs(from_song + a, from_song + b) * e.raw_rate(sample_rate));
        let shown = self.shown(e);
        // どこも隠れていない音は、詰め直す所が無い ([`AudioEvent::rebase_take`] と同じ)。
        let whole = slices && start == 0.0 && e.take_head_beats <= 0.0 && e.take_tail_beats <= 0.0;
        if whole {
            return;
        }
        // 前に伸縮していたときの拍の印は、いま鳴っている所と合っている間だけ使う。
        #[allow(clippy::cast_precision_loss)]
        let marked = crate::audio_render::warp_source_frame(shown.0, &e.beat_markers).map(|f| f - e.source_start_frames as f64);
        let sounding = start + native(0.0, shown.0) * e.pitch_speed();
        if marked.is_none_or(|at| (at - sounding).abs() > BAKE_TOLERANCE_SECS * f64::from(sample_rate)) {
            e.beat_markers.clear();
        }
        let bends = if after.stretch_mode == StretchMode::Stretch && e.beat_markers.is_empty() {
            let (a, b) = (from_song + e.take_head_beats, from_song + e.take_head_beats + e.event_length_beats);
            self.tempos.for_clip(self.is_cell).bends_between(a, b).into_iter().map(|beat| beat - from_song).collect()
        } else {
            Vec::new()
        };
        let (laid, speed_after) = match e.pitch_speed() {
            // 切れ目の並びは移調で変わらないので、いまの音程で鳴っている並びのまま写す。
            speed if slices => (speed, 1.0),
            // 鳴っていた所だけを逆に読むので、遅く読む音の素材は、鳴っていた並びで終わりまで足りる。
            speed if turns => (speed.min(1.0), speed.max(1.0)),
            _ => (1.0, after.pitch_speed()),
        };
        let slack = BAKE_TOLERANCE_SECS * f64::from(sample_rate);
        e.lay_on_beats(&native, &RawReading { start, shown, laid, speed_after, turns, bends, slack });
    }

    /// `e` が、見えている頭で鳴らしている素材の錨。
    fn sounding(&self, e: &AudioEvent, sample_rate: u32) -> RawHead {
        let shown = self.shown(e).0;
        let beat = e.take_start_in_clip_beats() + shown;
        let place = RawPlace::at(self.is_cell, self.origin() + beat, e.raw_rate(sample_rate));
        let frame = if e.reads_in_real_time() {
            let take = self.origin() + e.take_start_in_clip_beats();
            let advance = |a: f64, b: f64| self.secs(take + a, take + b) * e.raw_rate(sample_rate);
            e.frame_at(self.clip.raw_start(e, &advance) + advance(0.0, shown))
        } else {
            e.frame_sounding_at(shown, self.mean_frames_per_beat(sample_rate))
        };
        RawHead { event: e.id, beat, frame, place }
    }

    /// `e` のうち、クリップに見えている区間 (take の拍)。どこも見えていなければ全部。
    fn shown(&self, e: &AudioEvent) -> (f64, f64) {
        let take = e.take_start_in_clip_beats();
        let (from, to) = self.clip.content_window();
        let (head, end) = (e.event_start_in_clip_beats, e.event_start_in_clip_beats + e.event_length_beats);
        if from.max(head) < to.min(end) { (from.max(head) - take, to.min(end) - take) } else { (head - take, end - take) }
    }

    /// content の 0 拍が居る、測る拍。
    fn origin(&self) -> f64 {
        self.clip.measured_from(self.is_cell)
    }

    fn secs(&self, from: f64, to: f64) -> f64 {
        self.tempos.for_clip(self.is_cell).seconds_between(from, to)
    }

    /// クリップの窓の中の平均のテンポで、元の速さの 1 拍の frame (スライスの中を読む速さ)。
    fn mean_frames_per_beat(&self, sample_rate: u32) -> f64 {
        let (from, to) = self.clip.song_window();
        let to = to.max(from + super::BEAT_EPS);
        self.tempos.for_clip(false).seconds_between(from, to) / (to - from) * f64::from(sample_rate)
    }
}

/// スライスに替えるか。切れ目は後で探すので、替えた時点ではまだ元の速さで読むように見える。
fn becomes_slice(before: &AudioEvent, after: &AudioEvent) -> bool {
    after.stretch_mode == StretchMode::Slice && before.stretch_mode != StretchMode::Slice
}

impl Song {
    /// **時間写像を変える編集** `f` (移調 / 逆再生 / 伸縮 mode) を、クリップごとの event の番号 `targets` へ 1 度に掛ける
    /// (`changes` が真の event だけ、窓の中でひと続きの片は 1 つの event として)。変わったら `true`。
    ///
    /// 写像の起点が変わる編集は、先に take を見えている窓へ詰め直す ([`AudioEvent::rebase_take`]) — 分割の片の写像の起点は窓の外
    /// (分割前の頭) にあるので、詰め直さずに変えると窓の頭の音が跳ぶ (逆再生なら隣の片の音を逆に読む)。元の速さで読む音の移調は、
    /// 頭だけを自分の take の頭にする ([`Self::own_raw_heads`])。
    pub fn remap_audio_events(
        &mut self,
        targets: &[(ClipKey, Vec<usize>)],
        changes: impl Fn(&AudioEvent) -> bool,
        f: impl Fn(&mut AudioEvent),
    ) -> bool {
        let tempos = RawTempos::of(self);
        let mut changed = false;
        let mut spelled: HashSet<ContentId> = HashSet::new();
        for (key, targets) in targets {
            let Some(content) = self.clip_by_key(*key).map(|c| c.content_id) else { continue };
            let Some(ClipContent::Audio(audio)) = self.clip_contents.get(&content) else { continue };
            let runs = piece_runs(&audio.events, targets);
            if !runs.iter().any(|run| joined_run(&audio.events, run).is_some_and(|e| changes(&e))) {
                continue;
            }
            changed = true;
            if spelled.insert(content) {
                self.spell_out_raw_heads(content, &tempos);
            }
            let Some(clip) = self.clip_by_key(*key).cloned() else { continue };
            let at = RemapAt { key: *key, content, is_cell: self.is_session_clip(*key), clip: &clip, tempos: &tempos };
            for run in runs {
                self.remap_run(&at, &run, &changes, &f);
            }
        }
        changed
    }

    /// [`Self::remap_audio_events`] の、ひと続きの片 `run` 1 つ分。
    fn remap_run(&mut self, at: &RemapAt<'_>, run: &[usize], changes: &impl Fn(&AudioEvent) -> bool, f: &impl Fn(&mut AudioEvent)) {
        let Some(ClipContent::Audio(audio)) = self.clip_contents.get(&at.content) else { return };
        let Some(before) = joined_run(&audio.events, run).filter(changes) else { return };
        let mut after = before.clone();
        f(&mut after);
        let pieces: Vec<(u32, f64)> = run.iter().map(|&i| (audio.events[i].id, audio.events[i].event_start_in_clip_beats)).collect();
        let sample_rate = self.media.audio_sources.get(&before.source_id).map(|s| s.sample_rate);
        let real = before.reads_in_real_time() && after.reads_in_real_time();
        if real && after.reversed == before.reversed && !becomes_slice(&before, &after) {
            let head = sample_rate.map(|rate| self.own_raw_heads(at.content, (&before, &after), &pieces, at.tempos, rate));
            self.edit_audio_run(at.content, run, |e| {
                if let Some(head) = head.filter(|_| e.take_head_beats > 0.0) {
                    e.own_head(head);
                }
                f(e);
            });
            return;
        }
        // 元の速さで読むようになるとき、見えている頭で鳴っていた素材 (中身を見る全クリップの)。
        let sounding = match sample_rate {
            Some(rate) if after.reads_in_real_time() && after.reversed == before.reversed => self.sounding_heads(at, &before, rate),
            _ => Vec::new(),
        };
        self.edit_audio_run(at.content, run, |e| {
            if let Some(sample_rate) = sample_rate {
                at.rebase(e, &after, sample_rate);
            }
            f(e);
        });
        let ids: Vec<u32> = pieces.iter().map(|(id, _)| *id).collect();
        self.forget_raw_heads(at.content, &ids);
        for (key, head) in sounding {
            let event = pieces.iter().rev().find(|(_, start)| at_or_after(head.beat, *start)).map_or(ids[0], |(id, _)| *id);
            if let Some(clip) = self.clip_by_key_mut(key) {
                clip.put_raw_head(RawHead { event, ..head });
            }
        }
    }

    /// 中身を見るクリップごとの、`e` が見えている頭で鳴らしている素材 (編集するクリップ `at` は、見えていなくても)。
    fn sounding_heads(&self, at: &RemapAt<'_>, e: &AudioEvent, sample_rate: u32) -> Vec<(ClipKey, RawHead)> {
        let sound = (e.event_start_in_clip_beats, e.event_start_in_clip_beats + e.event_length_beats);
        let edited = at.key;
        let of_track = |t: &'_ super::Track| {
            let heads = t.all_clips().filter(|c| c.content_id == at.content).filter_map(|clip| {
                let key = ClipKey { track_id: t.id, clip_id: clip.id };
                let at = RemapAt { key, clip, is_cell: t.session_clips.iter().any(|c| c.clip.id == clip.id), ..*at };
                (key == edited || spans_overlap(sound, clip.content_window())).then(|| (key, at.sounding(e, sample_rate)))
            });
            heads.collect::<Vec<_>>()
        };
        self.tracks.iter().flat_map(of_track).collect()
    }

    fn edit_audio_run(&mut self, content: ContentId, run: &[usize], f: impl FnOnce(&mut AudioEvent)) {
        if let Some(ClipContent::Audio(audio)) = self.clip_contents.get_mut(&content) {
            edit_run(&mut audio.events, run, f);
        }
    }

    /// クリップ `key` の `index` 番目の event の端を `delta` 拍動かす ([`AudioEvent::trim_left`] / [`AudioEvent::trim_right`])。
    /// 長さは `min_len` を下回らない。
    pub fn trim_audio_event(&mut self, key: ClipKey, index: usize, edge: TakeEdge, delta: f64, min_len: f64) -> bool {
        let tempos = RawTempos::of(self);
        let Some(clip) = self.clip_by_key(key) else { return false };
        let (content_id, leftmost) = (clip.content_id, clip.leftmost_beat());
        let Some(event) = self.clip_contents.get(&content_id).and_then(ClipContent::audio_events).and_then(|e| e.get(index)) else {
            return false;
        };
        let reach = self.source_reach(&tempos, key, event);
        let Some(ClipContent::Audio(audio)) = self.clip_contents.get_mut(&content_id) else { return false };
        audio.growing_take(&[index], |events| match edge {
            TakeEdge::Head => events[index].trim_left(delta, &reach, min_len, leftmost),
            TakeEdge::Tail => events[index].trim_right(delta, &reach, min_len),
        });
        let end = audio.events[index].event_start_in_clip_beats + audio.events[index].event_length_beats;
        self.extend_clip_to(key, end);
        true
    }

    /// クリップ `key` の event `indices` のうち Raw のものを、いま鳴っている並びのまま拍に写して Stretch にする (移調で速く読む分も
    /// 並びに残る)。写した後は、拍の軸を伸び縮みさせると音が付いてくる。
    pub(super) fn lay_raw_on_beats(&mut self, key: ClipKey, indices: &[usize]) {
        let Some((content, audio)) = self.audio_of(key) else { return };
        let raw: Vec<usize> = indices.iter().copied().filter(|&i| audio.events.get(i).is_some_and(|e| e.stretch_mode == StretchMode::Raw)).collect();
        if raw.is_empty() {
            return;
        }
        let (runs, ids) = (piece_runs(&audio.events, &raw), raw.iter().map(|&i| audio.events[i].id).collect::<Vec<_>>());
        let tempos = RawTempos::of(self);
        self.spell_out_raw_heads(content, &tempos);
        let is_cell = self.is_session_clip(key);
        let Some(clip) = self.clip_by_key(key).cloned() else { return };
        let origin = clip.measured_from(is_cell);
        for run in runs {
            let source = self.audio_of(key).and_then(|(_, audio)| self.media.audio_sources.get(&audio.events[run[0]].source_id));
            let sample_rate = source.map(|s| s.sample_rate);
            self.edit_audio_run(content, &run, |e| {
                if let Some(sample_rate) = sample_rate {
                    bake_raw_reading(&clip, e, origin, tempos.for_clip(is_cell), sample_rate);
                }
                e.stretch_mode = StretchMode::Stretch;
            });
        }
        self.forget_raw_heads(content, &ids);
    }

    /// クリップ `key` の `index` 番目の event の、take の拍 `beat` に warp marker を置く (音は変わらない)。Raw は Stretch に
    /// する。変わったら `true`。
    pub fn add_warp_marker(&mut self, key: ClipKey, index: usize, beat: f64) -> bool {
        self.edit_warp(key, index, |e| {
            e.pin_beat(beat);
        })
    }

    /// クリップ `key` の `index` 番目の event の warp marker `marker` を、take の拍 `beat` へ動かす。Raw は Stretch にする。
    pub fn move_warp_marker(&mut self, key: ClipKey, index: usize, marker: usize, beat: f64) -> bool {
        let event = self.audio_of(key).and_then(|(_, audio)| audio.events.get(index));
        let Some(from) = event.and_then(|e| e.beat_markers.get(marker)).map(|m| m.locked_beat) else { return false };
        self.edit_warp(key, index, |e| {
            // 両端に置き足すと、番号がずれる。
            let marker = e.beat_markers.iter().position(|m| (m.locked_beat - from).abs() < crate::audio_render::WARP_MARKER_MIN_GAP);
            if let Some(marker) = marker {
                crate::audio_render::move_warp_marker(&mut e.beat_markers, marker, beat);
            }
        })
    }

    /// クリップ `key` の `index` 番目の event の warp marker `marker` を消す (2 つ未満になれば、一様な伸縮に戻る)。
    pub fn delete_warp_marker(&mut self, key: ClipKey, index: usize, marker: usize) -> bool {
        let Some(e) = self.audio_of_mut(key).and_then(|(_, audio)| audio.events.get_mut(index)) else { return false };
        let found = marker < e.beat_markers.len();
        crate::audio_render::delete_warp_marker(&mut e.beat_markers, marker);
        found
    }

    /// クリップ `key` の `index` 番目の event の warp marker を `f` で編集する。変わったら `true`。
    ///
    /// 先に、warp marker が効く形にする: Raw は Stretch にし、marker が 2 つに足りなければ、音を
    /// 変えずに両端へ置く (1 つでは写像が決まらない)。効いていなかった marker は、その拍でいま鳴っている所に置き直す。
    fn edit_warp(&mut self, key: ClipKey, index: usize, f: impl FnOnce(&mut AudioEvent)) -> bool {
        let Some(event) = self.audio_of(key).and_then(|(_, audio)| audio.events.get(index)).cloned() else { return false };
        let idle = event.stretch_mode == StretchMode::Raw || event.beat_markers.len() < 2;
        let placed: Vec<f64> = event.beat_markers.iter().map(|m| m.locked_beat).collect();
        self.lay_raw_on_beats(key, &[index]);
        let Some(e) = self.audio_of_mut(key).and_then(|(_, audio)| audio.events.get_mut(index)) else { return false };
        if idle {
            if e.beat_markers.len() < 2 {
                e.pin_take();
            }
            // 見えている両端は、分割の片の継ぎ目。隣の片と続いたままにする。
            let shown = [e.take_head_beats, e.take_head_beats + e.event_length_beats];
            for beat in shown.into_iter().chain(placed) {
                e.pin_beat(beat);
            }
        }
        f(e);
        *e != event
    }

    /// クリップ `clip` の中身を `factor` 倍に伸縮したもの ([`ClipContent::apply_time_stretch`])。元の速さで読んでいた音は、伸ばす前に
    /// 鳴っていた位置から伸び縮みする。`tempo` = そのクリップの場所のテンポ、`origin` = content の 0 拍が居る拍。
    #[must_use]
    pub fn stretched_content(
        &self,
        clip: &Clip,
        origin: f64,
        tempo: &crate::audio_render::TempoMap<'_>,
        factor: f64,
    ) -> Option<ClipContent> {
        let mut content = self.clip_contents.get(&clip.content_id)?.clone();
        if let ClipContent::Audio(audio) = &mut content {
            for e in audio.events.iter_mut().filter(|e| e.stretch_mode == StretchMode::Raw) {
                if let Some(source) = self.media.audio_sources.get(&e.source_id) {
                    bake_raw_reading(clip, e, origin, tempo, source.sample_rate);
                }
            }
        }
        content.apply_time_stretch(factor);
        Some(content)
    }

    /// 中身 `content` の event `events` (番号) を、ほかの所へ写すときに運ぶ錨 ([`super::RawPlace::Carried`])。`key` = 写し元のクリップ。
    #[must_use]
    pub fn carried_event_heads(&self, key: ClipKey, events: &[usize]) -> Vec<super::RawHead> {
        let Some(clip) = self.clip_by_key(key) else { return Vec::new() };
        let Some(ClipContent::Audio(audio)) = self.clip_contents.get(&clip.content_id) else { return Vec::new() };
        // 窓に隠れた event も写せるので、中身の全部を見せる写しで測る。
        let (lo, hi) = audio.events.iter().fold(clip.content_window(), |(lo, hi), e| {
            (lo.min(e.event_start_in_clip_beats), hi.max(e.event_start_in_clip_beats + e.event_length_beats))
        });
        let origin = clip.content_origin_beat();
        let mut whole = Clip { start_beat: origin + lo, length_beats: hi - lo, content_offset_beats: lo, ..clip.clone() };
        self.raw_head_carrier().carry(key, &mut whole);
        let ids: Vec<u32> = events.iter().filter_map(|&i| audio.events.get(i)).map(|e| e.id).collect();
        whole.raw_heads.retain(|h| ids.contains(&h.event));
        whole.raw_heads
    }

    /// 中身 `content` に足した event へ、写し元の錨 `heads` を付け直す。`copied` = (写し元の event の id と開始拍, 足した event の番号)。
    pub fn place_event_heads(&mut self, content: ContentId, heads: &[super::RawHead], copied: &[((u32, f64), usize)]) {
        let Some(ClipContent::Audio(AudioContent { events, .. })) = self.clip_contents.get(&content) else { return };
        let placed: Vec<super::RawHead> = copied
            .iter()
            .filter_map(|&((id, start), at)| {
                let (head, e) = (heads.iter().find(|h| h.event == id)?, events.get(at)?);
                Some(super::RawHead { event: e.id, beat: head.beat - start + e.event_start_in_clip_beats, ..*head })
            })
            .collect();
        self.put_carried_heads(content, &placed);
    }
}

impl AudioEvent {
    /// 一様に伸び縮みしている take の両端に warp marker を置く。
    pub(super) fn pin_take(&mut self) {
        let (start, end) = (self.source_start_frames, self.source_end_frames);
        self.beat_markers = vec![BeatMarker { source_frame: start, locked_beat: 0.0 }, BeatMarker { source_frame: end, locked_beat: self.take_length_beats() }];
    }

    /// take の拍 `beat` で鳴っている素材を、そこに留める (もう marker があれば、そのまま)。
    fn pin_beat(&mut self, beat: f64) {
        let Some(frame) = crate::audio_render::warp_source_frame(beat, &self.beat_markers) else { return };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let frame = frame.round().max(0.0) as u64;
        crate::audio_render::add_warp_marker(&mut self.beat_markers, frame, beat);
    }
}

/// Raw の event `e` がいま読んでいる位置が take の拍に比例しなければ、拍の印に写す (Raw をやめて拍で伸び縮みさせても、頭と途中の
/// 素材が変わらないように)。
fn bake_raw_reading(clip: &Clip, e: &mut AudioEvent, origin: f64, tempo: &crate::audio_render::TempoMap<'_>, sample_rate: u32) {
    let head = origin + e.take_start_in_clip_beats();
    let (len, rate) = (e.take_length_beats(), e.raw_rate(sample_rate));
    let advance = |a: f64, b: f64| tempo.seconds_between(head + a, head + b) * rate;
    let start = clip.raw_start(e, &advance);
    let at = |beat: f64| start + advance(0.0, beat);
    let slack = BAKE_TOLERANCE_SECS * rate;
    #[allow(clippy::cast_precision_loss)]
    let window = e.source_window_frames() as f64;
    let beats: Vec<f64> = std::iter::once(0.0).chain(tempo.bends_between(head, head + len).into_iter().map(|b| b - head)).chain([len]).collect();
    if beats.iter().all(|&b| (at(b) - window * b / len).abs() <= slack) {
        // Raw では効いていなかった、前の伸縮の印を生き返らせない。
        e.beat_markers.clear();
        return;
    }
    let nodes = super::natural_span::straight_marks(beats.into_iter().map(|b| (b, at(b))), slack);
    #[allow(clippy::cast_precision_loss)]
    let source_start = e.source_start_frames as f64;
    e.beat_markers = marks_through(&nodes, source_start);
}

/// 折れ線 `nodes` (拍, `source_start` からの frame) の印。素材の頭より手前は印にできないので、素材が始まる拍から。
pub(super) fn marks_through(nodes: &[(f64, f64)], source_start: f64) -> Vec<BeatMarker> {
    let first = nodes.partition_point(|n| source_start + n.1 < 0.0);
    // 素材が始まる拍と、そこでの 1 拍あたりの frame。
    let crossing = |a: &(f64, f64), b: &(f64, f64)| {
        let slope = (b.1 - a.1) / (b.0 - a.0);
        (slope.is_finite() && slope > 0.0).then(|| ((a.0 + (-source_start - a.1) / slope, -source_start), slope))
    };
    if let [.., a, b] = nodes
        && first == nodes.len()
    {
        // 全部が素材の頭より手前: 最後の傾きのまま、素材の頭から。
        return crossing(a, b).map_or_else(Vec::new, |(at, slope)| marks_through(&[at, (at.0 + 1.0, at.1 + slope)], source_start));
    }
    let entry = first.checked_sub(1).and_then(|i| Some(crossing(nodes.get(i)?, nodes.get(first)?)?.0));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let marker = |&(locked_beat, pos): &(f64, f64)| BeatMarker { source_frame: (source_start + pos).round().max(0.0) as u64, locked_beat };
    entry.iter().chain(&nodes[first..]).map(marker).collect()
}
