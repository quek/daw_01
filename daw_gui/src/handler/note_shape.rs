//! handler::note_shape — 選んだノートのストラム / ヒューマナイズ (計算は [`crate::note_shape`]、パネルは
//! `view::note_shape_panel`)。
//!
//! パネルを開いた時点の中身を控え、つまみを動かすたびにそこへ戻してから掛け直す。重なりで切れたノートも、量を戻せば
//! 戻る。開いてから閉じるまでが 1 undo step。

use common::model::{ClipKey, Note};
use common::tempo_map::TempoMap;
use daw_ui_renderer::Rect;

use crate::note_ops::{NoteKey, edit_notes};
use crate::note_shape::{NoteShape, NoteShapeKind, Shapee, has_chord, shaped};
use crate::state::{AppData, EditScope};

/// [`AppEvent::NoteShape`](crate::event::AppEvent::NoteShape) の中身。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoteShapeEvent {
    /// 選んでいるノートを控えて、`anchor` (押したボタン) の下にパネルを開く。
    Open { kind: NoteShapeKind, anchor: Rect },
    /// 控えたノートに掛け直す。
    Set(NoteShape),
    /// 閉じる (いまの形のまま)。
    Close,
}

impl NoteShapeEvent {
    /// 編集履歴のラベル (`AppEvent::undo_label` から委譲される)。
    #[must_use]
    pub fn undo_label(&self) -> &'static str {
        match self {
            Self::Set(NoteShape::Strum { .. }) => "ストラム",
            _ => "ヒューマナイズ",
        }
    }
}

/// 1 つの中身の、開いた時点の控え。
#[derive(Debug, Clone)]
struct Before {
    clip: ClipKey,
    /// 中身のノート全部。
    notes: Vec<Note>,
    picked: Vec<Shapee>,
    /// 最後に掛けた後の中身。いまの中身と違っていれば、ほかの編集か undo が挟まっていて、控えはもう使えない。
    after: Vec<Note>,
}

/// 開いているパネル。
#[derive(Debug, Clone)]
pub struct NoteShapeSession {
    pub anchor: Rect,
    pub shape: NoteShape,
    keys: Vec<NoteKey>,
    before: Vec<Before>,
    /// 最初に掛けた編集の undo step。
    step: Option<EditScope>,
}

impl AppData {
    pub(crate) fn handle_note_shape_event(&mut self, ev: NoteShapeEvent) {
        match ev {
            NoteShapeEvent::Open { kind, anchor } => self.open_note_shape(kind, anchor),
            NoteShapeEvent::Set(shape) => self.set_note_shape(shape),
            NoteShapeEvent::Close => self.cur.peph.note_shape = None,
        }
    }

    /// 開いているパネル。控えたノートがほかの操作で変わっていれば `None`。曲の印 (`content_mark`) では見ない — 掛けた後に
    /// 口パクが作り直されるだけでも変わる。
    #[must_use]
    pub fn note_shape_session(&self) -> Option<&NoteShapeSession> {
        let untouched = |s: &&NoteShapeSession| s.before.iter().all(|b| self.notes_of(b.clip) == b.after);
        self.cur.peph.note_shape.as_ref().filter(untouched)
    }

    fn open_note_shape(&mut self, kind: NoteShapeKind, anchor: Rect) {
        let pick = |n: &crate::note_ops::NoteRef<'_>| {
            (n.key, Shapee { note: n.note.clone(), origin: n.origin, window: n.clip.content_window() })
        };
        let picked: Vec<(NoteKey, Shapee)> = self.selected_notes().filter(|n| !n.is_hidden()).map(|n| pick(&n)).collect();
        let keys = picked.iter().map(|(key, _)| *key).collect();
        let mut before = Vec::new();
        self.for_each_note_clip_group(picked, |app, clip, items| {
            let picked = items.into_iter().map(|(_, n)| n).collect();
            let notes = app.notes_of(clip).to_vec();
            before.push(Before { clip, after: notes.clone(), notes, picked });
        });
        let (name, shape) = match kind {
            NoteShapeKind::Strum => ("Strum", NoteShape::Strum { step_ms: 0, from_top: false }),
            NoteShapeKind::Humanize => {
                ("Humanize", NoteShape::Humanize { timing_ms: 0, velocity: 0, seed: common::model::fresh_nonzero_id() })
            }
        };
        let refusal = if before.is_empty() {
            Some("ノートを選んでください")
        } else if kind == NoteShapeKind::Strum && !before.iter().any(|b| has_chord(&b.picked)) {
            Some("選んだノートに、同時に鳴る音がありません")
        } else {
            None
        };
        if let Some(why) = refusal {
            self.ui_ephemeral.status_message = format!("{name}: {why}");
            return;
        }
        self.cur.peph.note_shape = Some(NoteShapeSession { anchor, shape, keys, before, step: None });
    }

    fn set_note_shape(&mut self, shape: NoteShape) {
        if self.note_shape_session().is_none() {
            self.cur.peph.note_shape = None;
            return;
        }
        // つまみを止めて押している間も同じ値が届き続ける。曲を書き換え直さない。
        let Some(mut session) = self.cur.peph.note_shape.take_if(|s| s.shape != shape) else { return };
        session.shape = shape;
        if let Some(step) = session.step {
            self.cur.song_doc.rejoin_step(step);
        }
        // まだ何も掛けていなければ、量 0 では履歴を積まない。
        if session.step.is_some() || !shape.is_neutral() {
            let tempo = TempoMap::from_song(self.cur.song_doc.song());
            for b in &session.before {
                let after = shaped(&b.picked, shape, &tempo).into_iter().map(|n| (n.id, n));
                self.rewrite_clip_notes(b.clip, |notes| {
                    notes.clone_from(&b.notes);
                    Some(edit_notes(notes, after, |n, new| *n = new))
                });
            }
            for b in &mut session.before {
                b.after = self.notes_of(b.clip).to_vec();
            }
            // 選択は範囲なので、ずれた端に合わせて広げると隣のノートまで入る。範囲から出た音があるときだけ取り直す。
            let selected = self.selected_note_ids();
            if !session.keys.iter().all(|key| selected.contains(key)) {
                self.set_note_selection(&session.keys);
            }
            session.step = Some(self.cur.song_doc.event_scope());
        }
        self.cur.peph.note_shape = Some(session);
    }
}
