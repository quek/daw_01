//! セルへの録音 (`docs/plan_session_cell_recording.md`) の台帳。
//!
//! 録っている中身は、終わるまで `Song` に入れずにここへ溜める (§3.1)。いつ始まりいつ終わるかは engine が決め、印
//! ([`CellTakeMark`]) で知らせてくる。弾いた音は **時刻のまま** 持ち、読むときに印で拍へ直す。
//!
//! ここにあるのは台帳と、曲を受け取って曲を返す関数だけ。IPC と編集の口は `handler::cell_takes`。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::cell_take::{CellTakeAudio, CellTakeEnd, CellTakeFinished, CellTakeMark, CellTakeProgress, MAX_CELL_TAKE_SECS};
use common::model::natural_span::NATURAL_TOLERANCE_SECS;
use common::model::{
    AudioContent, AudioEvent, AudioSource, AudioSourceId, AudioSourcePath, Clip, ClipContent, ClipKey, ContentId, FULL_NOTE_PROBABILITY,
    LaunchSettings, MIN_NOTE_LEN_BEATS, MidiContent, Note, RecordedWav, SessionClip, Song, StretchMode, TrackInput,
};

/// 始める押しのすぐ後の 2 回目を無視する間 (ダブルクリックやパッドの 2 度打ちで消えない)。
pub const REPEAT_PRESS: Duration = Duration::from_millis(250);
/// 小節の数を数えるときの誤差 (小節)。
const BAR_EPS: f64 = 1e-6;

/// 録音の場所 (列)。まだ無い列に録っている間は、曲に列を作らない (§3.2)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TakePlace {
    /// 実在の列の id。
    Scene(u32),
    /// 末尾の列の先の n 番目。
    Beyond(usize),
}

impl TakePlace {
    /// 表示順の列の位置 `index` を指す場所。
    #[must_use]
    pub fn at(song: &Song, index: usize) -> Self {
        song.scenes.get(index).map_or_else(|| Self::Beyond(index - song.scenes.len()), |s| Self::Scene(s.id))
    }

    /// 表示順の列の位置。列が消えていれば `None`。
    #[must_use]
    pub fn index(self, song: &Song) -> Option<usize> {
        match self {
            Self::Scene(id) => song.scene_index(id),
            Self::Beyond(n) => Some(song.scenes.len() + n),
        }
    }
}

/// 弾いた 1 音。
#[derive(Debug, Clone, PartialEq)]
struct PlayedNote {
    /// 書く音程 (寄せた後)。
    pitch: u8,
    velocity: u8,
    on_ns: u64,
    /// `None` = まだ押さえている。
    off_ns: Option<u64>,
    /// 押さえている、弾いた鍵。
    holders: Vec<u8>,
}

/// オーディオ入力の録音。音は engine が持つ。
#[derive(Debug, Clone)]
pub struct TakeAudio {
    /// 出来上がるセルの素材。id は始めるときに曲の採番器から払い出してある。
    pub source: AudioSourceId,
    /// 録り始めたときのトラックの入力。
    pub input: TrackInput,
    /// engine が書くファイル (絶対パス)。セルになったときに `path` の名前へ変える。
    pub file: PathBuf,
    /// 曲に記録する形 (bundle 相対。未保存なら絶対)。
    pub path: AudioSourcePath,
    /// デバイスのサンプルレート = ファイルのレート。
    pub sample_rate: u32,
    /// event に付ける音程 (`AppData::recorded_pitch`)。
    pub pitch_semitones: f32,
    /// 録れている波形の山 ([`common::audio_take::TAKE_PEAK_FRAMES`] フレームごと)。
    pub peaks: Vec<u8>,
}

impl TakeAudio {
    /// 上限まで録ったときのフレーム数。
    fn max_frames(&self) -> u64 {
        u64::from(MAX_CELL_TAKE_SECS) * u64::from(self.sample_rate)
    }
}

