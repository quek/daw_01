//! handler::note_reverse — ノートの並びを時間の向きで裏返す (クリップの右クリックの「逆再生」/ ピアノロールの「逆再生」)。
//!
//! 変えるのは始まりだけで、高さ・長さ・強さはそのまま。窓の端で切れて鳴るノートは、聞こえる長さに揃える (裏返した先で、隠れて
//! いた尻が鳴り出さないように)。もう一度裏返すと、聞こえ方が元に戻る。歌詞の本文は変えず、新しい並びに前から流れる。

use common::model::{Clip, ClipKey, Note, NoteSource, NoteWant, same_beat};

use crate::note_ops::{NotePlacement, NoteRef, PlaceKind};
use crate::state::AppData;

/// `clip` で聞こえるノート `n` の長さ。鳴らない (窓の外で始まる) ノートは、書いてある長さ。
fn heard_len(clip: &Clip, n: &Note) -> f64 {
    clip.windowed_note_len(n).unwrap_or(n.duration_beats)
}

impl AppData {
    /// クリップの右クリックの「逆再生」。MIDI なら、窓の中で鳴るノート全部を窓の中で裏返す。
    pub(crate) fn toggle_clip_reversed(&mut self, key: ClipKey) {
        let song = self.cur.song_doc.song();
        let Some(clip) = song.clip_by_key(key) else { return };
        if song.clip_contents.get(&clip.content_id).and_then(|c| c.notes()).is_none() {
            let reversed = self.is_clip_audio_event_reversed(key);
            return self.set_clip_audio_event_reversed(&[key], !reversed);
        }
        let (lo, hi) = clip.content_window();
        let flip = |n: NoteRef<'_>| {
            let len = heard_len(clip, n.note);
            let start = lo + hi - n.note.start_beat - len;
            let same = same_beat(start, n.note.start_beat) && same_beat(len, n.note.duration_beats);
            (!same).then_some((n.note.id, (start, len)))
        };
        let flips: Vec<(u32, (f64, f64))> =
            NoteRef::in_clip(song, key).filter(|n| !n.is_hidden()).filter_map(flip).collect();
        if flips.is_empty() {
            self.ui_ephemeral.status_message = "逆再生: 並びの変わるノートがありません".into();
            return;
        }
        self.keep_note_selection(|app| {
            app.edit_clip_notes(key, flips, |n, (start, len)| (n.start_beat, n.duration_beats) = (start, len));
        });
    }

    /// ピアノロールの「逆再生」: 選んだノートを、選んでいる範囲の中で裏返す (範囲からはみ出すノートがあれば、それを含む所まで)。
    /// 範囲は選んだまま残る。クリップをまたぐ範囲では、ノートは落ちた所のクリップのものになる (動かすときと同じ)。
    pub(crate) fn reverse_selected_notes(&mut self) {
        let notes: Vec<(f64, f64, NoteRef<'_>)> = self
            .editable_selected_notes()
            .into_iter()
            .map(|n| (n.origin + n.note.start_beat, heard_len(n.clip, n.note), n))
            .collect();
        let Some(sel) = self.cur.selection.time.clone().filter(|_| !notes.is_empty()) else {
            self.ui_ephemeral.status_message = "逆再生: 編集できるノートを選んでください".into();
            return;
        };
        let lo = notes.iter().fold(sel.start_beat, |lo, n| lo.min(n.0));
        let hi = notes.iter().fold(sel.end_beat, |hi, n| hi.max(n.0 + n.1));
        let want = |&(start, len, n): &(f64, f64, NoteRef<'_>)| NoteWant {
            source: NoteSource::Move(n.key),
            start: lo + hi - start - len,
            len: Some(len),
            pitch: n.note.pitch,
        };
        // 高さは変えないので、Snap on Draw のスケールへ寄せない。
        let placement = NotePlacement { kind: PlaceKind::Move, wants: notes.iter().map(want).collect(), alt: true };
        if self.place_notes(&placement).is_empty() {
            return;
        }
        // 頭と尻の空きも範囲のうち。ノートに合わせて縮めると、もう一度押しても元の位置へ戻らない。
        if let Some(mut range) = self.cur.selection.time.clone() {
            range.extend(lo, hi, sel.lanes);
            self.set_note_range(Some(range));
        }
    }
}

#[cfg(test)]
mod tests {
    use common::model::{Clip, ClipContent, ClipKey, MidiContent, Note, Track};

    use crate::app::{AppData, AppEvent};
    use crate::note_ops::NoteKey;

    const A: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
    const B: ClipKey = ClipKey { track_id: 1, clip_id: 2 };

