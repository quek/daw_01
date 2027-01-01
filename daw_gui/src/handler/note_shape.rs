//! handler::note_shape — 選んだノートのストラム / ヒューマナイズ (計算は [`crate::note_shape`]、パネルは
//! `view::note_shape_panel`)。
//!
//! 書くのはノートの鳴るときのずれだけ。パネルはいまの量をノートから読むので、開いたまま Ctrl+Z を押しても食い違わない。
//! 開いてから閉じるまでが 1 undo step。

use std::collections::{HashMap, HashSet};

use common::automation::SongTempoCurve;
use common::model::{ClipKey, NoteFeel};
use daw_ui_renderer::Rect;

use crate::note_ops::{NoteKey, NoteRef};
use crate::note_shape::{NoteShape, NoteShapeKind, Scatter, Shapee, can_strum, fresh_scatter, humanize_of, scatter_of, shaped, strum_of};
use crate::state::{AppData, EditScope};

/// [`AppEvent::NoteShape`](crate::event::AppEvent::NoteShape) の中身。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoteShapeEvent {
    /// 選んでいるノートを相手に、`anchor` (押したボタン) の下にパネルを開く。
    Open { kind: NoteShapeKind, anchor: Rect },
    /// 掛け直す。
    Set(NoteShape),
    /// ヒューマナイズの散り方を、量はそのままで振り直す。
    Reroll,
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

/// 開いているパネル。
#[derive(Debug, Clone)]
pub struct NoteShapeSession {
    anchor: Rect,
    kind: NoteShapeKind,
    /// 相手のノートと、その散らし方。
    picks: Vec<(NoteKey, Scatter)>,
    /// `picks` の散らし方が合っている、ノートのずれ。食い違ったら (Ctrl+Z など)、ノートから読み直す。
    seen: Vec<NoteFeel>,
    /// 量 0 の間の、ストラムの向き。
    from_top: bool,
    /// 最初に掛けた編集の undo step。
    step: Option<EditScope>,
}

impl AppData {
    pub(crate) fn handle_note_shape_event(&mut self, ev: NoteShapeEvent) {
        match ev {
            NoteShapeEvent::Open { kind, anchor } => self.open_note_shape(kind, anchor),
            NoteShapeEvent::Set(shape) => self.set_note_shape(shape, false),
            NoteShapeEvent::Reroll => {
                if let Some((_, shape)) = self.note_shape_panel() {
                    self.set_note_shape(shape, true);
                }
            }
            NoteShapeEvent::Close => self.cur.peph.note_shape = None,
        }
    }

    /// 開いているパネルの `(置く所の目安, いまの掛け方)`。相手のノートが無くなっていれば `None`。
    #[must_use]
    pub fn note_shape_panel(&self) -> Option<(Rect, NoteShape)> {
        let session = self.cur.peph.note_shape.as_ref()?;
        let notes = self.shapees(session.picks.iter().map(|p| p.0));
        if notes.is_empty() {
            return None;
        }
        let shape = match session.kind {
            NoteShapeKind::Strum => {
                let (step_ms, from_top) = strum_of(&notes).unwrap_or((0, session.from_top));
                NoteShape::Strum { step_ms, from_top }
            }
            NoteShapeKind::Humanize => {
                let (timing_ms, velocity) = humanize_of(&notes);
                NoteShape::Humanize { timing_ms, velocity }
            }
        };
        Some((session.anchor, shape))
    }

    /// 書き換えられるノートだけを、リンクしたクリップの両方で選ばれていても 1 回ずつ。
    fn shapees(&self, keys: impl Iterator<Item = NoteKey>) -> Vec<Shapee> {
        let tempo = SongTempoCurve::of(self.cur.song_doc.song());
        let mut seen = HashSet::new();
        self.resolve_note_entries(&self.shown_pianoroll_clips(), keys.map(|key| (key, ())))
            .iter()
            .filter(|e| seen.insert((e.rep, e.at.note.id)))
            .map(|e| shapee(&tempo, e.rep, &e.at))
            .collect()
    }

    fn open_note_shape(&mut self, kind: NoteShapeKind, anchor: Rect) {
        let notes = self.shapees(self.selected_notes().filter(|n| !n.is_hidden()).map(|n| n.key));
        let refusal = if notes.is_empty() {
            Some("ノートを選んでください")
        } else if kind == NoteShapeKind::Strum && !can_strum(&notes) {
            Some("選んだノートに、同時に始まる音がありません")
        } else {
            None
        };
        if let Some(why) = refusal {
            let name = if kind == NoteShapeKind::Strum { "Strum" } else { "Humanize" };
            self.ui_ephemeral.status_message = format!("{name}: {why}");
            return;
        }
        let picks = notes.iter().map(|n| n.key).zip(scatter_of(common::model::fresh_nonzero_id(), &notes)).collect();
        let seen = notes.iter().map(|n| n.feel).collect();
        self.cur.peph.note_shape = Some(NoteShapeSession { anchor, kind, picks, seen, from_top: false, step: None });
    }

    /// 掛け直す。`reroll` = 散らし方を新しく振る。
    fn set_note_shape(&mut self, shape: NoteShape, reroll: bool) {
        let Some(mut session) = self.cur.peph.note_shape.take() else { return };
        if let NoteShape::Strum { from_top, .. } = shape {
            session.from_top = from_top;
        }
        let notes = self.shapees(session.picks.iter().map(|p| p.0));
        let seed = common::model::fresh_nonzero_id();
        let scatter: Vec<Scatter> = if reroll {
            fresh_scatter(seed, &notes)
        } else if notes.iter().map(|n| n.feel).eq(session.seen.iter().copied()) {
            session.picks.iter().map(|p| p.1).collect()
        } else {
            scatter_of(seed, &notes)
        };
        let after = shaped(&notes, &scatter, shape);
        session.picks = notes.iter().map(|n| n.key).zip(scatter).collect();
        // 変わらない値では曲を書かない (つまみを止めて押している間も、同じ値が届き続ける)。
        let mut edits: HashMap<ClipKey, HashMap<u32, NoteFeel>> = HashMap::new();
        for (n, feel) in notes.iter().zip(&after).filter(|(n, feel)| n.feel != **feel) {
            edits.entry(n.key.clip).or_default().insert(n.key.note, *feel);
        }
        session.seen = after;
        if !edits.is_empty() {
            if let Some(step) = session.step {
                self.cur.song_doc.rejoin_step(step);
            }
            for (clip, feels) in edits {
                // 書いた位置は動かないので、重なりは解消しない (勝者なし)。
                self.rewrite_clip_notes(clip, |notes| {
                    for n in notes.iter_mut() {
                        n.feel = feels.get(&n.id).copied().unwrap_or(n.feel);
                    }
                    Some(Vec::new())
                });
            }
            session.step = Some(self.cur.song_doc.event_scope());
        }
        self.cur.peph.note_shape = Some(session);
    }
}

fn shapee(tempo: &SongTempoCurve<'_>, clip: ClipKey, n: &NoteRef<'_>) -> Shapee {
    let bpm = f64::from(tempo.at(n.origin + n.note.start_beat).max(1.0));
    let key = NoteKey { clip, note: n.note.id };
    Shapee { key, pitch: n.note.pitch, start: n.note.start_beat, beats_per_ms: bpm / 60_000.0, feel: n.note.feel }
}
