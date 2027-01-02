//! **元の速さで読む音声の event ([`AudioEvent::reads_in_real_time`]) と映像の event が、見えている頭で読む素材の位置** (錨、[`RawHead`])。
//!
//! 元の速さの音は拍ではなく流れた時間で進むので、「見えている頭が take の頭から何拍後か」だけでは、頭の素材が決まらない:
//! テンポの違う所へ動かす・セルにする・ほかの場所のテンポを変えると、同じ拍が別の素材になる。なのでクリップが、見えている event
//! ごとに content の拍 1 つと素材の位置を結ぶ錨を持つ (中身を共有するクリップでも別々)。
//!
//! - **読み方は 1 つ**: 錨の素材から、先も手前も、曲のその場所で流れる時間で進む ([`Clip::raw_anchor`] / 映像は [`Clip::video_micros`])。
//!   再生・波形・コードの記録・詰め直しが同じこれを使う。音声と映像を同じ規則で合わせるので、対の 2 つを一緒に割って動かしてもずれない。
//! - **続きは 1 本**: 同じ take の隣り合う片は、先頭の片だけが錨で決まり、後ろはそこから流れた時間で決まる ([`Song::settle_raw_heads`])。
//!   だから割ってからテンポを変えても継ぎ目は飛ばない。続きかどうかは**覚えない**: 前に合わせた時の場所とテンポ ([`RawPlace`]) で、前の片を
//!   読み進めた所が後ろの片の頭だったか、を毎回見る。離れた片はそのとき鳴っていた位置が、そのまま自分の錨になる。
//! - 窓を動かす編集 (分割・trim・上書き・貼り付けなど) は、テンポを知らずに窓だけを動かせる。頭が縮んだ分は、測った時の場所とテンポで進める。

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use super::{AudioEvent, BEAT_EPS, Clip, ClipContent, ClipKey, ContentId, MediaPools, MediaRemap, RawHead, RawPlace, Song, StretchMode, VideoEvent, same_beat, spans_overlap};
use crate::audio_render::TempoMap;

/// 前の片の続きとみなすずれ (素材の frame)。
const JOIN_TOLERANCE: f64 = 1.0;

/// [`JOIN_TOLERANCE`] の、映像の分 (マイクロ秒。音声の 1 frame とほぼ同じ長さ)。
const VIDEO_JOIN_TOLERANCE: f64 = 20.0;

/// 隣り合うとみなすずれ (拍)。
const TOUCH_BEATS: f64 = 1e-6;

impl AudioEvent {
    /// 素材を元の速さで読み続けるか (切れ目の無い Slice は、全体が 1 つのスライス)。
    #[must_use]
    pub fn reads_in_real_time(&self) -> bool {
        self.stretch_mode == StretchMode::Raw || (self.stretch_mode == StretchMode::Slice && self.onsets.is_empty())
    }

    /// 1 秒に進む素材の frame (元の速さで読むとき。移調で速く読む分も含む)。
    #[must_use]
    pub fn raw_rate(&self, sample_rate: u32) -> f64 {
        f64::from(sample_rate) * crate::audio_render::pitch_factor(self.pitch_semitones)
    }

    /// source 窓の頭から読む向きの位置 `pos` の、素材の中の位置 (逆再生は窓の末尾から)。窓を伸び縮みさせても、
    /// 同じ音は同じ値。
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn frame_at(&self, pos: f64) -> f64 {
        if self.reversed { self.source_end_frames as f64 - pos } else { self.source_start_frames as f64 + pos }
    }

    /// [`Self::frame_at`] の逆。
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn pos_of(&self, frame: f64) -> f64 {
        if self.reversed { self.source_end_frames as f64 - frame } else { frame - self.source_start_frames as f64 }
    }

    /// 読み進めるとき、[`Self::frame_at`] が増える向き。
    fn direction(&self) -> f64 {
        if self.reversed { -1.0 } else { 1.0 }
    }
}

impl Clip {
    /// 元の速さで読む event `e` の錨: (take の拍, source 窓の頭から読む向きの frame)。無ければ take の頭から読む。
    #[must_use]
    pub fn raw_anchor(&self, e: &AudioEvent) -> Option<(f64, f64)> {
        if !e.reads_in_real_time() {
            return None;
        }
        let head = self.raw_head(e.id)?;
        Some((head.beat - e.take_start_in_clip_beats(), e.pos_of(head.frame)))
    }

    /// 映像の event `e` がいま映す素材の時刻 (マイクロ秒)。`secs_since(拍)` = content のその拍からいままでに流れた秒。素材の外は、
    /// 端のコマで止まる。
    #[must_use]
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn video_micros(&self, e: &VideoEvent, secs_since: &dyn Fn(f64) -> f64) -> u64 {
        let natural = (e.take_start_in_clip_beats(), e.source_start_micros as f64);
        let (beat, at) = self.raw_head(e.id).map_or(natural, |h| (h.beat, h.frame));
        let micros = (at + secs_since(beat) * e.micros_per_sec()).round() as u64;
        micros.max(e.source_start_micros).min(e.source_end_micros)
    }

    /// event `e` が take の頭 (0 拍) で読む素材の位置 ([`raw_start`])。
    #[must_use]
    pub fn raw_start(&self, e: &AudioEvent, advance: &dyn Fn(f64, f64) -> f64) -> f64 {
        raw_start(self.raw_anchor(e), advance)
    }

    fn raw_head(&self, event: u32) -> Option<&RawHead> {
        self.raw_heads.binary_search_by_key(&event, |h| h.event).ok().map(|i| &self.raw_heads[i])
    }

    /// 錨を測るとき、content の 0 拍が居る拍 (アレンジは曲の拍、セルは content の拍)。
    #[must_use]
    pub(super) fn measured_from(&self, is_cell: bool) -> f64 {
        if is_cell { 0.0 } else { self.content_origin_beat() }
    }

    /// 錨を足す (その event に既にあれば置き換える)。
    pub(super) fn put_raw_head(&mut self, head: RawHead) {
        match self.raw_heads.binary_search_by_key(&head.event, |h| h.event) {
            Ok(i) => self.raw_heads[i] = head,
            Err(i) => self.raw_heads.insert(i, head),
        }
    }

    /// 錨の無い event `e` が、content の拍 `beat` で読む素材を、同じ並びのいちばん近い錨から求める。
    fn recalled(&self, e: &Reading, beat: f64, events: &Events, tempos: &RawTempos, is_cell: bool) -> Option<RawHead> {
        let rate = e.speed?.abs();
        let on_line = |h: &&RawHead| events.by_id(h.event).is_some_and(|o| on_same_line(o, e));
        let near = |a: &&RawHead, b: &&RawHead| a.beat.total_cmp(&b.beat);
        let before = self.raw_heads.iter().filter(|h| h.beat <= beat).filter(on_line).max_by(near);
        let h = before.or_else(|| self.raw_heads.iter().filter(|h| h.beat > beat).filter(on_line).min_by(near))?;
        let origin = self.measured_from(is_cell);
        let here = || tempos.for_clip(is_cell).seconds_between(origin + h.beat, origin + beat) * rate;
        let frame = h.frame + tempos.advance(h.place, beat - h.beat).unwrap_or_else(here) * e.direction();
        Some(RawHead { event: e.id, beat, frame, place: h.place.moved(beat - h.beat) })
    }