/// 録音 1 つ。
#[derive(Debug, Clone)]
pub struct CellTake {
    pub id: u64,
    /// 出来上がるセル。id は始めるときに曲の採番器から払い出してある。
    pub clip: ClipKey,
    pub content: ContentId,
    pub place: TakePlace,
    /// オーディオ入力を録っている (`None` = MIDI)。
    pub audio: Option<TakeAudio>,
    /// 始める押しの時刻。
    pub pressed_at: Instant,
    /// engine に実体 (`StartCellTake`) を届けた。
    pub announced: bool,
    /// engine に始まりの予約 (`RecordCell`) を届けた。
    pub reserved: bool,
    /// 終わりを頼んだ。
    pub finishing: bool,
    /// 行の予約 (録り終え・別のセル・停止) が効いて終わる拍 (始まりから)。予約が効いて行の状態から消えても残す。
    pub ends_at: Option<f64>,
    /// 終わった。曲を編集できない間 (書き出し中) は、ここに預かる。
    pub finished: Option<CellTakeFinished>,
    /// 閉じる前に結果を待つ期限。
    pub wait_until: Option<Instant>,
    marks: Vec<CellTakeMark>,
    notes: Vec<PlayedNote>,
    /// 仮のセルの長さ (拍)。上限の時間ぶんで、始めから動かさない。
    room: f64,
}

/// 録音を曲へ入れるときの終わり方。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TakeCut {
    /// 音が入る所 (拍)。
    pub recorded: f64,
    /// セルの長さ (拍)。
    pub length: f64,
}

impl TakeCut {
    /// `recorded` まで録れて途中で終わった: セルは次の小節の区切りまで伸ばす。
    #[must_use]
    pub fn closed(recorded: f64, bar: f64) -> Self {
        Self { recorded, length: bars_up_to(recorded, bar) * bar }
    }

    /// 終わり方 `end` のとおりのセル。始まらなかった録音なら `None`。
    #[must_use]
    pub fn of(end: CellTakeEnd, bar: f64) -> Option<Self> {
        match end {
            CellTakeEnd::Looped { length_beats } => Some(Self { recorded: length_beats, length: length_beats }),
            CellTakeEnd::Closed { length_beats } => Some(Self::closed(length_beats, bar)),
            CellTakeEnd::Withdrawn | CellTakeEnd::Refused => None,
        }
    }
}

/// `beats` を覆う小節の数 (1 以上)。
#[must_use]
pub fn bars_up_to(beats: f64, bar: f64) -> f64 {
    (beats / bar - BAR_EPS).ceil().max(1.0)
}

impl CellTake {
    #[must_use]
    pub fn new(id: u64, clip: ClipKey, content: ContentId, place: TakePlace, audio: Option<TakeAudio>, bpm: f64) -> Self {
        Self {
            id,
            clip,
            content,
            place,
            audio,
            pressed_at: Instant::now(),
            announced: false,
            reserved: false,
            finishing: false,
            ends_at: None,
            finished: None,
            wait_until: None,
            marks: Vec::new(),
            notes: Vec::new(),
            room: (f64::from(MAX_CELL_TAKE_SECS) * bpm / 60.0).ceil(),
        }
    }

    /// まだ動いている (始まり待ち・録音中・終わり待ち)。
    #[must_use]
    pub fn active(&self) -> bool {
        self.finished.is_none()
    }

    #[must_use]
    pub fn started(&self) -> bool {
        !self.marks.is_empty()
    }

    /// 残す中身がある (控えに載せる)。
    #[must_use]
    pub fn has_notes(&self) -> bool {
        self.started() && !self.notes.is_empty()
    }

    /// 時刻 `ns` に聞こえていた拍 (始まりから)。始まっていなければ `None`。
    ///
    /// 印と印の間は直線。最初の印より前と最後の印の先は、一番近い区間の速さで伸ばす (曲が止まっていた区間しか無ければ `bpm`)。
    #[must_use]
    pub fn beat_at(&self, ns: u64, bpm: f64) -> Option<f64> {
        let (first, last) = (self.marks.first()?, self.marks.last()?);
        #[allow(clippy::cast_precision_loss)]
        let secs = |from: u64, to: u64| (i128::from(to) - i128::from(from)) as f64 / 1e9;
        let rate = |pair: &[CellTakeMark]| {
            let span = secs(pair[0].heard_ns, pair[1].heard_ns);
            let beats = pair[1].beat - pair[0].beat;
            (span > 0.0 && beats > 0.0).then(|| beats / span)
        };
        let fallback = bpm / 60.0;
        if ns <= first.heard_ns {
            let r = self.marks.windows(2).find_map(rate).unwrap_or(fallback);
            return Some(first.beat + secs(first.heard_ns, ns) * r);
        }
        if ns >= last.heard_ns {
            let r = self.marks.windows(2).rev().find_map(rate).unwrap_or(fallback);
            return Some(last.beat + secs(last.heard_ns, ns) * r);
        }
        let at = self.marks.partition_point(|m| m.heard_ns <= ns);
        let (a, b) = (&self.marks[at - 1], &self.marks[at]);
        Some(a.beat + (b.beat - a.beat) * secs(a.heard_ns, ns) / secs(a.heard_ns, b.heard_ns))
    }

