//! 歌詞の帯 (`widgets/piano_roll/lyric_strip`) と歌詞タブ (`view/lyric_sheet_tab`) で開いている入力欄
//! (`docs/plan_lyric_strip.md` §6)。
//!
//! 打っている文をここにも写す: 欄が描かれなくなる操作 (キーでのタブの切り替え・保存) でも、打った字を曲に書ける。

use std::collections::{HashMap, HashSet};

use common::lyric_lines::{self, LineEdit, LinePlace};
use common::lyric_text;
use common::model::{Clip, ClipContent, MidiContent, Song, Track, same_beat};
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
    /// `place` が指している本文。
    body: String,
}

impl LyricEdit {
    /// 本文 `text` の中の行。`place` が別の本文を指していれば `None`。
    pub(crate) fn place_in(&self, text: &str) -> Option<LinePlace> {
        (self.body == text).then_some(self.place)
    }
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
    /// (打っていれば) 書いて、`steps` 行だけ次 (`back` なら前) の行を開く。
    Neighbor { typed: Option<String>, back: bool, steps: usize },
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
        if self.reject_write_if_pianoroll_locked(clip) {
            return;
        }
        let Some(body) = midi(self.cur.song_doc.song(), clip).map(|c| c.lyric_text.clone()) else { return };
        self.open_in_piano_roll(clip);
        let strip = &mut self.cur.peph.lyric_strip;
        strip.opened += 1;
        strip.edit = Some(LyricEdit { clip, place, caret, typed: None, serial: strip.opened, body });
    }

    /// 取り消し・やり直しで本文が変わった後、開いている欄を同じ行に付いて行かせる。
    pub(super) fn follow_lyric_edit(&mut self) {
        if let Some(edit) = self.cur.peph.lyric_sheet.as_mut()
            && let Some(c) = midi(self.cur.song_doc.song(), edit.clip).filter(|c| c.lyric_text != edit.body)
        {
            (edit.place, _) = lyric_lines::follow(&edit.body, &c.lyric_text, edit.place, 0);
            edit.body.clone_from(&c.lyric_text);
        }
        let Some(mut edit) = self.cur.peph.lyric_strip.edit.take() else { return };
        if let Some(c) = midi(self.cur.song_doc.song(), edit.clip).filter(|c| c.lyric_text != edit.body) {
            let new = c.lyric_text.as_str();
            let (place, caret) = lyric_lines::follow(&edit.body, new, edit.place, edit.caret);
            // 行の中身が替わったら、カーソルを置き直す。
            let kept = lyric_lines::line_text(&edit.body, edit.place) == lyric_lines::line_text(new, place);
            let new = new.to_string();
            if !kept && edit.typed.is_none() {
                edit.caret = caret;
                self.cur.peph.lyric_strip.opened += 1;
                edit.serial = self.cur.peph.lyric_strip.opened;
            }
            (edit.place, edit.body) = (place, new);
        }
        self.cur.peph.lyric_strip.edit = Some(edit);
    }

    /// クリップ `clip` の歌詞の行 `(歌い始めの拍, クリップ, 行の頭)`。割った片なら、行を歌うノートが見えている片にする。歌うノートの
    /// 無い行は、手前の行に続ける。
    fn sung_lines(&self, clip: ClipKey) -> Vec<(f64, ClipKey, usize)> {
        let song = self.cur.song_doc.song();
        let (Some(c), Some(here), Some(track)) = (midi(song, clip), song.clip_by_key(clip), song.track_by_id(clip.track_id)) else {
            return Vec::new();
        };
        let origin = here.content_origin_beat();
        let same = |o: &&Clip| o.content_id == here.content_id && same_beat(o.content_origin_beat(), origin);
        let pieces: Vec<&Clip> = if song.is_session_clip(clip) { vec![here] } else { track.clips.iter().filter(same).collect() };
        let al = lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
        let starts: HashMap<u32, f64> = c.notes.iter().map(|n| (n.id, n.start_beat)).collect();
        let mut first: HashMap<usize, (f64, u32)> = HashMap::new();
        for (id, slot) in &al.pairs {
            if let (Some(slot), Some(&beat)) = (al.slots.get(*slot), starts.get(id))
                && let Some(piece) = pieces.iter().find(|o| o.window_has_onset(beat))
            {
                first.entry(slot.line).or_insert((origin + beat, piece.id));
            }
        }
        let first_piece = pieces.iter().min_by(|a, b| a.start_beat.total_cmp(&b.start_beat)).copied().unwrap_or(here);
        let mut at = (first_piece.start_beat, first_piece.id);
        let line = |(i, l): (usize, &lyric_text::LyricLine)| {
            at = first.get(&i).copied().unwrap_or(at);
            (at.0, ClipKey { clip_id: at.1, ..clip }, l.range.start)
        };
        al.lines.iter().enumerate().map(line).collect()
    }

    /// クリップ `clip` の行 `place` を歌うノートが見えているクリップ。割った続きの行は、続きの片にある。
    fn piece_singing(&self, clip: ClipKey, place: LinePlace) -> ClipKey {
        let LinePlace::Line(at) = place else { return clip };
        self.sung_lines(clip).into_iter().find(|l| l.2 == at).map_or(clip, |l| l.1)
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

    /// 歌詞タブの欄 `key` で打っている文 `typed` を写しておく。`place` は、その欄で初めて打ったときの行。
    pub(super) fn lyric_sheet_typed(&mut self, clip: ClipKey, key: u64, place: LinePlace, typed: String) {
        if let Some(edit) = self.cur.peph.lyric_sheet.as_mut().filter(|e| (e.clip, e.serial) == (clip, key)) {
            edit.typed = Some(typed);
        } else if let Some(body) = midi(self.cur.song_doc.song(), clip).map(|c| c.lyric_text.clone()) {
            self.cur.peph.lyric_sheet = Some(LyricEdit { clip, place, caret: 0, typed: Some(typed), serial: key, body });
        }
    }

    /// 歌詞タブの欄 `key` を抜けた。`write` なら、打った文を曲に書く。
    pub(super) fn close_lyric_sheet(&mut self, clip: ClipKey, key: u64, write: bool) {
        let closed = self.cur.peph.lyric_sheet.take_if(|e| (e.clip, e.serial) == (clip, key));
        if let Some(edit) = closed.filter(|_| write) {
            self.write_typed(edit);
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
                    self.open_lyric_edit(self.piece_singing(edit.clip, open), open, caret);
                }
            }
            LyricFinish::Neighbor { typed, back, steps } => {
                let (LinePlace::Line(at) | LinePlace::New(at)) = edit.place;
                let (text, start) = typed.as_deref().map_or_else(|| (text.clone(), at), |typed| lyric_lines::write_line(text, edit.place, typed));
                // 書いた行が残っていなければ、その位置には次の行が来ている。
                let gone = typed.as_deref().map_or(matches!(edit.place, LinePlace::New(_)), |typed| typed.trim().is_empty());
                if typed.is_some() {
                    self.set_clip_lyric_text(edit.clip, text);
                }
                let first = self.neighbor_line(edit.clip, (start, gone), back);
                let next = |at: Option<(ClipKey, usize)>, _| at.and_then(|(clip, line)| self.neighbor_line(clip, (line, false), back));
                if let Some((clip, line)) = (1..steps).fold(first, next) {
                    self.open_lyric_edit(clip, LinePlace::Line(line), 0);
                }
            }
        }
    }

    /// 開いている同じトラックのクリップの行を歌う順に並べたときの、`clip` の位置 `at` の行の次 (`back` なら前)。`gone` = その行はもう無い。
    fn neighbor_line(&self, clip: ClipKey, (at, gone): (usize, bool), back: bool) -> Option<(ClipKey, usize)> {
        let song = self.cur.song_doc.song();
        let content = |key: ClipKey| song.clip_by_key(key).map(|c| c.content_id);
        let mine = content(clip)?;
        let mut lines: Vec<(f64, ClipKey, usize)> = self.sung_lines(clip);
        if !song.is_session_clip(clip) {
            // 割った片やリンクは同じ歌詞なので、中身ごとに 1 回だけ。
            let mut seen = HashSet::from([mine]);
            let shown = self.shown_pianoroll_clips().into_iter().filter(|key| key.track_id == clip.track_id);
            for key in shown.filter(|key| content(*key).is_some_and(|id| seen.insert(id))) {
                lines.extend(self.sung_lines(key));
            }
            lines.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let own = |l: &(f64, ClipKey, usize)| content(l.1) == Some(mine);
        let start = song.clip_by_key(clip)?.start_beat;
        // いまの行の後ろ / 前に来る最初のもの。
        let next = if back {
            let after = lines.iter().position(|l| own(l) && l.2 >= at);
            after.or_else(|| lines.iter().rposition(own).map(|i| i + 1)).unwrap_or_else(|| lines.partition_point(|l| l.0 < start)).checked_sub(1)
        } else {
            let before = lines.iter().rposition(|l| own(l) && (l.2 < at || l.2 == at && !gone));
            Some(before.map(|i| i + 1).or_else(|| lines.iter().position(own)).unwrap_or_else(|| lines.partition_point(|l| l.0 < start)))
        };
        lines.get(next?).map(|l| (l.1, l.2))
    }

    /// 歌詞の帯と歌詞タブで打っている途中の字を曲に書く (欄は開いたまま。日本語入力の変換中の字は書かない)。欄が見えなくなる・曲を保存する・曲を描く操作の
    /// 前に呼ぶ。曲に書けない間 (焼き込み・書き出し) は何もしない。
    pub(crate) fn write_typed_lyric(&mut self) {
        if self.offline_render_busy() {
            return;
        }
        if let Some(edit) = self.cur.peph.lyric_strip.edit.take() {
            self.cur.peph.lyric_strip.edit = Some(self.write_typed(edit));
        }
        if let Some(edit) = self.cur.peph.lyric_sheet.take() {
            self.cur.peph.lyric_sheet = Some(self.write_typed(edit));
        }
    }

    /// `edit` で打った文を曲に書く。返り値は、書いた後の行を指す欄。
    fn write_typed(&mut self, mut edit: LyricEdit) -> LyricEdit {
        if let Some(typed) = &edit.typed
            && let Some(c) = midi(self.cur.song_doc.song(), edit.clip)
        {
            let (text, start) = lyric_lines::write_line(&c.lyric_text, edit.place, typed);
            // 空にした行は消えるので、同じ所の、まだ無い行になる。
            let place = if typed.trim().is_empty() { LinePlace::New(start) } else { LinePlace::Line(start) };
            // 変わっていなければ書かない (書くと漢字の読みを聞き直し、読みを待つ書き出しが始まらない)。
            if text != c.lyric_text {
                self.set_clip_lyric_text(edit.clip, text.clone());
            }
            // 断られたら、欄が指す行は元のまま。
            if midi(self.cur.song_doc.song(), edit.clip).is_some_and(|c| c.lyric_text == text) {
                (edit.place, edit.body) = (place, text);
            }
        }
        edit
    }
}

/// ノート `n` が歌う字の、本文 `c` での位置。読みを待っているノートなら読みの分からない漢字、余ったノートなら本文の終わり。
fn sung_at(c: &MidiContent, n: &NoteRef<'_>) -> usize {
    let al = lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
    let slot = al.pairs.iter().find(|p| p.0 == n.note.id).and_then(|p| al.slots.get(p.1));
    let unit = slot.map(|s| (s.line, s.unit)).or(al.unresolved);
    unit.and_then(|(line, unit)| al.unit(line, unit)).map_or(c.lyric_text.len(), |u| u.base.start)
}