    /// 窓に現れた片のうち、続いていた片が全部窓に隠れたものに、隠れた錨から錨を付ける。
    fn recall_raw_heads(&mut self, events: &Events, tempos: &RawTempos, is_cell: bool) {
        if self.raw_heads.is_empty() {
            return;
        }
        let window = self.content_window();
        let shown = || events.within(window).filter(|e| e.real && spans_overlap((e.start, e.end()), window));
        let mut anchored: HashMap<TakeId, Vec<&Reading>> = HashMap::new();
        let mut bare = Vec::new();
        for e in shown() {
            if self.raw_head(e.id).is_some() {
                anchored.entry(e.take).or_default().push(e);
            } else {
                bare.push(e);
            }
        }
        bare.retain(|e| !anchored.get(&e.take).is_some_and(|on| on.iter().any(|o| on_same_line(o, e))));
        let recall = |e: &&Reading| self.recalled(e, e.start.max(window.0), events, tempos, is_cell);
        let heads: Vec<RawHead> = bare.iter().filter_map(recall).collect();
        heads.into_iter().for_each(|h| self.put_raw_head(h));
    }

    /// 錨の居る event が割れて別の片になっていれば、そちらへ付け替える。
    fn rehome_raw_heads(&mut self, events: &Events) {
        let mut moved = Vec::new();
        for h in &self.raw_heads {
            let Some(e) = events.by_id(h.event).filter(|e| h.beat >= e.end() - BEAT_EPS) else { continue };
            let holds = |o: &&Reading| o.start <= h.beat + BEAT_EPS && h.beat < o.end() - BEAT_EPS;
            let owner = events.within((h.beat, h.beat + TOUCH_BEATS)).filter(holds).find(|o| o.take.key == e.take.key);
            if let Some(owner) = owner.filter(|o| self.raw_head(o.id).is_none()) {
                moved.push((h.event, owner.id));
            }
        }
        for (from, to) in moved {
            if let Ok(i) = self.raw_heads.binary_search_by_key(&from, |h| h.event) {
                let head = self.raw_heads.remove(i);
                self.put_raw_head(RawHead { event: to, ..head });
            }
        }
    }
}

/// 中身 `content` を見る全クリップと、セルか。
fn viewers(tracks: &mut [super::Track], content: ContentId) -> impl Iterator<Item = (&mut Clip, bool)> {
    fn of_track(t: &mut super::Track) -> impl Iterator<Item = (&mut Clip, bool)> {
        let cells = t.session_clips.iter_mut().map(|c| (&mut c.clip, true));
        t.clips.iter_mut().map(|c| (c, false)).chain(cells)
    }
    tracks.iter_mut().flat_map(of_track).filter(move |(c, _)| c.content_id == content)
}

/// 同じ take の、同じ並べ方の event か。
fn on_same_line(a: &Reading, b: &Reading) -> bool {
    a.take == b.take && (a.take_start - b.take_start).abs() < TOUCH_BEATS
}

/// 中身の event 1 つの、素材の読み方 (音声と映像で同じ形)。位置の単位は、音声は素材の frame、映像はマイクロ秒。
struct Reading {
    id: u32,
    /// 元の速さで読むか。
    real: bool,
    start: f64,
    len: f64,
    /// take の頭の content の拍。
    take_start: f64,
    take: TakeId,
    /// take の頭で読む素材の位置。
    natural: f64,
    /// 1 秒に進む量 (逆再生は負)。素材が分からなければ `None`。
    speed: Option<f64>,
    /// 前の片の続きとみなすずれ。
    tolerance: f64,
}