    /// `until` 拍までのノート。頭より前に離した音と `until` の後に弾いた音は入らず、頭で押さえていた音は頭から始まり、
    /// 押さえたままの音は `until` まで。id は弾いた順の番号なので、何度作っても同じ音は同じ id。
    fn notes(&self, until: f64, bpm: f64) -> Vec<Note> {
        let note = |(i, n): (usize, &PlayedNote)| {
            let start = self.beat_at(n.on_ns, bpm)?;
            let end = n.off_ns.map_or(Some(until), |ns| self.beat_at(ns, bpm))?;
            if end <= 0.0 || start >= until {
                return None;
            }
            let start = start.max(0.0);
            Some(Note {
                id: u32::try_from(i + 1).ok()?,
                start_beat: start,
                duration_beats: (end.min(until) - start).max(MIN_NOTE_LEN_BEATS),
                pitch: n.pitch,
                velocity: n.velocity,
                muted: false,
                probability: FULL_NOTE_PROBABILITY, feel: Default::default(),
            })
        };
        self.notes.iter().enumerate().filter_map(note).collect()
    }

    /// `until` 拍までの中身。
    #[must_use]
    pub fn content(&self, until: f64, bpm: f64) -> MidiContent {
        let next_note_id = u32::try_from(self.notes.len() + 1).unwrap_or(u32::MAX);
        MidiContent { notes: self.notes(until, bpm), next_note_id, ..Default::default() }
    }

    /// engine への録り方の指示。
    #[must_use]
    pub fn audio_request(&self) -> Option<CellTakeAudio> {
        self.audio.as_ref().map(|a| CellTakeAudio { source_id: a.source, input: a.input, path: a.file.clone() })
    }

    /// 1 拍のフレーム数。曲の基本のテンポ `bpm` のまま録れていればそのテンポで、録っている間に違うテンポで鳴ったら、録れた全体の
    /// 平均で決める (周の頭と終わりが合う)。
    #[must_use]
    pub fn frames_per_beat(&self, audio: &TakeAudio, bpm: f64) -> f64 {
        let rate = f64::from(audio.sample_rate);
        let steady = rate * 60.0 / bpm;
        #[allow(clippy::cast_precision_loss)]
        let last = self.marks.last().map(|m| (m.beat, m.frame as f64));
        match last {
            Some((beat, frame)) if (beat * steady - frame).abs() > NATURAL_TOLERANCE_SECS * rate => frame / beat,
            _ => steady,
        }
    }

    /// 録音の頭から `frames` フレームの中身。短くてもテンポに付いてくる。仮のセルも出来上がりも、長さのほかは同じになる (替わる瞬間に
    /// 読む位置が跳ばない)。
    fn audio_content(&self, audio: &TakeAudio, frames: u64, bpm: f64) -> AudioContent {
        #[allow(clippy::cast_precision_loss)]
        let event = AudioEvent {
            id: 1,
            source_id: audio.source,
            source_end_frames: frames,
            event_length_beats: frames as f64 / self.frames_per_beat(audio, bpm),
            stretch_mode: StretchMode::NEW_CLIP,
            pitch_semitones: audio.pitch_semitones,
            ..AudioEvent::default()
        };
        AudioContent { events: vec![event], next_event_id: 2 }
    }

    /// 仮のセルの中身 (上限の長さ)。
    fn provisional(&self, bpm: f64) -> ClipContent {
        match &self.audio {
            Some(audio) => ClipContent::Audio(self.audio_content(audio, audio.max_frames(), bpm)),
            None => ClipContent::Midi(self.content(self.room, bpm)),
        }
    }

