//! 歌詞の帯 (`widgets/piano_roll/lyric_strip`) と歌詞タブ (`view/lyric_sheet_tab`) で開いている入力欄
//! (`docs/plan_lyric_strip.md` §6)。
//!
//! 打っている文をここにも写す: 欄が描かれなくなる操作 (キーでのタブの切り替え・保存) でも、打った字を曲に書ける。
//!
//! 曲に書けない間 ([`AppData::lyric_must_wait`]) に抜けた欄は、打った字を見せたまま残り、書けるようになったら自分で書いて閉じる
//! ([`AppData::write_left_lyrics`])。

use std::collections::{HashMap, HashSet};
use std::time::Instant;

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
    /// 曲に書けない間に欄を抜けたら、その時刻。書けるようになったら書いて閉じる。
    left: Option<Instant>,
    /// 抜けたときに打ってあった文。欄に戻って続きを打つ間も、書くまでは曲の字の代わりに見せる。
    shown: Option<String>,
}

impl LyricEdit {
    /// 本文 `text` の中の行。`place` が別の本文を指していれば `None`。
    pub(crate) fn place_in(&self, text: &str) -> Option<LinePlace> {
        (self.body == text).then_some(self.place)
    }

    /// 欄を抜けて、曲に書けるのを待っているか。
    pub(crate) fn is_left(&self) -> bool {
        self.left.is_some()
    }

    /// 曲の字 `line` の代わりに見せる文。
    pub(crate) fn shown<'a>(&'a self, line: &'a str) -> &'a str {
        self.shown.as_deref().unwrap_or(line)
    }