impl Reading {
    fn of_audio(e: &AudioEvent, sources: &Sources) -> Self {
        Self {
            id: e.id,
            real: e.reads_in_real_time(),
            start: e.event_start_in_clip_beats,
            len: e.event_length_beats,
            take_start: e.take_start_in_clip_beats(),
            take: TakeId {
                key: TakeKey::Audio { take: e.take_key(), source: e.source_id },
                reversed: e.reversed,
                speed: u64::from(e.pitch_semitones.to_bits()),
            },
            natural: e.frame_at(0.0),
            speed: sources.get(&e.source_id).map(|s| e.raw_rate(s.sample_rate) * e.direction()),
            tolerance: JOIN_TOLERANCE,
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn of_video(e: &VideoEvent) -> Self {
        Self {
            id: e.id,
            real: true,
            start: e.event_start_in_clip_beats,
            len: e.event_length_beats,
            take_start: e.take_start_in_clip_beats(),
            take: TakeId {
                key: TakeKey::Video { source: e.source_id, from: e.source_start_micros },
                reversed: false,
                speed: e.playback_speed().to_bits(),
            },
            natural: e.source_start_micros as f64,
            speed: Some(e.micros_per_sec()),
            tolerance: VIDEO_JOIN_TOLERANCE,
        }
    }

    fn end(&self) -> f64 {
        self.start + self.len
    }

    fn direction(&self) -> f64 {
        if self.take.reversed { -1.0 } else { 1.0 }
    }
}

/// 中身の event を、id と区間で引く (細かく割った長い録音は、たくさんのクリップが同じ中身の一部ずつを見る)。
struct Events {
    events: Vec<Reading>,
    ids: HashMap<u32, usize>,
    /// 開始拍順の番号。
    by_start: Vec<usize>,
    longest: f64,
}

impl Events {
    /// 音声と映像の中身だけが持つ。
    fn of(content: &ClipContent, media: &MediaPools) -> Option<Self> {
        let events: Vec<Reading> = match content {
            ClipContent::Audio(a) => a.events.iter().map(|e| Reading::of_audio(e, &media.audio_sources)).collect(),
            ClipContent::Video(v) => v.events.iter().map(Reading::of_video).collect(),
            ClipContent::Midi(_) | ClipContent::Image(_) | ClipContent::Text(_) | ClipContent::Automation(_) => return None,
        };
        let mut by_start: Vec<usize> = (0..events.len()).collect();
        by_start.sort_by(|&a, &b| events[a].start.total_cmp(&events[b].start));
        let longest = events.iter().map(|e| e.len).fold(0.0, f64::max);
        let ids = events.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
        Some(Self { events, ids, by_start, longest })
    }

    fn by_id(&self, id: u32) -> Option<&Reading> {
        self.ids.get(&id).map(|&i| &self.events[i])
    }

    /// 区間 `window` に掛かりうる event。
    fn within(&self, window: (f64, f64)) -> impl Iterator<Item = &Reading> {
        let start = |i: &usize| self.events[*i].start;
        let from = self.by_start.partition_point(|i| start(i) < window.0 - self.longest - TOUCH_BEATS);
        let to = self.by_start.partition_point(|i| start(i) < window.1);
        self.by_start[from..to.max(from)].iter().map(|&i| &self.events[i])
    }

    /// クリップ `clip` に見えている、元の速さで読む片。
    fn pieces(&self, i: usize, clip: &Clip, is_cell: bool) -> Vec<Piece> {
        self.within(clip.content_window()).filter_map(|e| Piece::of(i, clip, is_cell, e)).collect()
    }
}

type Sources = HashMap<super::AudioSourceId, super::AudioSource>;

/// 元の速さで読む event が、take の頭 (0 拍) で読む素材の位置 (source 窓の頭から、読む向きの frame。負なら、まだ素材が始まって
/// いない)。錨 `anchor` ([`Clip::raw_anchor`]) から `advance(a, b)` (take の拍 `a` から `b` までに進む frame。移調で速く読む分も
/// 含む) で戻す。take の頭から読むのと 1 frame も違わなければ、ちょうど 0。
#[must_use]
pub fn raw_start(anchor: Option<(f64, f64)>, advance: &dyn Fn(f64, f64) -> f64) -> f64 {
    let start = anchor.map_or(0.0, |(beat, pos)| pos - advance(0.0, beat));
    if start.abs() > 1.0 { start } else { 0.0 }
}

/// 曲のテンポと、ランチャーのセルを測るテンポ。
///
/// セルは曲のどこで鳴るか決まらないので、曲のテンポが一定ならその値、動くなら曲の基本のテンポで測る。
#[derive(Debug)]
pub struct RawTempos {
    song: TempoMap<'static>,
    cell: TempoMap<'static>,
    /// 鳴らす時々でテンポが変わりうるか。
    varies: bool,
}

impl RawTempos {
    #[must_use]
    pub fn of(song: &Song) -> Self {
        let table = crate::tempo_map::has_tempo_automation(song).then(|| std::rc::Rc::new(crate::tempo_map::TempoMap::from_song(song)));
        let varies = table.is_some() || song.song_mod_routings.iter().any(|r| r.enabled && r.target == super::AutomationTarget::SongTempo);
        let cell = Self::for_cells(song.bpm, table.as_deref());
        Self { song: TempoMap::with_table(song.bpm.max(1.0), table), cell, varies }
    }

    /// セルを測るテンポ (`table` = 曲のテンポの表)。セルの波形も、これで描く。
    #[must_use]
    pub fn for_cells(bpm: f32, table: Option<&crate::tempo_map::TempoMap>) -> TempoMap<'static> {
        #[allow(clippy::cast_possible_truncation)]
        let flat = table.and_then(crate::tempo_map::TempoMap::steady_bpm).map_or(bpm.max(1.0), |bpm| bpm as f32);
        TempoMap::constant(flat)
    }

    /// クリップを測るテンポ。
    #[must_use]
    pub fn for_clip(&self, is_cell: bool) -> &TempoMap<'static> {
        if is_cell { &self.cell } else { &self.song }
    }

    /// 2 か所 `a` と `b` で測った間に進む frame。どちらかの場所を覚えていなければ `None`。
    fn between(&self, a: RawPlace, b: RawPlace) -> Option<f64> {
        let beats = match (a, b) {
            (RawPlace::Song { at, rate }, RawPlace::Song { at: to, rate: other })
            | (RawPlace::Cell { at, rate }, RawPlace::Cell { at: to, rate: other })
                if rate == other =>
            {
                to - at
            }
            _ => return None,
        };
        self.advance(a, beats)
    }

    /// 前に測った場所 `place` から、`beats` 拍で進む frame。場所を覚えていなければ `None`。
    fn advance(&self, place: RawPlace, beats: f64) -> Option<f64> {
        let (tempo, at, rate) = match place {
            RawPlace::Song { at, rate } => (&self.song, at, rate),
            RawPlace::Cell { at, rate } => (&self.cell, at, rate),
            RawPlace::Unknown | RawPlace::Carried { .. } => return None,
        };
        Some(tempo.seconds_between(at, at + beats) * rate)
    }
}

/// 同じ take か。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TakeId {
    key: TakeKey,
    reversed: bool,
    /// 移調 / 再生速度 (値のビット)。
    speed: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TakeKey {
    Audio { take: u32, source: super::AudioSourceId },
    /// 映像の片は take の id を持たない。同じ素材を同じ時刻から読む片が、同じ take。
    Video { source: super::VideoSourceId, from: u64 },
}

impl RawPlace {
    pub(super) fn at(is_cell: bool, at: f64, rate: f64) -> Self {
        if is_cell { Self::Cell { at, rate } } else { Self::Song { at, rate } }
    }

    /// そこから `beats` 拍後。
    fn moved(self, beats: f64) -> Self {
        match self {
            Self::Song { at, rate } => Self::Song { at: at + beats, rate },
            Self::Cell { at, rate } => Self::Cell { at: at + beats, rate },
            other => other,
        }
    }
}

/// クリップに見えている、元の速さで読む片 1 つ。拍は並びの拍 (アレンジは曲の拍、セルは content の拍)。
#[derive(Clone, Copy)]
struct Piece {
    /// 並びの中の何番目のクリップか。
    clip: usize,
    event: u32,
    take: TakeId,
    start: f64,
    end: f64,
    /// take の頭。
    take_start: f64,
    /// 見えている頭の content の拍。
    head: f64,
    /// take の頭で読む素材の位置。
    natural: f64,
    /// 1 秒に進む frame (逆再生は負)。
    speed: f64,
    /// [`Reading::tolerance`]。
    tolerance: f64,
    anchor: Option<RawHead>,
}

impl Piece {
    fn of(i: usize, clip: &Clip, is_cell: bool, e: &Reading) -> Option<Self> {
        let (start, end) = (e.start, e.end());
        let window = clip.content_window();
        if !e.real || !spans_overlap((start, end), window) {
            return None;
        }
        let origin = clip.measured_from(is_cell);
        let head = start.max(window.0);
        Some(Self {
            clip: i,
            event: e.id,
            take: e.take,
            start: origin + head,
            end: origin + end.min(window.1),
            take_start: origin + e.take_start,
            head,
            natural: e.natural,
            speed: e.speed?,
            tolerance: e.tolerance,
            anchor: clip.raw_head(e.id).copied(),
        })
    }

    /// 同じ take の、同じ並べ方の片か。
    fn same_line(&self, next: &Self) -> bool {
        self.take == next.take && (self.take_start - next.take_start).abs() < TOUCH_BEATS
    }

    fn is_audio(&self) -> bool {
        matches!(self.take.key, TakeKey::Audio { .. })
    }

    fn touches(&self, next: &Self) -> bool {
        (self.end - next.start).abs() < TOUCH_BEATS
    }

