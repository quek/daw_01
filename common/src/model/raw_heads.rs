//! **元の速さで読む音声の event ([`AudioEvent::reads_in_real_time`]) が、見えている頭で読む素材の位置** (錨、[`RawHead`])。
//!
//! 元の速さの音は拍ではなく流れた時間で進むので、「見えている頭が take の頭から何拍後か」だけでは、頭の素材が決まらない:
//! テンポの違う所へ動かす・セルにする・ほかの場所のテンポを変えると、同じ拍が別の素材になる。なのでクリップが、見えている event
//! ごとに content の拍 1 つと素材の位置を結ぶ錨を持つ (中身を共有するクリップでも別々)。
//!
//! - **読み方は 1 つ**: 錨の素材から、先も手前も、曲のその場所で流れる時間で進む ([`Clip::raw_anchor`])。再生・波形・コードの記録・
//!   詰め直しが同じこれを使う。
//! - **続きは 1 本**: 同じ take の隣り合う片は、先頭の片だけが錨で決まり、後ろはそこから流れた時間で決まる ([`Song::settle_raw_heads`])。
//!   だから割ってからテンポを変えても継ぎ目は飛ばない。続きかどうかは**覚えない**: 前に合わせた時の場所とテンポ ([`RawPlace`]) で、前の片を
//!   読み進めた所が後ろの片の頭だったか、を毎回見る。離れた片はそのとき鳴っていた位置が、そのまま自分の錨になる。
//! - 窓を動かす編集 (分割・trim・上書き・貼り付けなど) は、テンポを知らずに窓だけを動かせる。頭が縮んだ分は、測った時の場所とテンポで進める。

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use super::{AudioContent, AudioEvent, BEAT_EPS, Clip, ClipContent, ClipKey, ContentId, RawHead, RawPlace, Song, StretchMode, same_beat, spans_overlap};
use crate::audio_render::TempoMap;

