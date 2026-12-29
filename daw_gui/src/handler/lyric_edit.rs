//! 歌詞の帯 (`widgets/piano_roll/lyric_strip`) で開いている入力欄 (`docs/plan_lyric_strip.md` §6)。
//!
//! 打っている文をここにも写す: 欄が描かれなくなる操作 (キーでのタブの切り替え・保存) でも、打った字を曲に書ける。

use common::lyric_lines::{self, LineEdit, LinePlace};
use common::lyric_text;
use common::model::{ClipContent, MidiContent, Song, Track};
use daw_ui_core::LineStep;

use crate::app::{AppData, ClipKey};
use crate::note_ops::NoteRef;

/// 帯の状態。
#[derive(Debug, Clone, Default)]
pub struct LyricStrip {
    pub edit: Option<LyricEdit>,
    /// 欄を開いた回数 ([`LyricEdit::serial`] の元)。
    opened: u64,
    /// `last_pianoroll_grid_size` を測ったとき、帯を出すクリップを開いていたか。
    pub measured_with_vocal: bool,
}

/// 開いている入力欄。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricEdit {
    pub clip: ClipKey,
    pub place: LinePlace,
    /// 開くときのカーソル (行の中の byte)。
    pub caret: usize,
    /// 打ち換えた文。打つまでは `None`。
    pub typed: Option<String>,
    /// 欄を見分ける番号。開くたびに替わる。
    pub serial: u64,
}

/// 欄の閉じ方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LyricFinish {
    /// 何も書かずに閉じる。
    Cancel,
    /// 書いて閉じる。
    Write(String),
    /// 書いて、行を分ける・つなぐ・足す。
    Step { typed: String, step: LineStep },
    /// (打っていれば) 書いて、次の行 (`back` なら前の行) を開く。
    Neighbor { typed: Option<String>, back: bool },
}

/// クリップの中身 (MIDI のときだけ)。
fn midi(song: &Song, clip: ClipKey) -> Option<&MidiContent> {
    match song.content_by_key(clip)? {
        ClipContent::Midi(c) => Some(c),
        _ => None,
    }
}

/// 本文の位置 `at` を指す行と、その中のカーソル。
fn place_at(text: &str, at: usize) -> (LinePlace, usize) {
    if text.is_empty() {
        return (LinePlace::New(0), 0);
    }
    let start = lyric_lines::line_at(text, at).start;
    (LinePlace::Line(start), at - start)
}

impl AppData {
    /// 帯に出す歌声トラック: 編集中のクリップ・対象のクリップ・開いている最初の歌声の順。歌声を 1 つも開いていなければ `None`。
    pub(crate) fn lyric_strip_track(&self, shown: &[ClipKey]) -> Option<&Track> {
        let song = self.cur.song_doc.song();
        let editing = self.cur.peph.lyric_strip.edit.as_ref().map(|e| e.clip).filter(|key| shown.contains(key));
        let first = editing.into_iter().chain(self.pianoroll_target_in(shown)).chain(shown.iter().copied());
        first.filter_map(|key| song.track_by_id(key.track_id)).find(|t| t.is_voicevox_vocal())
    }

    /// クリップ `clip` の行 `place` の欄を、カーソルを `caret` に置いて開く。開いていないクリップなら開く。
    pub(crate) fn open_lyric_edit(&mut self, clip: ClipKey, place: LinePlace, caret: usize) {
        self.cur.peph.lyric_strip.edit = None;
        if self.cur.offline_render_busy() {
            self.ui_ephemeral.status_message = "書き出し中は編集できません".into();
            return;
        }
        if self.reject_write_if_pianoroll_locked(clip) || midi(self.cur.song_doc.song(), clip).is_none() {
            return;
        }
        self.open_in_piano_roll(clip);
        let strip = &mut self.cur.peph.lyric_strip;
        strip.opened += 1;
        strip.edit = Some(LyricEdit { clip, place, caret, typed: None, serial: strip.opened });
    }

    /// 選んでいる最初のノートが歌う字の前にカーソルを置いて、その行を開く。歌う字の無いノートなら本文の終わりに、ノートを選んで
    /// いなければ対象のクリップの頭に置く。
    pub(super) fn open_lyric_edit_at_selection(&mut self) {
        let song = self.cur.song_doc.song();
        let first = self.selected_notes().min_by(|a, b| (a.origin + a.note.start_beat).total_cmp(&(b.origin + b.note.start_beat)));
        let sings = |key: &ClipKey| song.track_by_id(key.track_id).is_some_and(Track::is_voicevox_vocal);
        let shown = self.shown_pianoroll_clips();
        let clip = match first {
            Some(n) => Some(n.key.clip).filter(sings),
            None => self.pianoroll_target_in(&shown).into_iter().chain(shown.iter().copied()).find(sings),
        };
        let Some((clip, c)) = clip.and_then(|clip| Some((clip, midi(song, clip)?))) else {
            self.ui_ephemeral.status_message = "歌詞は、歌声トラックのノートで編集できます".into();
            return;
        };
        let at = first.map_or(0, |n| sung_at(c, &n));
        let (place, caret) = place_at(&c.lyric_text, at);
        self.open_lyric_edit(clip, place, caret);
    }