    /// 自分の錨だけで決まる、見えている頭の素材。頭が縮んだ分は、測った時の場所とテンポで進める。
    fn measured(&self, now: &TempoMap<'_>, was: &RawTempos) -> Option<f64> {
        let h = self.anchor?;
        let beats = self.head - h.beat;
        if same_beat(self.head, h.beat) {
            return Some(h.frame);
        }
        let there = if beats > 0.0 { was.advance(h.place, beats) } else { None };
        let moved = there.map_or_else(|| now.seconds_between(self.start - beats, self.start) * self.speed, |f| f * self.speed.signum());
        Some(h.frame + moved)
    }

    /// 前に合わせた時、自分を読み進めた所が `next` の頭だったか。
    fn led_into(&self, next: &Self, was: &RawTempos) -> bool {
        let (Some(a), Some(b)) = (self.anchor, next.anchor) else { return false };
        if let (RawPlace::Carried { .. }, RawPlace::Carried { follows }) = (a.place, b.place) {
            return follows;
        }
        was.between(a.place, b.place).is_some_and(|f| (a.frame + f * self.speed.signum() - b.frame).abs() <= self.tolerance)
    }

    fn placed(&self, frame: f64, is_cell: bool) -> RawHead {
        let rate = self.speed.abs();
        // 同じ所を指しているなら、拍は丸め直さない。
        let beat = self.anchor.map(|h| h.beat).filter(|b| same_beat(*b, self.head)).unwrap_or(self.head);
        RawHead { event: self.event, beat, frame, place: RawPlace::at(is_cell, self.start, rate) }
    }
}

/// 錨の無い片 `pieces[0]` の見えている頭の素材を、同じクリップのすぐ後ろの片の錨から戻して求める。
fn led_by_next(pieces: &[Piece], now: &TempoMap<'_>, was: &RawTempos) -> Option<f64> {
    let (p, after) = pieces.split_first()?;
    let next = after.iter().take_while(|n| n.start < p.end + TOUCH_BEATS).find(|n| n.clip == p.clip && p.touches(n) && p.same_line(n))?;
    Some(next.measured(now, was)? - now.seconds_between(p.start, next.start) * p.speed)
}

/// 続きの並び: 錨のある片 1 つから、全部の片の位置が決まる。
struct Line {
    /// (並びの拍, 素材の位置)。まだ錨のある片が無ければ `None`。
    at: Option<(f64, f64)>,
}

/// `pieces` (`start` の昇順) の、見えている頭の素材と、同じ並びの前の片が居れば `true`。
///
/// 旧い規則 (`beat_counted`、v59 まで) なら、錨の無い音声の並びの頭は「take の頭からの拍 × そこでの 1 拍の秒数」(映像は前から、take の頭
/// から流れた時間)。
fn resolve(pieces: &[Piece], now: &TempoMap<'_>, was: &RawTempos, beat_counted: Option<&dyn Fn(f64) -> f64>) -> Vec<(f64, bool)> {
    let mut lines: Vec<Line> = Vec::new();
    let mut line_of: Vec<(usize, bool)> = Vec::with_capacity(pieces.len());
    let mut last: HashMap<TakeId, usize> = HashMap::new();
    let along = |(beat, frame): (f64, f64), p: &Piece| frame + now.seconds_between(beat, p.start) * p.speed;
    for (i, p) in pieces.iter().enumerate() {
        let own = p.measured(now, was);
        let prev = last.get(&p.take).copied().filter(|&q| pieces[q].same_line(p)).filter(|&q| {
            let (q, line) = (&pieces[q], lines[line_of[q].0].at);
            // 今の編集で現れた片 (割った後ろの片など) は、いつも同じ take の続き。間が空いていても、同じクリップの中なら同じ並び。
            if (p.anchor.is_none() || line.is_none()) && q.clip == p.clip {
                return true;
            }
            // 隣のクリップの続きになるのは、自分のクリップの中に頼れる片が無いときだけ (左の端を伸ばして現れた片は、すぐ後ろの片から
            // 戻る)。
            let own = own.or_else(|| led_by_next(&pieces[i..], now, was));
            if (own.is_none() || line.is_none()) && q.touches(p) {
                return true;
            }
            let agrees = || line.zip(own).is_some_and(|(line, own)| (along(line, p) - own).abs() <= p.tolerance);
            q.touches(p) && (q.led_into(p, was) || agrees())
        });
        let line = prev.map_or(lines.len(), |q| line_of[q].0);
        if line == lines.len() {
            lines.push(Line { at: None });
        }
        if lines[line].at.is_none() {
            lines[line].at = own.map(|frame| (p.start, frame));
        }
        line_of.push((line, prev.is_some()));
        last.insert(p.take, i);
    }
    // 錨のある片が 1 つも無い並びは、先頭の片の take の頭から。
    let mut out = Vec::with_capacity(pieces.len());
    for (p, &(line, follows)) in pieces.iter().zip(&line_of) {
        let at = *lines[line].at.get_or_insert_with(|| match beat_counted.filter(|_| p.is_audio()) {
            Some(secs_per_beat) => (p.start, p.natural + (p.start - p.take_start) * secs_per_beat(p.start) * p.speed),
            None => (p.take_start, p.natural),
        });
        out.push((if at.0 == p.start { at.1 } else { along(at, p) }, follows));
    }
    out
}

/// 前に錨を合わせた時のテンポ ([`Song::settle_raw_heads`])。
#[derive(Debug, Default)]
pub struct RawHeadsWatch(Option<(u64, RawTempos)>);

impl RawHeadsWatch {
    /// 曲を丸ごと差し替えた (Undo・履歴の移動): 錨はその曲のテンポで合わせてある。
    pub fn observe(&mut self, song: &Song) {
        if song.contents_read_in_real_time().is_empty() {
            self.0 = None;
            return;
        }
        let print = song.tempo_fingerprint();
        if self.0.as_ref().is_none_or(|(p, _)| *p != print) {
            self.0 = Some((print, RawTempos::of(song)));
        }
    }
}

impl Song {
    /// 元の速さで読む音声と映像の event 全部の錨を、見えている頭に合わせる (module doc)。変わったら `true`。編集のたびに呼ぶ。
    /// `watch` = 前に合わせた時のテンポ。
    pub fn settle_raw_heads(&mut self, watch: &mut RawHeadsWatch) -> bool {
        let raw = self.contents_read_in_real_time();
        let clips = || self.tracks.iter().flat_map(super::Track::all_clips);
        if raw.is_empty() && clips().all(|c| c.raw_heads.is_empty()) {
            watch.0 = None;
            return false;
        }
        let print = self.tempo_fingerprint();
        let (was, now) = match watch.0.take() {
            Some((p, tempos)) if p == print => (None, tempos),
            Some((_, was)) => (Some(was), RawTempos::of(self)),
            None => (None, RawTempos::of(self)),
        };
        let changed = self.settle(&raw, &now, was.as_ref().unwrap_or(&now), None).0;
        watch.0 = Some((print, now));
        changed
    }

