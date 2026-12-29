//! 歌詞の帯 (`widgets/piano_roll/lyric_strip`) と歌詞タブ (`view/lyric_sheet_tab`) で開いている入力欄
//! (`docs/plan_lyric_strip.md` §6)。
//!
//! 打っている文をここにも写す: 欄が描かれなくなる操作 (キーでのタブの切り替え・保存) でも、打った字を曲に書ける。
//!
//! 曲に書けない間 ([`AppData::lyric_must_wait`]) に抜けた欄の字は、欄を閉じて `peph.lyric_waiting` の 1 か所に移し、書けるように
//! なったら曲に入れる ([`AppData::write_waiting_lyrics`])。どの字も、曲に入れたら必ず手放す ([`LyricEdit::typed`] を空にする): 持ち
//! 続けると、取り消した後にもう 1 度書く。

use std::collections::{HashMap, HashSet};

use common::lyric_lines::{self, LineEdit, LinePlace};
use common::lyric_text;
use common::model::{Clip, ClipContent, ContentId, MidiContent, Song, Track, same_beat};
use daw_ui_core::LineStep;

use crate::app::{AppData, ClipKey};
use crate::note_ops::NoteRef;

/// 帯の状態。
#[derive(Debug, Clone, Default)]
pub struct LyricStrip {
    pub edit: Option<LyricEdit>,
    /// 欄を開いた回数 ([`LyricEdit::serial`] の元)。
    opened: u64,
}

/// 開いている入力欄。または、欄を抜けて曲に書けるのを待っている字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricEdit {
    /// 欄を開いたクリップ。
    pub clip: ClipKey,
    /// そのクリップの中身。クリップが無くなっても、同じ中身の別のクリップに書ける ([`AppData::lyric_home`])。
    content: ContentId,
    pub place: LinePlace,
    /// 開くときのカーソル (行の中の byte)。
    pub caret: usize,
    /// 打って、まだ曲に入れていない文。
    pub typed: Option<String>,
    /// 欄を見分ける番号。帯の欄と待っている字は、開く・待つたびに替わる。歌詞タブの欄は行の鍵。
    pub serial: u64,
    /// `place` が指している本文。
    body: String,
}

impl LyricEdit {
    /// 本文 `text` の中の行。`place` が別の本文を指していれば `None`。
    pub(crate) fn place_in(&self, text: &str) -> Option<LinePlace> {
        (self.body == text).then_some(self.place)
    }

    /// 欄に見せる文: 打った文。無ければ曲の字 `line`。
    pub(crate) fn shown<'a>(&'a self, line: &'a str) -> &'a str {
        self.typed.as_deref().unwrap_or(line)
    }

    /// 本文が `text` に変わったので、同じ行に付いて行く。その行の字も変わっていれば、動かずに `false`。
    fn follow(&mut self, text: &str) -> bool {
        let (place, _) = lyric_lines::follow(&self.body, text, self.place, 0);
        let same = lyric_lines::line_text(&self.body, self.place) == lyric_lines::line_text(text, place);
        if same {
            (self.place, self.body) = (place, text.to_string());
        }
        same
    }
}

/// 本文 `text` の中で、`a` と `b` が同じ行か (本文の終わりに足す行は、位置が違っても同じ)。
fn same_place(text: &str, a: LinePlace, b: LinePlace) -> bool {
    let at_end = |p| matches!(p, LinePlace::New(at) if at >= text.len());
    a == b || at_end(a) && at_end(b)
}

/// 曲に書く字の範囲 ([`AppData::write_lyrics`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Writes {
    /// 待っている字だけ。
    Waiting,
    /// 開いている欄の字も。
    All,
    /// 同じく全部。閉じる前なので、トラックのロック中でも書く。
    Closing,
}