    /// 打っている文 `typed` を写しておく。
    pub(super) fn lyric_typed(&mut self, serial: u64, typed: String) {
        if let Some(edit) = self.cur.peph.lyric_strip.edit.as_mut().filter(|e| e.serial == serial) {
            edit.typed = Some(typed);
        }
    }

    pub(super) fn finish_lyric_edit(&mut self, finish: LyricFinish) {
        let Some(edit) = self.cur.peph.lyric_strip.edit.take() else { return };
        let Some(c) = midi(self.cur.song_doc.song(), edit.clip) else { return };
        let text = &c.lyric_text;
        match finish {
            LyricFinish::Cancel => {}
            LyricFinish::Write(typed) => {
                let (text, _) = lyric_lines::write_line(text, edit.place, &typed);
                self.set_clip_lyric_text(edit.clip, text);
            }
            LyricFinish::Step { typed, step } => {
                let next = match step {
                    LineStep::Split { at } => Some(lyric_lines::split_line(text, edit.place, &typed, at)),
                    LineStep::JoinPrevious => lyric_lines::join_line(text, edit.place, &typed),
                    LineStep::Pasted { at } => Some(lyric_lines::paste_lines(text, edit.place, &typed, at)),
                };
                if let Some(LineEdit { text, open, caret }) = next {
                    self.set_clip_lyric_text(edit.clip, text);
                    self.open_lyric_edit(edit.clip, open, caret);
                }
            }
            LyricFinish::Neighbor { typed, back } => {
                let next = lyric_lines::write_then_step(text, edit.place, typed.as_deref(), back);
                if typed.is_some() {
                    self.set_clip_lyric_text(edit.clip, next.text);
                }
                if let Some((clip, line)) = next.line.map(|line| (edit.clip, line)).or_else(|| self.line_of_next_clip(edit.clip, back)) {
                    self.open_lyric_edit(clip, LinePlace::Line(line), 0);
                }
            }
        }
    }

    /// 開いている同じトラックのクリップのうち、`clip` の次 (`back` なら前) の、歌詞のあるものの最初 (最後) の行。
    fn line_of_next_clip(&self, clip: ClipKey, back: bool) -> Option<(ClipKey, usize)> {
        let song = self.cur.song_doc.song();
        if song.is_session_clip(clip) {
            return None;
        }
        let start = |key: &ClipKey| song.clip_by_key(*key).map_or(0.0, |c| c.start_beat);
        let mut clips = self.shown_pianoroll_clips();
        clips.retain(|key| key.track_id == clip.track_id);
        clips.sort_by(|a, b| start(a).total_cmp(&start(b)));
        if back {
            clips.reverse();
        }
        let line = |key: ClipKey| {
            let lines = lyric_text::parse(&midi(song, key)?.lyric_text);
            let line = if back { lines.last() } else { lines.first() };
            Some((key, line?.range.start))
        };
        clips.into_iter().skip_while(|key| *key != clip).skip(1).find_map(line)
    }

    /// 打っている途中の字を曲に書く (欄は開いたまま)。欄が見えなくなる・曲を保存する操作の前に呼ぶ。
    pub(crate) fn write_typed_lyric(&mut self) {
        let Some(mut edit) = self.cur.peph.lyric_strip.edit.take() else { return };
        if let Some(typed) = &edit.typed
            && let Some(c) = midi(self.cur.song_doc.song(), edit.clip)
        {
            let (text, start) = lyric_lines::write_line(&c.lyric_text, edit.place, typed);
            // 空にした行は消えるので、同じ所の、まだ無い行になる。
            edit.place = if typed.trim().is_empty() { LinePlace::New(start) } else { LinePlace::Line(start) };
            self.set_clip_lyric_text(edit.clip, text);
        }
        self.cur.peph.lyric_strip.edit = Some(edit);
    }
}

/// ノート `n` が歌う字の、本文 `c` での位置。読みを待っているノートなら読みの分からない漢字、余ったノートなら本文の終わり。
fn sung_at(c: &MidiContent, n: &NoteRef<'_>) -> usize {
    let al = lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
    let slot = al.pairs.iter().find(|p| p.0 == n.note.id).and_then(|p| al.slots.get(p.1));
    let unit = slot.map(|s| (s.line, s.unit)).or(al.unresolved);
    unit.and_then(|(line, unit)| al.unit(line, unit)).map_or(c.lyric_text.len(), |u| u.base.start)
}