    /// v59 までのファイル: 見えている頭の素材を、旧い規則「隠れた拍 × そこでのテンポ」で求めて錨にする (開いただけでは、鳴り出す
    /// 素材が変わらない)。続いている片は、先頭だけをこれで決めて継ぎ目を飛ばさない。返り値は、頭の隠れた続きの数。
    pub fn adopt_beat_counted_raw_heads(&mut self) -> usize {
        let raw = self.contents_read_in_real_time();
        let tempos = RawTempos::of(self);
        let lane = crate::automation::song_tempo_lane(self);
        let curves = lane.into_iter().flat_map(|l| &l.clips).filter_map(|c| Some((c.content_id, self.clip_contents.get(&c.content_id)?.clone()))).collect();
        // テンポだけの写し (合わせる間、曲は書き換わる)。
        let song = Self { bpm: self.bpm, song_lanes: self.song_lanes.clone(), clip_contents: curves, ..Self::default() };
        let curve = crate::automation::SongTempoCurve::of(&song);
        self.settle(&raw, &tempos, &tempos, Some(&|beat| 60.0 / f64::from(curve.at(beat).max(1.0)))).1
    }

    /// 元の速さで読む event を持つ中身。
    fn contents_read_in_real_time(&self) -> HashSet<ContentId> {
        let raw = |c: &ClipContent| match c {
            ClipContent::Audio(a) => a.events.iter().any(AudioEvent::reads_in_real_time),
            ClipContent::Video(v) => !v.events.is_empty(),
            ClipContent::Midi(_) | ClipContent::Image(_) | ClipContent::Text(_) | ClipContent::Automation(_) => false,
        };
        self.clip_contents.iter().filter(|(_, c)| raw(c)).map(|(&id, _)| id).collect()
    }

    /// [`Self::settle_raw_heads`] の本体。返り値は (変わったか, 頭の隠れた続きの数)。
    fn settle(
        &mut self,
        raw: &HashSet<ContentId>,
        now: &RawTempos,
        was: &RawTempos,
        beat_counted: Option<&dyn Fn(f64) -> f64>,
    ) -> (bool, usize) {
        let (mut changed, mut hidden) = (false, 0);
        let Self { tracks, clip_contents, media, .. } = self;
        let events: HashMap<ContentId, Events> =
            clip_contents.iter().filter(|(id, _)| raw.contains(id)).filter_map(|(&id, c)| Some((id, Events::of(c, media)?))).collect();
        let mut settle = |clips: &mut [&mut Clip], is_cell: bool| {
            clips.iter_mut().filter(|c| !raw.contains(&c.content_id) && !c.raw_heads.is_empty()).for_each(|c| {
                c.raw_heads = Vec::new();
                changed = true;
            });
            let mut pieces: Vec<Piece> = Vec::new();
            for (i, clip) in clips.iter_mut().enumerate() {
                let Some(events) = events.get(&clip.content_id) else { continue };
                clip.sanitize_raw_heads();
                clip.rehome_raw_heads(events);
                clip.recall_raw_heads(events, was, is_cell);
                pieces.extend(events.pieces(i, clip, is_cell));
            }
            pieces.sort_by(|a, b| a.start.total_cmp(&b.start));
            // セルは曲のどこで鳴るか決まらないので、旧い規則も、測るテンポで数えたのと同じ。
            let frames = resolve(&pieces, now.for_clip(is_cell), was, beat_counted.filter(|_| !is_cell));
            hidden += pieces.iter().zip(&frames).filter(|(p, (_, follows))| !follows && p.is_audio() && p.start - p.take_start > BEAT_EPS).count();
            let mut heads: Vec<Vec<RawHead>> = vec![Vec::new(); clips.len()];
            for (p, &(frame, _)) in pieces.iter().zip(&frames) {
                heads[p.clip].push(p.placed(frame, is_cell));
            }
            for (clip, mut heads) in clips.iter_mut().zip(heads) {
                let Some(events) = events.get(&clip.content_id) else { continue };
                heads.sort_by_key(|h| h.event);
                heads.extend(clip.hidden_raw_heads(events, &heads, was, is_cell));
                heads.sort_by_key(|h| h.event);
                heads.dedup_by_key(|h| h.event);
                let same = |a: &RawHead, b: &RawHead| (a.event, a.beat, a.frame) == (b.event, b.beat, b.frame);
                changed |= clip.raw_heads.len() != heads.len() || !clip.raw_heads.iter().zip(&heads).all(|(a, b)| same(a, b));
                clip.raw_heads = heads;
            }
        };
        for track in tracks {
            let mut clips: Vec<&mut Clip> = track.clips.iter_mut().collect();
            settle(&mut clips, false);
            for cell in &mut track.session_clips {
                settle(&mut [&mut cell.clip], true);
            }
        }
        (changed, hidden)
    }

    /// 中身を切った後で、切ったクリップの新しい片に錨を付ける (同じ編集の中で片を動かしても、切り口の素材が正しい)。
    pub(super) fn head_cut_pieces(&mut self, keys: &[ClipKey]) {
        let raw = self.contents_read_in_real_time();
        let cut: Vec<ClipKey> = keys.iter().copied().filter(|&k| self.clip_by_key(k).is_some_and(|c| raw.contains(&c.content_id))).collect();
        if cut.is_empty() {
            return;
        }
        let tempos = RawTempos::of(self);
        for key in cut {
            let is_cell = self.is_session_clip(key);
            let Some(mut clip) = self.clip_by_key(key).cloned() else { continue };
            let Some(events) = self.clip_contents.get(&clip.content_id).and_then(|c| Events::of(c, &self.media)) else { continue };
            clip.rehome_raw_heads(&events);
            let mut pieces = events.pieces(0, &clip, is_cell);
            pieces.sort_by(|a, b| a.start.total_cmp(&b.start));
            let mut last: HashMap<TakeId, (Piece, RawHead)> = HashMap::new();
            for p in pieces {
                let head = p.anchor.or_else(|| {
                    let (_, h) = last.get(&p.take).filter(|(q, _)| q.same_line(&p))?;
                    let beats = p.head - h.beat;
                    let frame = h.frame + tempos.advance(h.place, beats)? * p.speed.signum();
                    Some(RawHead { event: p.event, beat: p.head, frame, place: h.place.moved(beats) })
                });
                if let Some(head) = head {
                    clip.put_raw_head(head);
                    last.insert(p.take, (p, head));
                }
            }
            if let Some(live) = self.clip_by_key_mut(key) {
                live.raw_heads = clip.raw_heads;
            }
        }
    }