/// 打った字を曲に書こうとした結果。
enum Wrote {
    Done,
    /// 断られた。
    Refused,
    /// 書く行がもう無い (クリップごと無くなった・行がほかで変わった)。
    Gone,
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

impl LyricFinish {
    fn into_typed(self) -> Option<String> {
        match self {
            LyricFinish::Cancel => None,
            LyricFinish::Write(typed) | LyricFinish::Step { typed, .. } => Some(typed),
            LyricFinish::Neighbor { typed, .. } => typed,
        }
    }
}

/// クリップの中身 (MIDI のときだけ)。
fn midi(song: &Song, clip: ClipKey) -> Option<&MidiContent> {
    match song.content_by_key(clip)? {
        ClipContent::Midi(c) => Some(c),
        _ => None,
    }
}

fn content_of(song: &Song, clip: ClipKey) -> Option<ContentId> {
    song.clip_by_key(clip).map(|c| c.content_id)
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

    /// クリップ `clip` の行 `place` の欄を、カーソルを `caret` に置いて開く。開いていないクリップなら開く。その行の字が曲に書けるのを
    /// 待っていれば、続きから打てる。
    pub(crate) fn open_lyric_edit(&mut self, clip: ClipKey, place: LinePlace, caret: usize) {
        let waiting = self.take_waiting_lyric(clip, place);
        if waiting.is_none() && self.refuse_lyric_write(clip) {
            return;
        }
        if let Some(open) = self.cur.peph.lyric_strip.edit.take() {
            self.let_go_of_lyric(open);
        }
        let song = self.cur.song_doc.song();
        let (Some(content), Some(body)) = (content_of(song, clip), midi(song, clip).map(|c| c.lyric_text.clone())) else { return };
        self.open_in_piano_roll(clip);
        let typed = waiting.and_then(|w| w.typed);
        let serial = self.next_lyric_serial();
        self.cur.peph.lyric_strip.edit = Some(LyricEdit { clip, content, place, caret, typed, serial, body });
    }

    fn next_lyric_serial(&mut self) -> u64 {
        self.cur.peph.lyric_strip.opened += 1;
        self.cur.peph.lyric_strip.opened
    }

    /// `edit` の字を書くクリップ: 欄を開いたクリップ。無くなった・歌詞を持たなくなったなら、同じ中身の別のクリップ。
    fn lyric_home(&self, edit: &LyricEdit) -> Option<ClipKey> {
        let song = self.cur.song_doc.song();
        let holds = |key: &ClipKey| content_of(song, *key) == Some(edit.content);
        let all = song.tracks.iter().flat_map(|t| {
            let clips = t.clips.iter().chain(t.session_clips.iter().map(|c| &c.clip));
            clips.map(|c| ClipKey { track_id: t.id, clip_id: c.id })
        });
        std::iter::once(edit.clip).chain(all.filter(holds)).find(|key| midi(song, *key).is_some())
    }

    /// クリップ `clip` (と、同じ中身のクリップ) の、曲に書けるのを待っている字。
    pub(crate) fn waiting_lyrics(&self, clip: ClipKey) -> impl Iterator<Item = &LyricEdit> {
        let song = self.cur.song_doc.song();
        let content = content_of(song, clip);
        let here = move |e: &&LyricEdit| content.is_some() && self.lyric_home(e).and_then(|home| content_of(song, home)) == content;
        self.cur.peph.lyric_waiting.iter().filter(here)
    }

    /// クリップ `clip` の行 `place` の、曲に書けるのを待っている字。
    pub(crate) fn waiting_lyric(&self, clip: ClipKey, place: LinePlace) -> Option<&LyricEdit> {
        let text = &midi(self.cur.song_doc.song(), clip)?.lyric_text;
        self.waiting_lyrics(clip).find(|e| e.place_in(text).is_some_and(|p| same_place(text, p, place)))
    }

    fn take_waiting_lyric(&mut self, clip: ClipKey, place: LinePlace) -> Option<LyricEdit> {
        let serial = self.waiting_lyric(clip, place)?.serial;
        let i = self.cur.peph.lyric_waiting.iter().position(|e| e.serial == serial)?;
        Some(self.cur.peph.lyric_waiting.remove(i))
    }

    /// クリップ `clip` の歌詞を、いまは曲に書けないか: 焼き込み・書き出しの間、Bounce で焼き終えて置くのを待っている間 (書くと、焼いた
    /// 音が捨てられる)、トラックのロック中。
    pub(crate) fn lyric_must_wait(&self, clip: ClipKey) -> bool {
        self.offline_render_busy() || self.is_baked_and_waiting(clip) || self.is_pianoroll_clip_locked(clip)
    }

    /// [`Self::lyric_must_wait`] なら、理由を出して `true`。
    pub(super) fn refuse_lyric_write(&mut self, clip: ClipKey) -> bool {
        if self.offline_render_busy() || self.is_baked_and_waiting(clip) {
            self.ui_ephemeral.status_message = "焼き込み・書き出しが終わるまで、歌詞は書けません".into();
            return true;
        }
        self.reject_write_if_pianoroll_locked(clip)
    }

    /// 進行中の Bounce が、クリップ `clip` の中身を焼き終えて持っているか。
    fn is_baked_and_waiting(&self, clip: ClipKey) -> bool {
        let content = self.cur.song_doc.song().clip_by_key(clip).map(|c| c.content_id);
        self.cur.pipc.bounce_batch.as_ref().zip(content).is_some_and(|(batch, id)| batch.has_baked(id))
    }

    /// 本文が変わった後 (取り消し・やり直し・ほかの行を書いた)、開いている欄と待っている字を、同じ行に付いて行かせる。
    pub(super) fn follow_lyric_edit(&mut self) {
        let home_of = |edits: &[LyricEdit]| -> Vec<Option<ClipKey>> { edits.iter().map(|e| self.lyric_home(e)).collect() };
        let peph = &self.cur.peph;
        let (homes, sheet_homes) = (home_of(&peph.lyric_waiting), home_of(&peph.lyric_sheet));
        let strip_home = peph.lyric_strip.edit.as_ref().and_then(|e| self.lyric_home(e));
        let song = self.cur.song_doc.song();
        // 待っている字の行が変わっていたら、書くときに分かるように、動かさない。
        for (edit, home) in self.cur.peph.lyric_waiting.iter_mut().zip(homes) {
            if let Some(c) = home.and_then(|home| midi(song, home)) {
                edit.follow(&c.lyric_text);
            }
        }
        for (edit, home) in self.cur.peph.lyric_sheet.iter_mut().zip(sheet_homes) {
            let Some(c) = home.and_then(|home| midi(song, home)).filter(|c| c.lyric_text != edit.body) else { continue };
            if !edit.follow(&c.lyric_text) {
                (edit.place, _) = lyric_lines::follow(&edit.body, &c.lyric_text, edit.place, 0);
                edit.body.clone_from(&c.lyric_text);
            }
        }
        let Some(mut edit) = self.cur.peph.lyric_strip.edit.take() else { return };
        if let Some(c) = strip_home.and_then(|home| midi(self.cur.song_doc.song(), home)).filter(|c| c.lyric_text != edit.body) {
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
        if let Some(edit) = self.cur.peph.lyric_sheet.iter_mut().find(|e| (e.clip, e.serial) == (clip, key)) {
            edit.typed = Some(typed);
            return;
        }
        let song = self.cur.song_doc.song();
        if let (Some(content), Some(c)) = (content_of(song, clip), midi(song, clip)) {
            let body = c.lyric_text.clone();
            self.cur.peph.lyric_sheet.push(LyricEdit { clip, content, place, caret: 0, typed: Some(typed), serial: key, body });
        }
    }

    /// 歌詞タブの欄 `key` を抜けた。`write` なら、打った文を曲に書く (いま書けなければ、書けるようになってから)。
    pub(super) fn close_lyric_sheet(&mut self, clip: ClipKey, key: u64, write: bool) {
        let sheet = &mut self.cur.peph.lyric_sheet;
        let Some(i) = sheet.iter().position(|e| (e.clip, e.serial) == (clip, key)) else { return };
        let edit = sheet.remove(i);
        if write {
            self.let_go_of_lyric(edit);
        }
    }

    /// 待っている字 `serial` を、クリップ `clip` の帯で押した。続きを打てる欄にする (同じ中身の別のクリップで打った字でも)。
    pub(super) fn return_to_lyric_edit(&mut self, clip: ClipKey, serial: u64) {
        let waiting = &mut self.cur.peph.lyric_waiting;
        let Some(i) = waiting.iter().position(|e| e.serial == serial) else { return };
        let edit = LyricEdit { clip, ..waiting.remove(i) };
        if let Some(open) = self.cur.peph.lyric_strip.edit.replace(edit) {
            self.let_go_of_lyric(open);
        }
    }

    /// 待っている字の行 `place` を歌詞タブで押した。続きを打てる欄 `key` にする。
    pub(super) fn return_to_lyric_sheet(&mut self, clip: ClipKey, key: u64, place: LinePlace) {
        if let Some(edit) = self.take_waiting_lyric(clip, place) {
            self.cur.peph.lyric_sheet.push(LyricEdit { clip, serial: key, ..edit });
        }
    }

    /// 閉じた欄 `edit` の打った字を手放す: 曲に書く。いま書けなければ、書けるようになるまで待つ。
    fn let_go_of_lyric(&mut self, mut edit: LyricEdit) {
        let home = self.lyric_home(&edit);
        let text = home.and_then(|home| midi(self.cur.song_doc.song(), home)).map(|c| c.lyric_text.as_str());
        let new = |typed: &String| edit.place_in(text?).map(|place| lyric_lines::retype_line(&edit.body, place, typed).0 == edit.body);
        // もう曲に入っている字は、待たせない。
        if edit.typed.as_ref().is_none_or(|typed| new(typed) == Some(true)) {
            return;
        }
        edit.serial = self.next_lyric_serial();
        self.cur.peph.lyric_waiting.push(edit);
        if let Some(clip) = home.filter(|clip| self.lyric_must_wait(*clip)) {
            let baking = self.offline_render_busy() || self.is_baked_and_waiting(clip);
            let until = if baking { "焼き込み・書き出しが終わったら" } else { "トラックのロックを外したら" };
            self.ui_ephemeral.status_message = format!("打った歌詞は、{until}曲に入れます (Esc で取り消し)");
        }
        self.write_waiting_lyrics();
    }

    /// 曲に書けるのを待っている字があるか。
    pub(crate) fn has_waiting_lyric(&self) -> bool {
        !self.cur.peph.lyric_waiting.is_empty()
    }

    /// 曲に書けるのを待っている字のうち、最後に打ったものを捨てる。
    pub(super) fn drop_waiting_lyric(&mut self) {
        if let Some(typed) = self.cur.peph.lyric_waiting.pop().and_then(|e| e.typed) {
            self.ui_ephemeral.status_message = format!("打った歌詞「{typed}」を取り消しました");
        }
    }

    /// 帯の欄 `serial` を閉じる。
    pub(super) fn finish_lyric_edit(&mut self, serial: u64, finish: LyricFinish) {
        let Some(mut edit) = self.cur.peph.lyric_strip.edit.take_if(|e| e.serial == serial) else { return };
        if finish == LyricFinish::Cancel {
            return;
        }
        let home = self.lyric_home(&edit);
        let waits = home.is_some_and(|clip| self.lyric_must_wait(clip));
        if home.is_none() || waits && matches!(finish, LyricFinish::Write(_)) {
            edit.typed = finish.into_typed();
            self.let_go_of_lyric(edit);
            return;
        }
        if waits {
            // 欄は、打った字ごと残す。
            self.refuse_lyric_write(edit.clip);
            self.cur.peph.lyric_strip.edit = Some(edit);
            return;
        }
        edit.clip = home.unwrap_or(edit.clip);
        let Some(c) = midi(self.cur.song_doc.song(), edit.clip) else { return };
        let text = &c.lyric_text;
        // 欄を開いた後で、書き先の本文が変わっている。
        if *text != edit.body && !edit.follow(text) {
            self.say_line_is_gone(finish.into_typed());
            return;
        }
        match finish {
            LyricFinish::Cancel => {}
            LyricFinish::Write(typed) => {
                let (text, _) = lyric_lines::retype_line(text, edit.place, &typed);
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
                let unwritten = || (text.clone(), edit.place);
                let (text, place) = typed.as_deref().map_or_else(unwritten, |typed| lyric_lines::retype_line(text, edit.place, typed));
                let (LinePlace::Line(start) | LinePlace::New(start)) = place;
                // 書いた行が残っていなければ、その位置には次の行が来ている。
                let gone = matches!(place, LinePlace::New(_));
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

    /// 歌詞の帯と歌詞タブで打っている途中の字を曲に書く (欄は開いたまま。日本語入力の変換中の字は書かない)。欄が見えなくなる・曲を保存する・
    /// 曲を描く操作の前に呼ぶ。いま書けない字 ([`Self::lyric_must_wait`]) は書かずに残す。
    pub(crate) fn write_typed_lyric(&mut self) {
        self.write_lyrics(Writes::All);
    }

    /// 編集履歴の行 `index` へ動く前に呼ぶ: 打ちかけの字を曲に書いて (取り消した側に残り、やり直せる)、欄を終える。続けると、動いた先の
    /// 本文に書き戻される。やり直す側へ動くなら書かない (書くと、そこが消える)。
    pub(super) fn end_lyric_fields_before_jump(&mut self, index: usize) {
        if self.offline_render_busy() {
            return;
        }
        let forward = index > self.cur.song_doc.history_current();
        if !forward {
            self.write_typed_lyric();
        }
        for edit in self.take_open_lyrics() {
            let waits = self.lyric_home(&edit).is_some_and(|clip| self.lyric_must_wait(clip));
            if waits || !forward {
                self.let_go_of_lyric(edit);
            } else if let Some(typed) = edit.typed.filter(|t| !t.trim().is_empty()) {
                self.ui_ephemeral.status_message = format!("打った歌詞「{typed}」は、やり直したので曲に入れていません");
            }
        }
    }

    /// 開いている欄をすべて閉じて、返す。
    fn take_open_lyrics(&mut self) -> Vec<LyricEdit> {
        let peph = &mut self.cur.peph;
        if !peph.lyric_sheet.is_empty() {
            peph.lyric_sheet_ended += 1;
        }
        peph.lyric_strip.edit.take().into_iter().chain(std::mem::take(&mut peph.lyric_sheet)).collect()
    }

    /// 画面を離れる (別のプロジェクトのタブへ移る) ので、欄をすべて閉じる。いま書けない字は、書けるようになってから書く。
    pub(crate) fn leave_lyric_fields(&mut self) {
        self.write_typed_lyric();
        for edit in self.take_open_lyrics() {
            self.let_go_of_lyric(edit);
        }
    }

    /// 閉じる前に呼ぶ。打った字があれば、待たずに書く: 焼き込みの間なら、焼き込みをやめる (閉じれば、どのみち焼き込みは終わる)。トラックの
    /// ロック中でも書く (曲が未保存になるので、保存するかはこの後で聞く)。
    pub(crate) fn write_lyric_before_closing(&mut self) {
        let peph = &self.cur.peph;
        let typed = peph.lyric_strip.edit.iter().chain(&peph.lyric_sheet).chain(&peph.lyric_waiting).any(|e| e.typed.is_some());
        if !typed || self.export_or_analysis_busy() {
            return;
        }
        if self.offline_render_busy() {
            self.cancel_glue_bake("打った歌詞を曲に入れるため、Glue の焼き込みを中止しました");
            self.abort_bounce();
        }
        self.write_lyrics(Writes::Closing);
    }

    /// 曲に書けるのを待っていた字を、書けるようになっていれば書く (全部で取り消し 1 回)。`handle_event` の一番外側の終わりから呼ぶ:
    /// 書いた漢字の読みを聞くのも、それを待つ描画を始めるのも、この後になる。
    pub(crate) fn write_waiting_lyrics(&mut self) {
        let ready = |e: &LyricEdit| self.lyric_home(e).is_none_or(|clip| !self.lyric_must_wait(clip));
        if self.cur.peph.lyric_waiting.iter().any(ready) {
            let gesture = self.cur.song_doc.enter_own_gesture("歌詞編集");
            self.write_lyrics(Writes::Waiting);
            self.cur.song_doc.leave_own_gesture(gesture);
        }
    }

    /// 打った字を曲に書く。待っていた字は、書けば無くなる。
    fn write_lyrics(&mut self, which: Writes) {
        if self.offline_render_busy() {
            return;
        }
        let peph = &mut self.cur.peph;
        let mut edits = std::mem::take(&mut peph.lyric_waiting);
        let waiting = edits.len();
        let strip = peph.lyric_strip.edit.take();
        let sheet = waiting + usize::from(strip.is_some());
        edits.extend(strip);
        edits.append(&mut peph.lyric_sheet);
        let end = if which == Writes::Waiting { waiting } else { edits.len() };
        for i in 0..end {
            match self.write_typed(&mut edits, i, which) {
                Wrote::Done => edits[i].typed = None,
                Wrote::Gone if i < waiting => {
                    let typed = edits[i].typed.take();
                    self.say_line_is_gone(typed);
                }
                Wrote::Gone | Wrote::Refused => {}
            }
        }
        let peph = &mut self.cur.peph;
        peph.lyric_sheet = edits.split_off(sheet);
        peph.lyric_strip.edit = edits.split_off(waiting).pop();
        edits.retain(|e| e.typed.is_some());
        peph.lyric_waiting = edits;
    }

    fn say_line_is_gone(&mut self, typed: Option<String>) {
        if let Some(typed) = typed.filter(|t| !t.trim().is_empty()) {
            self.ui_ephemeral.status_message = format!("打った歌詞「{typed}」は、書く行が無くなったので曲に入れていません");
        }
    }

    /// `edits[i]` で打った文を曲に書き、書いた後の行を指させる。同じ本文のほかの欄も、ずれた分だけ動かす。
    fn write_typed(&mut self, edits: &mut [LyricEdit], i: usize, which: Writes) -> Wrote {
        let edit = &mut edits[i];
        let Some(typed) = edit.typed.clone() else { return Wrote::Done };
        let Some(clip) = self.lyric_home(edit) else { return Wrote::Gone };
        if which != Writes::Closing && self.lyric_must_wait(clip) {
            return Wrote::Refused;
        }
        let song = self.cur.song_doc.song();
        let content = content_of(song, clip);
        let Some(c) = midi(song, clip) else { return Wrote::Gone };
        if c.lyric_text != edit.body && !edit.follow(&c.lyric_text) {
            return Wrote::Gone;
        }
        let place = edit.place;
        let (text, wrote) = lyric_lines::retype_line(&edit.body, place, &typed);
        // 変わっていなければ書かない (書くと漢字の読みを聞き直し、読みを待つ書き出しが始まらない)。
        if text != edit.body {
            self.put_lyric_text(clip, text.clone());
        }
        let song = self.cur.song_doc.song();
        // 断られたら、欄が指す行は元のまま。
        if midi(song, clip).is_none_or(|c| c.lyric_text != text) {
            return Wrote::Refused;
        }
        let old = std::mem::replace(&mut edits[i].body, text.clone());
        edits[i].place = wrote;
        // 同じ行を指す欄は動かさない (自分の番で、行の字が変わったと分かる)。
        let line = matches!(place, LinePlace::Line(_)).then_some(place);
        let others = edits.iter_mut().enumerate().filter(|(j, _)| *j != i).map(|(_, e)| e);
        // 書き先で比べる: 欄を開いたクリップは、もう焼かれて歌詞を持たないことがある。
        let here = |e: &LyricEdit| self.lyric_home(e).and_then(|home| content_of(song, home)) == content;
        for other in others.filter(|e| e.body == old && Some(e.place) != line && here(e)) {
            let delta = text.len().cast_signed() - old.len().cast_signed();
            // 1 つしか無い行が消えたら、その下も本文の頭になる。
            let emptied = text.is_empty() && place == LinePlace::Line(0);
            other.place = if emptied { LinePlace::New(0) } else { lyric_lines::after_write(other.place, place, delta) };
            other.body.clone_from(&text);
        }
        Wrote::Done
    }
}

/// ノート `n` が歌う字の、本文 `c` での位置。読みを待っているノートなら読みの分からない漢字、余ったノートなら本文の終わり。
fn sung_at(c: &MidiContent, n: &NoteRef<'_>) -> usize {
    let al = lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
    let slot = al.pairs.iter().find(|p| p.0 == n.note.id).and_then(|p| al.slots.get(p.1));
    let unit = slot.map(|s| (s.line, s.unit)).or(al.unresolved);
    unit.and_then(|(line, unit)| al.unit(line, unit)).map_or(c.lyric_text.len(), |u| u.base.start)
}