    /// 録れた `frames` フレームが何拍か (MIDI の録音なら 0)。
    #[must_use]
    pub fn beats_of(&self, frames: u64, bpm: f64) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        self.audio.as_ref().map_or(0.0, |audio| frames as f64 / self.frames_per_beat(audio, bpm))
    }

    /// 最後の印と、最後に離した時刻 (まだ押さえている音があれば、今 `now`) の遅い方の拍。engine の終わりの知らせが来ないときに、
    /// ここまで録れたとみなす。
    #[must_use]
    pub fn last_heard_beat(&self, now: u64, bpm: f64) -> f64 {
        let marked = self.marks.last().map_or(0.0, |m| m.beat);
        let played = self.notes.iter().map(|n| n.off_ns.unwrap_or(now)).max();
        marked.max(played.and_then(|ns| self.beat_at(ns, bpm)).unwrap_or(0.0))
    }

    /// 終わりの知らせを受けた (印は全部、確定した時刻で届く)。
    pub fn finish(&mut self, mut result: CellTakeFinished) {
        if !result.marks.is_empty() {
            self.marks = std::mem::take(&mut result.marks);
        }
        self.finished = Some(result);
    }
}

/// project 1 つぶんの台帳。
#[derive(Debug, Default)]
pub struct CellTakes {
    takes: Vec<CellTake>,
    last_id: u64,
    /// トラックの行への最後の操作が、どの録音のものか (§3.3)。ほかの操作で主導権が動いたら外れる。
    owners: HashMap<u32, u64>,
    /// 最後に場所を合わせたときの列の並びと、曲の版。
    scenes: Vec<u32>,
    settled_epoch: Option<u64>,
    /// 仮のセルの中身が変わったかもしれない。
    touched: bool,
    /// engine へ送った仮のセルの中身。
    sent: Vec<(u64, ClipContent)>,
}

impl CellTakes {
    #[must_use]
    pub fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    pub fn add(&mut self, take: CellTake) {
        self.takes.push(take);
        self.touched = true;
    }