    /// 窓を割る前のクリップ `whole` から、片に持たせる錨を取り出す。返り値に片の content の窓を渡すと、その片の錨。
    ///
    /// 全部が 1 つの take の並びなら、片は自分の窓の錨だけでよい (隠れた event は、見えている片から決まる)。そうでなければ全部を写す。
    pub(super) fn split_raw_heads(&self, whole: &mut Clip) -> impl Fn((f64, f64)) -> Vec<RawHead> + use<> {
        let mut heads = std::mem::take(&mut whole.raw_heads);
        let events = self.clip_contents.get(&whole.content_id).and_then(|c| Events::of(c, &self.media));
        let one_line = events.is_some_and(|events| {
            let mut on = heads.iter().filter_map(|h| events.by_id(h.event));
            on.next().is_some_and(|first| on.all(|e| on_same_line(first, e)))
        });
        if one_line {
            heads.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        }
        move |(start, end)| {
            if !one_line {
                return heads.clone();
            }
            let at = |beat: f64| heads.partition_point(|h| h.beat < beat - TOUCH_BEATS);
            let mut own = heads[at(start)..at(end).max(at(start))].to_vec();
            own.sort_by_key(|h| h.event);
            own
        }
    }

    /// 中身 `content` の event `events` (id) の錨を、それを見る全クリップから外す (take を詰め直して、見えている頭が take の頭に
    /// なった)。
    pub(super) fn forget_raw_heads(&mut self, content: ContentId, events: &[u32]) {
        let clips = self.tracks.iter_mut().flat_map(super::Track::all_clips_mut);
        for clip in clips.filter(|c| c.content_id == content && !c.raw_heads.is_empty()) {
            clip.raw_heads.retain(|h| !events.contains(&h.event));
        }
    }

    /// 中身 `content` を見る全クリップで、錨の無い event にも、いまの並びから決まる錨を書く (take の頭から読むのと違うものだけ)。
    /// 隣の片の続きだった event は錨を持たないので、続きが切れる編集の前に呼ぶ。
    pub(super) fn spell_out_raw_heads(&mut self, content: ContentId, tempos: &RawTempos) {
        let Self { tracks, clip_contents, media, .. } = self;
        let Some(events) = clip_contents.get(&content).and_then(|c| Events::of(c, media)) else { return };
        for (clip, is_cell) in viewers(tracks, content) {
            let tempo = tempos.for_clip(is_cell);
            let origin = clip.measured_from(is_cell);
            let natural = |e: &Reading, beat: f64, speed: f64| e.natural + tempo.seconds_between(origin + e.take_start, origin + beat) * speed;
            let is_natural = |e: &Reading, h: &RawHead| e.speed.is_none_or(|speed| (natural(e, h.beat, speed) - h.frame).abs() < e.tolerance);
            if clip.raw_heads.iter().all(|h| events.by_id(h.event).is_none_or(|e| is_natural(e, h))) {
                continue;
            }
            let bare = events.events.iter().filter(|e| e.real && clip.raw_head(e.id).is_none());
            let recall = |e: &Reading| clip.recalled(e, e.start, &events, tempos, is_cell).filter(|h| !is_natural(e, h));
            let heads: Vec<RawHead> = bare.filter_map(recall).collect();
            heads.into_iter().for_each(|h| clip.put_raw_head(h));
        }
    }

    /// 元の速さで読む take `before` を、見えている頭が自分の take の頭の `after` に替える前に、中身 `content` を見る全クリップの錨を
    /// 整える。返り値は、新しい take の頭が読む素材の位置。`pieces` = take の片 (id と開始拍)。
    ///
    /// 同じ中身でも、テンポの違う所に居るクリップは違う素材を鳴らしている。頭はその中のいちばん手前にして (どのクリップも、読む所が
    /// source 窓の外へ出ない)、そこから鳴っていないクリップには錨を書く。先に [`Self::spell_out_raw_heads`]。
    pub(super) fn own_raw_heads(
        &mut self,
        content: ContentId,
        (before, after): (&AudioEvent, &AudioEvent),
        pieces: &[(u32, f64)],
        tempos: &RawTempos,
        sample_rate: u32,
    ) -> f64 {
        if before.take_head_beats <= 0.0 {
            return before.frame_at(0.0);
        }
        let head = before.take_head_beats;
        let sounding = |clip: &Clip, is_cell: bool| {
            let take = clip.measured_from(is_cell) + before.take_start_in_clip_beats();
            let rate = before.raw_rate(sample_rate);
            let advance = |a: f64, b: f64| tempos.for_clip(is_cell).seconds_between(take + a, take + b) * rate;
            clip.raw_start(before, &advance) + advance(0.0, head)
        };
        let viewers: Vec<(&mut Clip, bool)> = viewers(&mut self.tracks, content).collect();
        let sounds: Vec<f64> = viewers.iter().map(|(clip, is_cell)| sounding(clip, *is_cell)).collect();
        #[allow(clippy::cast_precision_loss)]
        let first = sounds.iter().copied().fold(f64::INFINITY, f64::min).clamp(0.0, before.source_window_frames() as f64).round();
        for ((clip, is_cell), pos) in viewers.into_iter().zip(sounds) {
            if (pos - first).abs() < JOIN_TOLERANCE {
                continue;
            }
            let (tempo, origin) = (tempos.for_clip(is_cell), clip.measured_from(is_cell));
            let (from, rate) = (origin + before.event_start_in_clip_beats, after.raw_rate(sample_rate));
            for &(event, beat) in pieces.iter().filter(|(event, _)| clip.raw_head(*event).is_none()).collect::<Vec<_>>() {
                let frame = before.frame_at(pos + tempo.seconds_between(from, origin + beat) * rate);
                clip.put_raw_head(RawHead { event, beat, frame, place: RawPlace::at(is_cell, origin + beat, rate) });
            }
        }
        before.frame_at(first)
    }

    /// 中身 `content` の event `events` (id) の拍を `to` で動かしたのに、錨も合わせる。
    pub fn map_raw_heads(&mut self, content: ContentId, events: &[u32], to: impl Fn(f64) -> f64) {
        for clip in self.tracks.iter_mut().flat_map(super::Track::all_clips_mut).filter(|c| c.content_id == content) {
            for h in clip.raw_heads.iter_mut().filter(|h| events.contains(&h.event)) {
                h.beat = to(h.beat);
            }
        }
    }

    /// 中身 `content` を見る全クリップへ、運んできた錨を足す (オーディオエディタの貼り付け・複製)。
    pub fn put_carried_heads(&mut self, content: ContentId, heads: &[RawHead]) {
        for clip in self.tracks.iter_mut().flat_map(super::Track::all_clips_mut).filter(|c| c.content_id == content) {
            heads.iter().for_each(|h| clip.put_raw_head(*h));
        }
    }