    /// 曲の拍 4..8 のクリップ A (中身の 1..5 を見せる) と、続く 8..12 のクリップ B。A のノートは `(id, 中身の拍, 長さ)`。
    fn app(notes: &[(u32, f64, f64)]) -> AppData {
        let mut app = crate::test_support::headless_app();
        let notes = notes.iter().map(|&(id, start_beat, duration_beats)| Note {
            id,
            start_beat,
            duration_beats,
            pitch: 60 + id as u8,
            velocity: 10 * id as u8,
            ..Note::default()
        });
        let midi = |notes| ClipContent::Midi(MidiContent { notes, next_note_id: 9, lyric_text: "あいう".into(), ..MidiContent::default() });
        let (a, b) = (midi(notes.collect()), midi(Vec::new()));
        app.edit_song(move |song| {
            song.tracks.clear();
            song.clip_contents.insert(101, a);
            song.clip_contents.insert(102, b);
            let clip = |id, start_beat, content_offset_beats, content_id| Clip {
                id,
                start_beat,
                length_beats: 4.0,
                content_offset_beats,
                content_id,
                ..Clip::default()
            };
            let clips = vec![clip(1, 4.0, 1.0, 101), clip(2, 8.0, 0.0, 102)];
            song.tracks.push(Track { id: 1, clips, next_clip_id: 3, ..Track::default() });
        });
        app.handle_event(AppEvent::SelectClip { target: A, additive: false });
        app.handle_event(AppEvent::SelectClip { target: B, additive: true });
        app
    }

    /// クリップ `key` のノート `(id, 曲の拍, 長さ, 強さ)`、id 順。
    fn notes(app: &AppData, key: ClipKey) -> Vec<(u32, f64, f64, u8)> {
        let song = app.cur.song_doc.song();
        let clip = song.clip_by_key(key).expect("clip");
        let at = |n: &Note| (n.id, clip.content_to_song_beat(n.start_beat), n.duration_beats, n.velocity);
        let mut out: Vec<_> = song.clip_notes(clip).iter().map(at).collect();
        out.sort_by_key(|n| n.0);
        out
    }

    /// 窓の中で裏返り、隠れたノートは動かない。窓の端で切れるノートは聞こえる長さになる。2 回で戻り、歌詞の本文は変わらない。
    #[test]
    fn クリップの逆再生は窓の中で裏返し_2_回で戻る() {
        let mut app = app(&[(1, 0.0, 0.5), (2, 1.0, 1.0), (3, 2.5, 0.5), (4, 4.5, 2.0)]);
        let depth = app.cur.song_doc.undo_depth();
        app.handle_event(AppEvent::ToggleClipReversed(A));
        assert_eq!(notes(&app, A), [(1, 3.0, 0.5, 10), (2, 7.0, 1.0, 20), (3, 6.0, 0.5, 30), (4, 4.0, 0.5, 40)]);
        assert_eq!(app.cur.song_doc.undo_depth(), depth + 1);
        app.handle_event(AppEvent::ToggleClipReversed(A));
        assert_eq!(notes(&app, A), [(1, 3.0, 0.5, 10), (2, 4.0, 1.0, 20), (3, 5.5, 0.5, 30), (4, 7.5, 0.5, 40)]);
        let Some(ClipContent::Midi(m)) = app.cur.song_doc.song().clip_contents.get(&101) else { panic!() };
        assert_eq!(m.lyric_text, "あいう");
    }

    /// 選んだノートだけが、範囲 (頭の空きも含む) の中で裏返る。範囲は残るので、もう一度押すと戻る。
    #[test]
    fn 選んだノートは範囲の中で裏返り_もう一度で戻る() {
        let mut app = app(&[(1, 1.0, 0.5), (2, 2.0, 0.5), (3, 4.0, 0.5)]);
        let before = notes(&app, A);
        // 4.5..7 の範囲 = 2 (曲の 5) だけ。
        app.set_pianoroll_rect_selection(4.5, 7.0, 0, 127);
        app.handle_event(AppEvent::ReverseSelectedNotes);
        assert_eq!(notes(&app, A), [before[0], (2, 6.0, 0.5, 20), before[2]]);
        app.handle_event(AppEvent::ReverseSelectedNotes);
        assert_eq!(notes(&app, A), before);
    }

    /// 隣のクリップまでの範囲なら、そのクリップへ移り、もう一度で戻る。選んでいなければ何も変えず、理由を出す。
    #[test]
    fn 範囲が隣のクリップに掛かれば_そちらへ移る() {
        let mut app = app(&[(1, 1.0, 1.0)]);
        app.set_pianoroll_rect_selection(4.0, 12.0, 0, 127);
        app.handle_event(AppEvent::ReverseSelectedNotes);
        assert!(notes(&app, A).is_empty());
        let b = notes(&app, B);
        assert_eq!((b.len(), b[0].1, b[0].2), (1, 11.0, 1.0));
        assert_eq!(app.selected_note_ids(), [NoteKey { clip: B, note: b[0].0 }], "移った先で選んだまま");
        app.handle_event(AppEvent::ReverseSelectedNotes);
        assert!(notes(&app, B).is_empty());
        let a = notes(&app, A);
        assert_eq!((a.len(), a[0].1, a[0].2), (1, 4.0, 1.0));

        app.set_note_selection(&[]);
        let depth = app.cur.song_doc.undo_depth();
        app.handle_event(AppEvent::ReverseSelectedNotes);
        assert_eq!(app.cur.song_doc.undo_depth(), depth);
        assert!(app.ui_ephemeral.status_message.contains("選んでください"));
    }
}