    pub fn remove(&mut self, id: u64) -> Option<CellTake> {
        let at = self.takes.iter().position(|t| t.id == id)?;
        self.touched = true;
        self.owners.retain(|_, owner| *owner != id);
        Some(self.takes.remove(at))
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &CellTake> {
        self.takes.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut CellTake> {
        self.takes.iter_mut()
    }

    /// 動いている録音。
    pub fn active(&self) -> impl DoubleEndedIterator<Item = &CellTake> {
        self.takes.iter().filter(|t| t.active())
    }

    pub fn active_mut(&mut self) -> impl Iterator<Item = &mut CellTake> {
        self.takes.iter_mut().filter(|t| t.active())
    }

    #[must_use]
    pub fn any_active(&self) -> bool {
        self.active().next().is_some()
    }

    #[must_use]
    pub fn get(&self, id: u64) -> Option<&CellTake> {
        self.takes.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut CellTake> {
        self.takes.iter_mut().find(|t| t.id == id)
    }

    /// トラック `track` の、表示順で `index` 番目の列を録っている録音 (曲へ入れるのを待っているものも)。
    #[must_use]
    pub fn at(&self, song: &Song, track: u32, index: usize) -> Option<&CellTake> {
        self.takes.iter().find(|t| t.clip.track_id == track && t.place.index(song) == Some(index))
    }

    /// 場所 `place` へ録っている、動いている録音。
    #[must_use]
    pub fn active_in(&self, track: u32, place: TakePlace) -> Option<&CellTake> {
        self.active().find(|t| t.clip.track_id == track && t.place == place)
    }

    /// このトラックをセルに録っている (始まり待ち・終わり待ちを含む)。
    #[must_use]
    pub fn records_track(&self, track: u32) -> bool {
        self.active().any(|t| t.clip.track_id == track)
    }

    /// このトラックの MIDI をセルに録っている (始まり待ち・終わり待ちを含む)。
    #[must_use]
    pub fn records_midi(&self, track: u32) -> bool {
        self.active().any(|t| t.clip.track_id == track && t.audio.is_none())
    }

    // -------- 行への最後の操作 (§3.3) --------

    pub fn own_row(&mut self, id: u64) {
        if let Some(track) = self.get(id).map(|t| t.clip.track_id) {
            self.owners.insert(track, id);
        }
    }

    pub fn disown_row(&mut self, track: u32) {
        self.owners.remove(&track);
    }

    #[must_use]
    pub fn owner(&self, track: u32) -> Option<u64> {
        self.owners.get(&track).copied()
    }

    // -------- 弾いた音と印 --------

    /// トラック `track` で、鍵 `key` を時刻 `ns` に弾いた。`pitch` = 書く音程。別の鍵が同じ音程に寄って押されたままなら、
    /// 新しい音を書かずにその音を一緒に押さえる (アレンジの録音と同じ)。
    pub fn note_on(&mut self, track: u32, key: u8, pitch: u8, velocity: u8, ns: u64) {
        for take in self.takes.iter_mut().filter(|t| t.active() && t.clip.track_id == track && t.audio.is_none()) {
            let mut held = take.notes.iter_mut().rev().filter(|n| n.off_ns.is_none());
            if let Some(n) = held.find(|n| n.pitch == pitch) {
                if !n.holders.contains(&key) {
                    n.holders.push(key);
                }
                continue;
            }
            take.notes.push(PlayedNote { pitch, velocity, on_ns: ns, off_ns: None, holders: vec![key] });
            self.touched = true;
        }
    }

    /// 鍵 `key` を時刻 `ns` に離した。
    pub fn note_off(&mut self, key: u8, ns: u64) {
        for take in self.takes.iter_mut().filter(|t| t.active()) {
            for n in take.notes.iter_mut().filter(|n| n.holders.contains(&key)) {
                n.holders.retain(|k| *k != key);
                if n.holders.is_empty() {
                    n.off_ns = Some(ns);
                    self.touched = true;
                }
            }
        }
    }

    pub fn progress(&mut self, progress: CellTakeProgress) {
        let Some(take) = self.takes.iter_mut().find(|t| t.id == progress.take_id && t.active()) else { return };
        take.marks.truncate(progress.from as usize);
        take.marks.extend(progress.marks);
        if let Some(audio) = &mut take.audio {
            audio.peaks.extend(progress.peaks);
        }
        self.touched = true;
    }

    // -------- 送る曲 --------

    /// 前に送ってから、仮のセルが変わったか。変わっていれば、送るものとして控える。
    pub fn take_wire_change(&mut self, bpm: f64) -> bool {
        if !std::mem::take(&mut self.touched) {
            return false;
        }
        let now: Vec<_> = self.active().map(|t| (t.id, t.provisional(bpm))).collect();
        let changed = now != self.sent;
        self.sent = now;
        changed
    }

    /// 送る曲に、録音中の仮のセルを足す。列の id は 0 (列では引けず、「長さはまだ仮」の印も兼ねる、§3.1)。
    pub fn put_provisional_cells(&self, song: &mut Song) {
        for (id, content) in &self.sent {
            let Some(take) = self.get(*id).filter(|t| t.active()) else { continue };
            let Some(track) = song.track_by_id_mut(take.clip.track_id) else { continue };
            let clip = Clip { id: take.clip.clip_id, length_beats: take.room, content_id: take.content, ..Clip::default() };
            track.session_clips.push(SessionClip { scene_id: 0, clip, launch: LaunchSettings::default() });
            song.clip_contents.insert(take.content, content.clone());
            if let Some(audio) = &take.audio {
                // engine は録音中のメモリを鳴らすので、ファイルは読まない。
                let source = AudioSource {
                    path: audio.path.clone(),
                    sample_rate: audio.sample_rate,
                    channels: audio.input.file_channels(),
                    frames: audio.max_frames(),
                    original_bpm: None,
                    root_key: None,
                };
                song.media.audio_sources.insert(audio.source, source);
            }
        }
    }

    // -------- 場所 (§3.2) --------

    /// 曲がこの版 (`epoch`) になってから、まだ場所を合わせていないか。
    #[must_use]
    pub fn unsettled_since(&self, epoch: u64) -> bool {
        self.settled_epoch != Some(epoch)
    }

    /// 場所を今の曲 `song` (版 `epoch`) に合わせる。戻り値 = トラックが消えたので台帳から外した録音。
    pub fn settle(&mut self, song: &Song, epoch: u64) -> Vec<CellTake> {
        self.settled_epoch = Some(epoch);
        let before = std::mem::replace(&mut self.scenes, song.scenes.iter().map(|s| s.id).collect());
        if self.takes.is_empty() {
            return Vec::new();
        }
        let (kept, gone) = std::mem::take(&mut self.takes).into_iter().partition(|t: &CellTake| song.track_by_id(t.clip.track_id).is_some());
        self.takes = kept;
        if !gone.is_empty() {
            self.touched = true;
            self.owners.retain(|track, _| song.track_by_id(*track).is_some());
        }
        self.enter_new_scenes(song, &before);
        self.leave_taken_places(song);
        gone
    }

    /// 末尾に足された列は、「先の n 番目」がその順に入る。
    fn enter_new_scenes(&mut self, song: &Song, before: &[u32]) {
        let added = song.scenes.iter().rev().take_while(|s| !before.contains(&s.id)).count();
        let added = &song.scenes[song.scenes.len() - added..];
        for take in &mut self.takes {
            if let TakePlace::Beyond(n) = take.place {
                take.place = added.get(n).map_or_else(|| TakePlace::Beyond(n - added.len()), |s| TakePlace::Scene(s.id));
            }
        }
    }

    /// 列が消えたか、本物のセルが入った場所の録音は、同じトラックの上から最初の空きへ (無ければ末尾の先)。
    fn leave_taken_places(&mut self, song: &Song) {
        for i in 0..self.takes.len() {
            let take = &self.takes[i];
            let track = take.clip.track_id;
            let ousted = match take.place {
                TakePlace::Scene(id) => song.scene_index(id).is_none() || has_cell(song, track, id),
                TakePlace::Beyond(_) => false,
            };
            if !ousted {
                continue;
            }
            let free = |place: &TakePlace| !self.takes.iter().any(|t| t.clip.track_id == track && t.place == *place);
            let scenes = song.scenes.iter().filter(|s| !has_cell(song, track, s.id)).map(|s| TakePlace::Scene(s.id));
            if let Some(place) = scenes.chain((0..).map(TakePlace::Beyond)).find(free) {
                self.takes[i].place = place;
            }
        }
    }
}

fn has_cell(song: &Song, track: u32, scene: u32) -> bool {
    song.track_by_id(track).is_some_and(|t| t.session_clip(scene).is_some())
}

/// 録音 `take` を `cut` で終えたセルとして `song` に置く (列が無ければ作る)。普通の終わり・途中で閉じた終わり・控え・
/// engine の異常終了が、同じここを通る。`wav` = オーディオの録音のファイル。トラックが無ければ何もしない。戻り値 = 置いた列の位置。
pub fn insert_take(song: &mut Song, take: &CellTake, cut: TakeCut, wav: Option<&RecordedWav>, bpm: f64) -> Option<usize> {
    let track_id = take.clip.track_id;
    let content = match (&take.audio, wav) {
        (Some(audio), Some(wav)) => ClipContent::Audio(take.audio_content(audio, wav.frames, bpm)),
        (Some(_), None) => return None,
        (None, _) => ClipContent::Midi(take.content(cut.recorded.min(cut.length), bpm)),
    };
    let (speaker_id, singer_name, style_name) =
        crate::handler::clips::inherited_voice(song.track_by_id(track_id)?, &song.clip_contents);
    let index = take.place.index(song)?;
    let scene_id = song.ensure_scene_at(index);
    song.clip_contents.insert(take.content, content);
    if let (Some(audio), Some(wav)) = (&take.audio, wav) {
        #[allow(clippy::cast_possible_truncation)]
        let played_at = (f64::from(wav.sample_rate) * 60.0 / take.frames_per_beat(audio, bpm)) as f32;
        let source = AudioSource {
            path: wav.path.clone(),
            sample_rate: wav.sample_rate,
            channels: wav.channels,
            frames: wav.frames,
            original_bpm: Some(played_at),
            root_key: None,
        };
        song.media.audio_sources.insert(audio.source, source);
        let name = song.track_by_id(track_id).map_or_else(String::new, |t| format!("{} 録音", t.name));
        song.set_content_name(take.content, name);
    }
    let clip = Clip {
        id: take.clip.clip_id,
        length_beats: cut.length,
        content_id: take.content,
        speaker_id,
        singer_name,
        style_name,
        ..Clip::default()
    };
    song.track_by_id_mut(track_id)?.put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
    Some(index)
}