    /// クリップの写しの錨を、時間も曲も離れた所へ運べる形にする道具 (続けて何個でも)。
    #[must_use]
    pub fn raw_head_carrier(&self) -> RawHeadCarrier<'_> {
        RawHeadCarrier { song: self, tempos: None, events: HashMap::new(), ends: HashMap::new() }
    }

    fn events_of(&self, clips: &[&Clip]) -> HashMap<ContentId, Events> {
        let ids: HashSet<ContentId> = clips.iter().map(|c| c.content_id).collect();
        ids.into_iter().filter_map(|id| Some((id, Events::of(self.clip_contents.get(&id)?, &self.media)?))).collect()
    }

    fn pieces_of(&self, clips: &[&Clip], events: &HashMap<ContentId, Events>, is_cell: bool) -> Vec<Piece> {
        let of = |(i, clip): (usize, &&Clip)| Some(events.get(&clip.content_id)?.pieces(i, clip, is_cell));
        let mut pieces: Vec<Piece> = clips.iter().enumerate().filter_map(of).flatten().collect();
        pieces.sort_by(|a, b| a.start.total_cmp(&b.start));
        pieces
    }

    /// 並び `clips` (トラックのアレンジのクリップ全部か、セル 1 つ) に見えている、元の速さで読む片の、読む素材が 1 本につながった並び
    /// の印。同じ take で拍がつながっていても、印が違えば素材は続いていない。
    ///
    /// 移調や向きの違う隣の片とは、印では分けない (隣の片の編集で、鳴っている片の印が変わらないように。再生側が片と読む速さで分ける)。
    ///
    /// 0 は take の頭から曲のテンポで読むのと同じ並び。テンポの動く曲のセルは、どこで鳴るかで読む素材が決まるので、いつも自分の印を
    /// 持つ。
    #[must_use]
    pub fn raw_runs(&self, clips: &[&Clip], is_cell: bool, tempos: &RawTempos) -> RawRuns {
        let mut runs = RawRuns::default();
        if clips.iter().all(|c| c.raw_heads.is_empty()) {
            return runs;
        }
        let pieces = self.pieces_of(clips, &self.events_of(clips), is_cell);
        let tempo = tempos.for_clip(is_cell);
        let roams = is_cell && tempos.varies;
        let mut last: HashMap<TakeId, (Piece, u32)> = HashMap::new();
        for p in pieces {
            let id = clips[p.clip].id;
            let frame = p.anchor.map_or(p.natural + tempo.seconds_between(p.take_start, p.start) * p.speed, |h| h.frame);
            let read = |from: f64, start: f64| (from + tempo.seconds_between(start, p.start) * p.speed - frame).abs() <= p.tolerance;
            let own = || {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                PieceId { clip: id, event: p.event }.hash(&mut h);
                #[allow(clippy::cast_possible_truncation)]
                let mark = h.finish() as u32;
                mark.max(1)
            };
            let before = last.get(&p.take).filter(|(q, _)| q.touches(&p) && q.same_line(&p));
            let run = match before {
                Some((q, run)) if q.anchor.is_none_or(|h| read(h.frame, q.start)) => *run,
                _ if !roams && read(p.natural, p.take_start) => 0,
                _ => own(),
            };
            if run != 0 {
                runs.0.insert(PieceId { clip: id, event: p.event }, run);
            }
            last.insert(p.take, (p, run));
        }
        runs
    }

    /// テンポを決めるもの全部の指紋。
    fn tempo_fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.bpm.to_bits().hash(&mut h);
        let lane = crate::automation::song_tempo_lane(self);
        // クリップの外は、レーンの既定値で鳴る。
        lane.map(|lane| lane.default_value.to_bits()).hash(&mut h);
        for clip in lane.into_iter().flat_map(|lane| &lane.clips) {
            for v in [clip.start_beat, clip.length_beats, clip.content_offset_beats] {
                v.to_bits().hash(&mut h);
            }
            if let Some(ClipContent::Automation(a)) = self.clip_contents.get(&clip.content_id) {
                for p in &a.points {
                    (p.time_beat.to_bits(), p.value.to_bits()).hash(&mut h);
                    format!("{:?}", p.curve).hash(&mut h);
                }
            }
        }
        h.finish()
    }
}

impl Clip {
    /// 保存・貼り付けの値として使えない錨を捨て、event の順にする。
    pub(super) fn sanitize_raw_heads(&mut self) {
        self.raw_heads.retain(|h| h.beat.is_finite() && h.frame.is_finite());
        if !self.raw_heads.is_sorted_by(|a, b| a.event < b.event) {
            self.raw_heads.sort_by_key(|h| h.event);
            self.raw_heads.dedup_by_key(|h| h.event);
        }
    }

    /// 窓に隠れた event の錨のうち、窓を戻したときに要るもの。見えている片の続きだった event と、take の頭から読む event は、錨が
    /// 無くても決まる。見えている片と同じ並べ方でも、素材が続いていなかった event のは残す。
    ///
    /// `shown` は、見えている片に付けた錨 (event の昇順)。`was` は前に合わせた時のテンポ。
    fn hidden_raw_heads(&self, events: &Events, shown: &[RawHead], was: &RawTempos, is_cell: bool) -> Vec<RawHead> {
        let is_shown = |h: &RawHead| shown.binary_search_by_key(&h.event, |s| s.event).is_ok();
        if self.raw_heads.iter().all(is_shown) {
            return Vec::new();
        }
        // 見えている片を、take ごとに拍の順で。錨は、隠れた event と同じ時に測った物 (今の編集で現れた片は、付けたばかりの物)。
        let mut lines: HashMap<TakeId, Vec<(&Reading, RawHead)>> = HashMap::new();
        for h in shown {
            let Some(e) = events.by_id(h.event) else { continue };
            lines.entry(e.take).or_default().push((e, self.raw_head(h.event).copied().unwrap_or(*h)));
        }
        lines.values_mut().for_each(|line| line.sort_by(|a, b| a.1.beat.total_cmp(&b.1.beat)));
        let here = |beat: f64| if is_cell { beat } else { self.content_to_song_beat(beat) };
        // 頭の順に並ぶ錨 `a` を読み進めた所が `b` か。測った場所を覚えていなければ、いまの場所で見る。
        let reads_on = |e: &Reading, a: &RawHead, b: &RawHead| {
            let read = was.between(a.place, b.place).or_else(|| {
                Some(was.for_clip(is_cell).seconds_between(here(a.beat), here(b.beat)) * e.speed?.abs())
            });
            read.is_some_and(|f| (a.frame + f * e.direction() - b.frame).abs() <= e.tolerance)
        };
        let needed = |h: &&RawHead| {
            let Some(e) = events.by_id(h.event).filter(|e| e.real && !is_shown(h)) else { return false };
            let line = lines.get(&e.take).map_or(&[][..], Vec::as_slice);
            let at = line.partition_point(|(_, s)| s.beat <= h.beat);
            let near = line[..at].iter().rev().chain(&line[at..]).find(|(m, _)| on_same_line(m, e));
            match near {
                Some((_, s)) if s.beat <= h.beat => !reads_on(e, s, h),
                Some((_, s)) => !reads_on(e, h, s),
                None => !same_beat(h.beat, e.take_start) || (h.frame - e.natural).abs() >= 1.0,
            }
        };
        let moved = |h: &RawHead| {
            let place = match h.place {
                RawPlace::Song { rate, .. } | RawPlace::Cell { rate, .. } if is_cell => RawPlace::Cell { at: h.beat, rate },
                RawPlace::Song { rate, .. } | RawPlace::Cell { rate, .. } => RawPlace::Song { at: here(h.beat), rate },
                RawPlace::Unknown | RawPlace::Carried { .. } => RawPlace::Unknown,
            };
            RawHead { place, ..*h }
        };
        self.raw_heads.iter().filter(needed).map(moved).collect()
    }