/// 前の片の続きとみなすずれ (素材の frame)。
const JOIN_TOLERANCE: f64 = 1.0;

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
    fn frame_at(&self, pos: f64) -> f64 {
        if self.reversed { self.source_end_frames as f64 - pos } else { self.source_start_frames as f64 + pos }
    }

    /// [`Self::frame_at`] の逆。
    #[allow(clippy::cast_precision_loss)]
    fn pos_of(&self, frame: f64) -> f64 {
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

    /// event `e` が take の頭 (0 拍) で読む素材の位置 ([`raw_start`])。
    #[must_use]
    pub fn raw_start(&self, e: &AudioEvent, advance: &dyn Fn(f64, f64) -> f64) -> f64 {
        raw_start(self.raw_anchor(e), advance)
    }

    fn raw_head(&self, event: u32) -> Option<&RawHead> {
        self.raw_heads.binary_search_by_key(&event, |h| h.event).ok().map(|i| &self.raw_heads[i])
    }

    /// 錨を足す (その event に既にあれば置き換える)。
    fn put_raw_head(&mut self, head: RawHead) {
        match self.raw_heads.binary_search_by_key(&head.event, |h| h.event) {
            Ok(i) => self.raw_heads[i] = head,
            Err(i) => self.raw_heads.insert(i, head),
        }
    }

    /// 錨の居る event が割れて別の片になっていれば、そちらへ付け替える。
    fn rehome_raw_heads(&mut self, events: &Events<'_>) {
        let mut moved = Vec::new();
        for h in &self.raw_heads {
            let Some(e) = events.by_id(h.event).filter(|e| h.beat >= end_of(e) - BEAT_EPS) else { continue };
            let holds = |o: &&AudioEvent| o.event_start_in_clip_beats <= h.beat + BEAT_EPS && h.beat < end_of(o) - BEAT_EPS;
            let owner = events.within((h.beat, h.beat + TOUCH_BEATS)).filter(holds).find(|o| o.take_key() == e.take_key() && o.source_id == e.source_id);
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

/// 同じ take の、同じ並べ方の event か。
fn on_same_line(a: &AudioEvent, b: &AudioEvent) -> bool {
    TakeId::of(a) == TakeId::of(b) && (a.take_start_in_clip_beats() - b.take_start_in_clip_beats()).abs() < TOUCH_BEATS
}

fn end_of(e: &AudioEvent) -> f64 {
    e.event_start_in_clip_beats + e.event_length_beats
}

/// 中身の event を、id と区間で引く (細かく割った長い録音は、たくさんのクリップが同じ中身の一部ずつを見る)。
struct Events<'a> {
    events: &'a [AudioEvent],
    ids: HashMap<u32, usize>,
    /// 開始拍順の番号。
    by_start: Vec<usize>,
    longest: f64,
}

impl<'a> Events<'a> {
    fn of(audio: &'a AudioContent) -> Self {
        let events = &audio.events[..];
        let mut by_start: Vec<usize> = (0..events.len()).collect();
        by_start.sort_by(|&a, &b| events[a].event_start_in_clip_beats.total_cmp(&events[b].event_start_in_clip_beats));
        let longest = events.iter().map(|e| e.event_length_beats).fold(0.0, f64::max);
        Self { events, ids: events.iter().enumerate().map(|(i, e)| (e.id, i)).collect(), by_start, longest }
    }

    fn by_id(&self, id: u32) -> Option<&'a AudioEvent> {
        self.ids.get(&id).map(|&i| &self.events[i])
    }

    /// 区間 `window` に掛かりうる event。
    fn within(&self, window: (f64, f64)) -> impl Iterator<Item = &'a AudioEvent> {
        let start = |i: &usize| self.events[*i].event_start_in_clip_beats;
        let from = self.by_start.partition_point(|i| start(i) < window.0 - self.longest - TOUCH_BEATS);
        let to = self.by_start.partition_point(|i| start(i) < window.1);
        self.by_start[from..to.max(from)].iter().map(|&i| &self.events[i])
    }

    /// クリップ `clip` に見えている、元の速さで読む片。
    fn pieces(&self, i: usize, clip: &Clip, is_cell: bool, sources: &Sources) -> Vec<Piece> {
        self.within(clip.content_window()).filter_map(|e| Piece::of(i, clip, is_cell, e, sources.get(&e.source_id)?.sample_rate)).collect()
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

fn audio_of(content: &ClipContent) -> Option<&AudioContent> {
    if let ClipContent::Audio(audio) = content { Some(audio) } else { None }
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
        #[allow(clippy::cast_possible_truncation)]
        let flat = table.as_ref().and_then(|t| t.steady_bpm()).map_or(song.bpm.max(1.0), |bpm| bpm as f32);
        Self { song: TempoMap::with_table(song.bpm.max(1.0), table), cell: TempoMap::constant(flat), varies }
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
    take: u32,
    source: super::AudioSourceId,
    reversed: bool,
    pitch: u32,
}

impl TakeId {
    fn of(e: &AudioEvent) -> Self {
        Self { take: e.take_key(), source: e.source_id, reversed: e.reversed, pitch: e.pitch_semitones.to_bits() }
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
    anchor: Option<RawHead>,
}

impl Piece {
    fn of(i: usize, clip: &Clip, is_cell: bool, e: &AudioEvent, sample_rate: u32) -> Option<Self> {
        let (start, end) = (e.event_start_in_clip_beats, e.event_start_in_clip_beats + e.event_length_beats);
        let window = clip.content_window();
        if !e.reads_in_real_time() || !spans_overlap((start, end), window) {
            return None;
        }
        let origin = if is_cell { 0.0 } else { clip.content_origin_beat() };
        let head = start.max(window.0);
        Some(Self {
            clip: i,
            event: e.id,
            take: TakeId::of(e),
            start: origin + head,
            end: origin + end.min(window.1),
            take_start: origin + e.take_start_in_clip_beats(),
            head,
            natural: e.frame_at(0.0),
            speed: e.raw_rate(sample_rate) * e.direction(),
            anchor: clip.raw_head(e.id).copied(),
        })
    }

    /// 同じ take の、同じ並べ方の片か。
    fn same_line(&self, next: &Self) -> bool {
        self.take == next.take && (self.take_start - next.take_start).abs() < TOUCH_BEATS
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
        was.between(a.place, b.place).is_some_and(|f| (a.frame + f * self.speed.signum() - b.frame).abs() <= JOIN_TOLERANCE)
    }

    fn placed(&self, frame: f64, is_cell: bool) -> RawHead {
        let rate = self.speed.abs();
        // 同じ所を指しているなら、拍は丸め直さない。
        let beat = self.anchor.map(|h| h.beat).filter(|b| same_beat(*b, self.head)).unwrap_or(self.head);
        let place = if is_cell { RawPlace::Cell { at: self.start, rate } } else { RawPlace::Song { at: self.start, rate } };
        RawHead { event: self.event, beat, frame, place }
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
/// 旧い規則 (`beat_counted`、v59 まで) なら、錨の無い並びの頭は「take の頭からの拍 × そこでの 1 拍の秒数」。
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
            let agrees = || line.zip(own).is_some_and(|(line, own)| (along(line, p) - own).abs() <= JOIN_TOLERANCE);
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
        let at = *lines[line].at.get_or_insert_with(|| match beat_counted {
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
    /// 元の速さで読む event 全部の錨を、見えている頭に合わせる (module doc)。変わったら `true`。編集のたびに呼ぶ。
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
        let raw = |c: &ClipContent| matches!(c, ClipContent::Audio(a) if a.events.iter().any(AudioEvent::reads_in_real_time));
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
        let events: HashMap<ContentId, Events<'_>> =
            clip_contents.iter().filter(|(id, _)| raw.contains(id)).filter_map(|(&id, c)| Some((id, Events::of(audio_of(c)?)))).collect();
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
                pieces.extend(events.pieces(i, clip, is_cell, &media.audio_sources));
            }
            pieces.sort_by(|a, b| a.start.total_cmp(&b.start));
            // セルは曲のどこで鳴るか決まらないので、旧い規則も、測るテンポで数えたのと同じ。
            let frames = resolve(&pieces, now.for_clip(is_cell), was, beat_counted.filter(|_| !is_cell));
            hidden += pieces.iter().zip(&frames).filter(|(p, (_, follows))| !follows && p.start - p.take_start > BEAT_EPS).count();
            let mut heads: Vec<Vec<RawHead>> = vec![Vec::new(); clips.len()];
            for (p, &(frame, _)) in pieces.iter().zip(&frames) {
                heads[p.clip].push(p.placed(frame, is_cell));
            }
            for (clip, mut heads) in clips.iter_mut().zip(heads) {
                let Some(events) = events.get(&clip.content_id) else { continue };
                heads.sort_by_key(|h| h.event);
                heads.extend(clip.hidden_raw_heads(events, &heads, was, is_cell, &media.audio_sources));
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
            let Some(events) = self.clip_contents.get(&clip.content_id).and_then(audio_of).map(Events::of) else { continue };
            clip.rehome_raw_heads(&events);
            let mut pieces = events.pieces(0, &clip, is_cell, &self.media.audio_sources);
            pieces.sort_by(|a, b| a.start.total_cmp(&b.start));
            let mut last: HashMap<TakeId, (Piece, RawHead)> = HashMap::new();
            for p in pieces {
                let head = p.anchor.or_else(|| {
                    let (_, h) = last.get(&p.take).filter(|(q, _)| q.same_line(&p))?;
                    let beats = p.head - h.beat;
                    let place = match h.place {
                        RawPlace::Song { at, rate } => RawPlace::Song { at: at + beats, rate },
                        RawPlace::Cell { at, rate } => RawPlace::Cell { at: at + beats, rate },
                        other => other,
                    };
                    Some(RawHead { event: p.event, beat: p.head, frame: h.frame + tempos.advance(h.place, beats)? * p.speed.signum(), place })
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
        let events = self.clip_contents.get(&whole.content_id).and_then(audio_of).map(Events::of);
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

    /// 中身 `content` の event `event` を `by` 拍ずらしたのに、錨も合わせる。
    pub fn shift_raw_heads(&mut self, content: ContentId, event: u32, by: f64) {
        for clip in self.tracks.iter_mut().flat_map(super::Track::all_clips_mut).filter(|c| c.content_id == content) {
            for h in clip.raw_heads.iter_mut().filter(|h| h.event == event) {
                h.beat += by;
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

    fn events_of(&self, clips: &[&Clip]) -> HashMap<ContentId, Events<'_>> {
        let ids: HashSet<ContentId> = clips.iter().map(|c| c.content_id).collect();
        ids.into_iter().filter_map(|id| Some((id, Events::of(audio_of(self.clip_contents.get(&id)?)?)))).collect()
    }

    fn pieces_of(&self, clips: &[&Clip], events: &HashMap<ContentId, Events<'_>>, is_cell: bool) -> Vec<Piece> {
        let of = |(i, clip): (usize, &&Clip)| Some(events.get(&clip.content_id)?.pieces(i, clip, is_cell, &self.media.audio_sources));
        let mut pieces: Vec<Piece> = clips.iter().enumerate().filter_map(of).flatten().collect();
        pieces.sort_by(|a, b| a.start.total_cmp(&b.start));
        pieces
    }

    /// 並び `clips` (トラックのアレンジのクリップ全部か、セル 1 つ) に見えている、元の速さで読む片の、読む素材が 1 本につながった並び
    /// の印。同じ take で拍がつながっていても、印が違えば素材は続いていない。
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
        // 移調や向きの違う隣の片も、拍はつながる。
        let mut last: HashMap<(u32, super::AudioSourceId), (Piece, u32)> = HashMap::new();
        for p in pieces {
            let id = clips[p.clip].id;
            let frame = p.anchor.map_or(p.natural + tempo.seconds_between(p.take_start, p.start) * p.speed, |h| h.frame);
            let read = |from: f64, start: f64, q: &Piece| (from + tempo.seconds_between(start, p.start) * q.speed - frame).abs() <= JOIN_TOLERANCE;
            let own = || {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                PieceId { clip: id, event: p.event }.hash(&mut h);
                #[allow(clippy::cast_possible_truncation)]
                let mark = h.finish() as u32;
                mark.max(1)
            };
            let before = last.get(&(p.take.take, p.take.source)).filter(|(q, _)| q.touches(&p) && (q.take_start - p.take_start).abs() < TOUCH_BEATS);
            let natural = !roams && read(p.natural, p.take_start, &p);
            let run = match before {
                Some((q, run)) if q.take == p.take && q.anchor.is_none_or(|h| read(h.frame, q.start, q)) => *run,
                Some((_, run)) if natural && *run != 0 => 0,
                None if natural => 0,
                _ => own(),
            };
            if run != 0 {
                runs.0.insert(PieceId { clip: id, event: p.event }, run);
            }
            last.insert((p.take.take, p.take.source), (p, run));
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
    fn hidden_raw_heads(&self, events: &Events<'_>, shown: &[RawHead], was: &RawTempos, is_cell: bool, sources: &Sources) -> Vec<RawHead> {
        let is_shown = |h: &RawHead| shown.binary_search_by_key(&h.event, |s| s.event).is_ok();
        if self.raw_heads.iter().all(is_shown) {
            return Vec::new();
        }
        // 見えている片を、take ごとに拍の順で。錨は、隠れた event と同じ時に測った物 (今の編集で現れた片は、付けたばかりの物)。
        let mut lines: HashMap<TakeId, Vec<(&AudioEvent, RawHead)>> = HashMap::new();
        for h in shown {
            let Some(e) = events.by_id(h.event) else { continue };
            lines.entry(TakeId::of(e)).or_default().push((e, self.raw_head(h.event).copied().unwrap_or(*h)));
        }
        lines.values_mut().for_each(|line| line.sort_by(|a, b| a.1.beat.total_cmp(&b.1.beat)));
        let here = |beat: f64| if is_cell { beat } else { self.content_to_song_beat(beat) };
        // 頭の順に並ぶ錨 `a` を読み進めた所が `b` か。測った場所を覚えていなければ、いまの場所で見る。
        let reads_on = |e: &AudioEvent, a: &RawHead, b: &RawHead| {
            let read = was.between(a.place, b.place).or_else(|| {
                let rate = e.raw_rate(sources.get(&e.source_id)?.sample_rate);
                Some(was.for_clip(is_cell).seconds_between(here(a.beat), here(b.beat)) * rate)
            });
            read.is_some_and(|f| (a.frame + f * e.direction() - b.frame).abs() <= JOIN_TOLERANCE)
        };
        let needed = |h: &&RawHead| {
            let Some(e) = events.by_id(h.event).filter(|e| e.reads_in_real_time() && !is_shown(h)) else { return false };
            let line = lines.get(&TakeId::of(e)).map_or(&[][..], Vec::as_slice);
            let at = line.partition_point(|(_, s)| s.beat <= h.beat);
            let near = line[..at].iter().rev().chain(&line[at..]).find(|(m, _)| on_same_line(m, e));
            match near {
                Some((_, s)) if s.beat <= h.beat => !reads_on(e, s, h),
                Some((_, s)) => !reads_on(e, h, s),
                None => !same_beat(h.beat, e.take_start_in_clip_beats()) || (h.frame - e.frame_at(0.0)).abs() >= 1.0,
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
    /// 動かした event のは一緒にずらし、読み方の替わった event のは捨てる (いまの中身の、take の頭から読む)。
    pub fn fit_raw_heads(&mut self, copied: &ClipContent, now: &ClipContent) {
        let (Some(copied), Some(now)) = (audio_of(copied), audio_of(now)) else { return };
        self.raw_heads.retain_mut(|h| {
            let find = |audio: &AudioContent| audio.events.iter().position(|e| e.id == h.event);
            let (Some(was), Some(e)) = (find(copied).map(|i| &copied.events[i]), find(now).map(|i| &now.events[i])) else { return false };
            let reads = |e: &AudioEvent| (e.reads_in_real_time(), e.source_id, e.reversed, e.pitch_semitones.to_bits());
            let by = e.take_start_in_clip_beats() - was.take_start_in_clip_beats();
            if reads(was) != reads(e) || (by.abs() > TOUCH_BEATS && (was.frame_at(0.0) - e.frame_at(0.0)).abs() >= 1.0) {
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
    events: HashMap<ContentId, Events<'a>>,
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
                && let Some(audio) = song.clip_contents.get(&clip.content_id).and_then(audio_of)
            {
                slot.insert(Events::of(audio));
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
            let hidden = clip.hidden_raw_heads(events, heads, tempos, is_cell, &song.media.audio_sources);
            heads.extend(hidden.into_iter().map(|h| RawHead { place: RawPlace::Unknown, ..h }));
            heads.sort_by_key(|h| h.event);
        }
        heads
    }
}