    /// 打った字を持ったまま、曲に書けるのを待つ。
    fn leave(&mut self) {
        self.left = Some(Instant::now());
        self.shown.clone_from(&self.typed);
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
        if self.refuse_lyric_write(clip) {
            return;
        }
        if self.cur.peph.lyric_strip.edit.as_ref().is_some_and(LyricEdit::is_left) {
            self.ui_ephemeral.status_message = "先に打った歌詞が、曲に入るのを待っています (Esc で取り消し)".into();
            return;
        }
        self.cur.peph.lyric_strip.edit = None;
        let Some(body) = midi(self.cur.song_doc.song(), clip).map(|c| c.lyric_text.clone()) else { return };
        self.open_in_piano_roll(clip);
        let strip = &mut self.cur.peph.lyric_strip;
        strip.opened += 1;
        strip.edit = Some(LyricEdit { clip, place, caret, typed: None, serial: strip.opened, body, left: None, shown: None });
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

    /// 取り消し・やり直しで本文が変わった後、開いている欄を同じ行に付いて行かせる。
    pub(super) fn follow_lyric_edit(&mut self) {
        let song = self.cur.song_doc.song();
        for edit in &mut self.cur.peph.lyric_sheet {
            let Some(c) = midi(song, edit.clip).filter(|c| c.lyric_text != edit.body) else { continue };
            // 待っている欄の行が変わっていたら、書くときに分かるように、そのままにしておく。
            if !edit.follow(&c.lyric_text) && !edit.is_left() {
                (edit.place, _) = lyric_lines::follow(&edit.body, &c.lyric_text, edit.place, 0);
                edit.body.clone_from(&c.lyric_text);
            }
        }
        if let Some(edit) = self.cur.peph.lyric_strip.edit.as_mut().filter(|e| e.is_left()) {
            if let Some(c) = midi(song, edit.clip) {
                edit.follow(&c.lyric_text);
            }
            return;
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
            (edit.typed, edit.left) = (Some(typed), None);
        }
    }

    /// 歌詞タブの欄 `key` で打っている文 `typed` を写しておく。`place` は、その欄で初めて打ったときの行。
    pub(super) fn lyric_sheet_typed(&mut self, clip: ClipKey, key: u64, place: LinePlace, typed: String) {
        if let Some(edit) = self.sheet_edit(clip, key) {
            (edit.typed, edit.left) = (Some(typed), None);
        } else if let Some(body) = midi(self.cur.song_doc.song(), clip).map(|c| c.lyric_text.clone()) {
            let edit = LyricEdit { clip, place, caret: 0, typed: Some(typed), serial: key, body, left: None, shown: None };
            self.cur.peph.lyric_sheet.push(edit);
        }
    }

    fn sheet_edit(&mut self, clip: ClipKey, key: u64) -> Option<&mut LyricEdit> {
        self.cur.peph.lyric_sheet.iter_mut().find(|e| (e.clip, e.serial) == (clip, key))
    }

    /// 歌詞タブの欄 `key` を抜けた。`write` なら、打った文を曲に書く (いま書けなければ、書けるようになってから)。
    pub(super) fn close_lyric_sheet(&mut self, clip: ClipKey, key: u64, write: bool) {
        if !write {
            self.cur.peph.lyric_sheet.retain(|e| (e.clip, e.serial) != (clip, key));
        } else if let Some(edit) = self.sheet_edit(clip, key) {
            edit.leave();
            self.tell_lyric_waits(clip);
            self.write_left_lyrics();
        }
    }

    pub(super) fn return_to_lyric_edit(&mut self, serial: u64) {
        if let Some(edit) = self.cur.peph.lyric_strip.edit.as_mut().filter(|e| e.serial == serial) {
            edit.left = None;
        }
    }

    pub(super) fn return_to_lyric_sheet(&mut self, clip: ClipKey, key: u64) {
        if let Some(edit) = self.sheet_edit(clip, key) {
            edit.left = None;
        }
    }

    /// 抜けた欄の字を、いま曲に書けないなら、後で入ることを知らせる。
    fn tell_lyric_waits(&mut self, clip: ClipKey) {
        if self.lyric_must_wait(clip) {
            let baking = self.offline_render_busy() || self.is_baked_and_waiting(clip);
            let until = if baking { "焼き込み・書き出しが終わったら" } else { "トラックのロックを外したら" };
            self.ui_ephemeral.status_message = format!("打った歌詞は、{until}曲に入れます (Esc で取り消し)");
        }
    }

    /// 開いている欄と、曲に書けるのを待っている欄 (帯と歌詞タブ)。
    fn lyric_edits(&self) -> impl Iterator<Item = &LyricEdit> {
        self.cur.peph.lyric_strip.edit.iter().chain(&self.cur.peph.lyric_sheet)
    }

    /// 曲に書けるのを待っている字があるか。
    pub(crate) fn has_left_lyric(&self) -> bool {
        self.lyric_edits().any(LyricEdit::is_left)
    }

    /// 曲に書けるのを待っている字のうち、最後に打ったものを捨てる。
    pub(super) fn drop_left_lyric(&mut self) {
        let Some(last) = self.lyric_edits().filter(|e| e.is_left()).max_by_key(|e| e.left).cloned() else { return };
        self.cur.peph.lyric_strip.edit.take_if(|e| *e == last);
        self.cur.peph.lyric_sheet.retain(|e| *e != last);
        self.ui_ephemeral.status_message = format!("打った歌詞「{}」を取り消しました", last.typed.unwrap_or_default());
    }

    pub(super) fn finish_lyric_edit(&mut self, finish: LyricFinish) {
        if finish != LyricFinish::Cancel
            && let Some(clip) = self.cur.peph.lyric_strip.edit.as_ref().map(|e| e.clip)
            && self.refuse_lyric_write(clip)
        {
            // 欄は、打った字ごと残す。
            if let (LyricFinish::Write(typed), Some(edit)) = (finish, &mut self.cur.peph.lyric_strip.edit) {
                edit.typed = Some(typed);
                edit.leave();
                self.tell_lyric_waits(clip);
            }
            return;
        }
        let Some(edit) = self.cur.peph.lyric_strip.edit.take() else { return };
        let Some(c) = midi(self.cur.song_doc.song(), edit.clip) else { return };
        let text = &c.lyric_text;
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

    /// 歌詞の帯と歌詞タブで打っている途中の字を曲に書く (欄は開いたまま。日本語入力の変換中の字は書かない)。欄が見えなくなる・曲を保存する
    /// 操作の前に呼ぶ。曲に書けない間 (焼き込み・書き出し) は何もしない。
    pub(crate) fn write_typed_lyric(&mut self) {
        self.write_lyrics(|_, _| true);
    }

    /// [`Self::write_typed_lyric`] の、曲を描く前に呼ぶもの。進行中の Bounce が焼き終えたクリップには書かない (焼いた音が捨てられる)。
    pub(crate) fn write_typed_lyric_to_render(&mut self) {
        self.write_lyrics(|app, edit| !app.is_baked_and_waiting(edit.clip));
    }

    /// 編集履歴の行 `index` へ動く前に呼ぶ: 打ちかけの字を曲に書いて (取り消した側に残り、やり直せる)、欄を終える。続けると、動いた先の
    /// 本文に書き戻される。やり直す側へ動くなら書かない (書くと、そこが消える)。
    pub(super) fn end_lyric_fields_before_jump(&mut self, index: usize) {
        if self.offline_render_busy() {
            return;
        }
        let typed = self.lyric_edits().find_map(|e| e.typed.clone()).filter(|t| !t.trim().is_empty());
        if index <= self.cur.song_doc.history_current() {
            self.write_typed_lyric();
        } else if let Some(typed) = typed {
            self.ui_ephemeral.status_message = format!("打った歌詞「{typed}」は、やり直したので曲に入れていません");
        }
        let ends = |app: &Self, edit: &LyricEdit| !edit.is_left() && !app.lyric_must_wait(edit.clip);
        if self.cur.peph.lyric_strip.edit.as_ref().is_some_and(|e| ends(self, e)) {
            self.cur.peph.lyric_strip.edit = None;
        }
        let sheet = std::mem::take(&mut self.cur.peph.lyric_sheet);
        let had = sheet.len();
        let kept: Vec<LyricEdit> = sheet.into_iter().filter(|e| !ends(self, e)).collect();
        if kept.len() < had {
            self.cur.peph.lyric_sheet_ended += 1;
        }
        self.cur.peph.lyric_sheet = kept;
    }

    /// 画面を離れる (別のプロジェクトのタブへ移る) ので、欄をすべて閉じる。いま書けない字は、書けるようになってから書く。
    pub(crate) fn leave_lyric_fields(&mut self) {
        self.write_typed_lyric();
        let waits: Vec<ClipKey> = self.lyric_edits().map(|e| e.clip).filter(|clip| self.lyric_must_wait(*clip)).collect();
        for edit in self.cur.peph.lyric_strip.edit.iter_mut().chain(&mut self.cur.peph.lyric_sheet) {
            if edit.typed.is_some() && !edit.is_left() && waits.contains(&edit.clip) {
                edit.leave();
            }
        }
    }

    /// 閉じる前に呼ぶ。打った字があるのに焼き込みの間で書けなければ、焼き込みをやめて書く (閉じれば、どのみち焼き込みは終わる)。
    pub(crate) fn write_lyric_before_closing(&mut self) {
        let typed = self.lyric_edits().any(|e| e.typed.is_some());
        if typed && self.offline_render_busy() && !self.export_or_analysis_busy() {
            self.cancel_glue_bake("打った歌詞を曲に入れるため、Glue の焼き込みを中止しました");
            self.abort_bounce();
        }
        self.write_typed_lyric();
    }

    /// 曲に書けるのを待っていた字を、書けるようになっていれば書いて、欄を閉じる (全部で取り消し 1 回)。`handle_event` の一番外側の終わりから
    /// 呼ぶ: 書いた漢字の読みを聞くのも、それを待つ描画を始めるのも、この後になる。
    pub(crate) fn write_left_lyrics(&mut self) {
        let ready = |app: &Self, edit: &LyricEdit| edit.is_left() && !app.lyric_must_wait(edit.clip);
        if self.lyric_edits().any(|e| ready(self, e)) {
            let gesture = self.cur.song_doc.enter_own_gesture("歌詞編集");
            self.write_lyrics(ready);
            self.cur.song_doc.leave_own_gesture(gesture);
        }
    }

    /// 欄のうち `which` に当たるもので打った字を、曲に書く。待っていた欄は、書いたら閉じる。
    fn write_lyrics(&mut self, which: impl Fn(&Self, &LyricEdit) -> bool) {
        if self.offline_render_busy() {
            return;
        }
        let picked: Vec<bool> = self.lyric_edits().map(|e| e.typed.is_some() && which(self, e)).collect();
        if !picked.contains(&true) {
            return;
        }
        let strip = self.cur.peph.lyric_strip.edit.take();
        let in_strip = strip.is_some();
        let mut edits: Vec<LyricEdit> = strip.into_iter().chain(std::mem::take(&mut self.cur.peph.lyric_sheet)).collect();
        let mut closed = vec![false; edits.len()];
        for i in (0..edits.len()).filter(|i| picked[*i]) {
            let wrote = self.write_typed(&mut edits, i);
            let edit = &edits[i];
            closed[i] = edit.is_left() && !matches!(wrote, Wrote::Refused);
            if let (true, Wrote::Gone, Some(typed)) = (closed[i], wrote, edit.typed.as_ref().filter(|t| !t.trim().is_empty())) {
                self.ui_ephemeral.status_message = format!("打った歌詞「{typed}」は、書く行が無くなったので曲に入れていません");
            }
        }
        for (i, (edit, closed)) in edits.into_iter().zip(closed).enumerate() {
            if closed {
                continue;
            }
            if i == 0 && in_strip {
                self.cur.peph.lyric_strip.edit = Some(edit);
            } else {
                self.cur.peph.lyric_sheet.push(edit);
            }
        }
    }

    /// `edits[i]` で打った文を曲に書き、書いた後の行を指させる。同じ本文のほかの欄も、ずれた分だけ動かす。
    fn write_typed(&mut self, edits: &mut [LyricEdit], i: usize) -> Wrote {
        let edit = &mut edits[i];
        let song = self.cur.song_doc.song();
        let content_of = |song: &Song, clip: ClipKey| song.clip_by_key(clip).map(|c| c.content_id);
        let (Some(typed), Some(c)) = (edit.typed.clone(), midi(song, edit.clip)) else { return Wrote::Gone };
        if c.lyric_text != edit.body && !edit.follow(&c.lyric_text) {
            return Wrote::Gone;
        }
        let (clip, place, content) = (edit.clip, edit.place, content_of(song, edit.clip));
        let (text, wrote) = lyric_lines::retype_line(&edit.body, place, &typed);
        // 変わっていなければ書かない (書くと漢字の読みを聞き直し、読みを待つ書き出しが始まらない)。
        if text != edit.body {
            self.set_clip_lyric_text(clip, text.clone());
        }
        let song = self.cur.song_doc.song();
        // 断られたら、欄が指す行は元のまま。
        if midi(song, clip).is_none_or(|c| c.lyric_text != text) {
            return Wrote::Refused;
        }
        let old = std::mem::replace(&mut edits[i].body, text.clone());
        edits[i].place = wrote;
        edits[i].shown = None;
        // 同じ行を指す欄は動かさない (自分の番で、行の字が変わったと分かる)。
        let line = matches!(place, LinePlace::Line(_)).then_some(place);
        let others = edits.iter_mut().enumerate().filter(|(j, _)| *j != i).map(|(_, e)| e);
        for other in others.filter(|e| e.body == old && Some(e.place) != line && content_of(song, e.clip) == content) {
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