    /// 中身を `factor` 倍に伸ばしたのに、錨の拍も合わせる。
    pub fn stretch_raw_heads(&mut self, factor: f64) {
        self.raw_heads.iter_mut().for_each(|h| h.beat *= factor);
    }

    /// 写した時の中身 `copied` に合わせてある錨を、いまの中身 `now` に合わせる (同じ曲へ貼ると、写した後に編集された中身を共有する)。
    ///
    /// 錨は素材の絶対位置なので、移調されていてもそのまま使える (移調は片の頭を自分の take の頭にするので、頭の素材は変わっていない)。
    /// 動かした event のは一緒にずらす。どれだけずれたか決まらない event と、読み方の替わった event のは捨てる (いまの中身の、take の
    /// 頭から読む)。
    ///
    /// 別の曲へ貼ると素材の id も替わっているので、`media` (写した時の id → いまの id) を通して比べる。
    pub fn fit_raw_heads(&mut self, copied: &ClipContent, now: &ClipContent, media: &MediaRemap) {
        let of = |content| Events::of(content, &MediaPools::default());
        let (Some(copied), Some(now)) = (of(copied), of(now)) else { return };
        self.raw_heads.retain_mut(|h| {
            let (Some(was), Some(e)) = (copied.by_id(h.event), now.by_id(h.event)) else { return false };
            let source = |e: &Reading| match e.take.key {
                TakeKey::Audio { source, .. } | TakeKey::Video { source, .. } => source,
            };
            let imported = match was.take.key {
                TakeKey::Audio { source, .. } => media.audio.get(&source),
                TakeKey::Video { source, .. } => media.video.get(&source),
            };
            let was_reads = (was.real, imported.copied().unwrap_or(source(was)), was.take.reversed);
            let same_take = (was.natural - e.natural).abs() < 1.0;
            let by = if same_take {
                e.take_start - was.take_start
            } else {
                e.start - was.start
            };
            if was_reads != (e.real, source(e), e.take.reversed) || (!same_take && by.abs() > TOUCH_BEATS) {
                return false;
            }
            h.beat += by;
            true
        });
    }
}

/// クリップの窓に見えている event 1 つ (どちらも安定 id)。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct PieceId {
    clip: u32,
    event: u32,
}

/// [`Song::raw_runs`]。
#[derive(Default, Debug)]
pub struct RawRuns(HashMap<PieceId, u32>);

impl RawRuns {
    #[must_use]
    pub fn of(&self, clip: &Clip, event: &AudioEvent) -> u32 {
        self.0.get(&PieceId { clip: clip.id, event: event.id }).copied().unwrap_or(0)
    }
}

/// [`Song::raw_head_carrier`]。
pub struct RawHeadCarrier<'a> {
    song: &'a Song,
    tempos: Option<RawTempos>,
    events: HashMap<ContentId, Events>,
    /// トラックごとの、アレンジのクリップの終わり (曲の拍の昇順) と番号。
    ends: HashMap<u32, Vec<(f64, usize)>>,
}

impl RawHeadCarrier<'_> {
    /// クリップ `key` の写し `copy` (窓を詰めてあってよい) の錨を、[`RawPlace::Carried`] にする。
    pub fn carry(&mut self, key: ClipKey, copy: &mut Clip) {
        if copy.raw_heads.is_empty() {
            return;
        }
        let song = self.song;
        let Some(track) = song.track_by_id(key.track_id) else { return };
        let is_cell = song.is_session_clip(key);
        // 前の片は、同じトラックのすぐ左のクリップに居ることもある。
        let ends = self.ends.entry(key.track_id).or_insert_with(|| {
            let mut ends: Vec<(f64, usize)> = track.clips.iter().enumerate().map(|(i, c)| (c.song_window().1, i)).collect();
            ends.sort_by(|a, b| a.0.total_cmp(&b.0));
            ends
        });
        let from = ends.partition_point(|(end, _)| *end <= copy.start_beat - TOUCH_BEATS);
        let near = ends[from..].iter().take_while(|(end, _)| !is_cell && *end < copy.start_beat + TOUCH_BEATS).map(|&(_, i)| &track.clips[i]);
        let clips: Vec<&Clip> = near.filter(|c| c.id != key.clip_id).chain([&*copy]).collect();
        copy.raw_heads = self.heads(&clips, is_cell).pop().unwrap_or_default();
    }

    /// トラックの写し `copy` のクリップとセル全部を [`Self::carry`]。
    pub fn carry_track(&mut self, copy: &mut super::Track) {
        if copy.all_clips().all(|c| c.raw_heads.is_empty()) {
            return;
        }
        let heads = self.heads(&copy.clips.iter().collect::<Vec<_>>(), false);
        copy.clips.iter_mut().zip(heads).for_each(|(c, heads)| c.raw_heads = heads);
        for cell in &mut copy.session_clips {
            cell.clip.raw_heads = self.heads(&[&cell.clip], true).pop().unwrap_or_default();
        }
    }

    /// 並び `clips` の、運べる形の錨 (クリップごと)。
    fn heads(&mut self, clips: &[&Clip], is_cell: bool) -> Vec<Vec<RawHead>> {
        let song = self.song;
        for clip in clips {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.events.entry(clip.content_id)
                && let Some(events) = song.clip_contents.get(&clip.content_id).and_then(|c| Events::of(c, &song.media))
            {
                slot.insert(events);
            }
        }
        let tempos = &*self.tempos.get_or_insert_with(|| RawTempos::of(song));
        let pieces = song.pieces_of(clips, &self.events, is_cell);
        let frames = resolve(&pieces, tempos.for_clip(is_cell), tempos, None);
        let mut heads: Vec<Vec<RawHead>> = vec![Vec::new(); clips.len()];
        for (p, (frame, follows)) in pieces.iter().zip(frames) {
            heads[p.clip].push(RawHead { event: p.event, beat: p.head, frame, place: RawPlace::Carried { follows } });
        }
        for (clip, heads) in clips.iter().zip(&mut heads) {
            heads.sort_by_key(|h| h.event);
            let Some(events) = self.events.get(&clip.content_id) else { continue };
            let hidden = clip.hidden_raw_heads(events, heads, tempos, is_cell);
            heads.extend(hidden.into_iter().map(|h| RawHead { place: RawPlace::Unknown, ..h }));
            heads.sort_by_key(|h| h.event);
        }
        heads
    }
}
