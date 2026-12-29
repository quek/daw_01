//! 歌詞の本文 → ノートのかな歌詞 (`docs/plan_daw_screen_mv.md` P5)。対応の規則は `common::lyric_text`。

use common::model::{ClipContent, MidiContent, Song};

use crate::app::{AppData, AppEvent, ClipKey};
use crate::event_lyrics::LyricEvent;

impl AppData {
    pub(crate) fn handle_lyric_event(&mut self, ev: LyricEvent) {
        match ev {
            LyricEvent::SetClipText { clip, text } => self.set_clip_lyric_text(clip, text),
            LyricEvent::ReadingsLoaded { readings, queried, answered, .. } => self.apply_lyric_readings(&readings, &queried, answered),
            LyricEvent::SetSubtitleTrack { clips, track } => {
                for clip in clips {
                    self.mutate_clip_text(clip, |t| t.lyric_track = track);
                }
            }
        }
    }

    /// クリップ `clip` の本文を `text` にして流し込む。読みの分からない漢字があれば VOICEVOX に聞く
    /// (届いたら [`Self::apply_lyric_readings`] が流し込み直す)。ロック中トラックは変えない。
    fn set_clip_lyric_text(&mut self, clip: ClipKey, text: String) {
        if self.reject_write_if_pianoroll_locked(clip) {
            return;
        }
        self.edit_song_checked(|song| {
            midi_content_mut(song, clip).is_some_and(|c| common::lyric_text::set_text(c, text))
        });
        self.request_lyric_readings();
    }

    /// 本文に読みの分からない漢字があれば、まだ聞いていないものを VOICEVOX に聞く (background thread)。
    pub(crate) fn request_lyric_readings(&mut self) {
        let song = self.cur.song_doc.song();
        let mut queries: Vec<common::lyric_text::ReadingQuery> = Vec::new();
        for c in song.clip_contents.values().filter_map(|c| match c {
            common::model::ClipContent::Midi(m) if !m.lyric_text.is_empty() => Some(m),
            _ => None,
        }) {
            for q in common::lyric_text::missing_readings(&c.lyric_text, &c.lyric_readings) {
                let asking = self.voicevox.lyric_reading_inflight.get(&q.surface).is_some_and(|t| t.elapsed() < crate::state::voicevox::LYRIC_READING_RETRY);
                // ほかのタブが聞いている漢字は、答えがそのタブにだけ届くので、済んだら聞く (答えは手元に残っていて、すぐ返る)。
                self.cur.pvv.lyric_readings_due |= asking;
                if !asking && !queries.iter().any(|o| o.surface == q.surface) {
                    queries.push(q);
                }
            }
        }
        if queries.is_empty() {
            return;
        }
        tracing::info!(count = queries.len(), "lyric: VOICEVOX に読みを聞く");
        self.ensure_voicevox_engine();
        let now = std::time::Instant::now();
        self.voicevox.lyric_reading_inflight.extend(queries.iter().map(|q| (q.surface.clone(), now)));
        let queried: Vec<String> = queries.iter().map(|q| q.surface.clone()).collect();
        let proxy = self.ipc.event_proxy.clone();
        let project = self.pk();
        std::thread::spawn(move || {
            crate::voicevox_engine::wait_until_ready(|| true);
            let client = crate::voicevox_client::VoicevoxClient::open();
            let mut answered = true;
            let readings = queries
                .iter()
                .filter_map(|q| match client.reading(&q.text()) {
                    Ok(r) => r.map(|r| (q.surface.clone(), q.strip(&r))),
                    Err(e) => {
                        tracing::warn!(error = ?e, text = %q.text(), "VOICEVOX reading query failed");
                        answered = false;
                        None
                    }
                })
                .collect();
            proxy.send(AppEvent::Lyrics(LyricEvent::ReadingsLoaded { project, readings, queried, answered }));
        });
    }

    /// 聞けていない読みを、聞けるようになったら聞く。`handle_event` の一番外側の終わりから呼ぶ。待つのは、曲に書けない間
    /// (書き出し / 焼き込み)、ほかの問い合わせの答えを待つ間、エンジンが応答しない間 (声の一覧か歌の合成が通れば明ける)。
    /// エンジンが断った漢字は、同じことを聞いても断られるので、歌詞を直す・取り消す・曲を開き直すまで聞かない。
    pub(crate) fn resume_lyric_readings(&mut self) {
        let waits = self.voicevox.lyric_engine_silent || self.voicevox.lyric_readings_asked() > 0 || self.offline_render_busy();
        if self.cur.pvv.lyric_readings_due && !waits {
            self.cur.pvv.lyric_readings_due = false;
            self.request_lyric_readings();
        }
    }

    /// 届いた読みを、その漢字を使っている本文の表に入れて流し込み直す。聞いたもの (`queried`、読めなかった
    /// ものも) は問い合わせ中から外す。
    ///
    /// 読みは本文から決まるので、取り消しの段にせず、履歴の中の曲にも書く (段にすると、取り消しで読みが消え、聞き直すとやり直しが
    /// 消える)。手で入れたかなを替えるときだけは、元のかなへ戻せるよう 1 段積む (やり直しが残っていれば、替えない)。
    fn apply_lyric_readings(&mut self, readings: &[(String, String)], queried: &[String], answered: bool) {
        tracing::info!(count = readings.len(), asked = queried.len(), "lyric: 読みが届いた");
        for surface in queried {
            self.voicevox.lyric_reading_inflight.remove(surface);
        }
        self.voicevox.lyric_engine_silent = !answered;
        let locked = self.offline_render_busy();
        self.cur.pvv.lyric_readings_due |= !answered || locked;
        if readings.is_empty() || locked {
            return;
        }
        let add = |content: &mut MidiContent, keep_written| common::lyric_text::add_readings(content, readings, keep_written);
        let replaces = |content: &MidiContent| {
            let (mut kept, mut replaced) = (content.clone(), content.clone());
            add(&mut kept, true);
            add(&mut replaced, false);
            kept != replaced
        };
        let mut contents = self.cur.song_doc.song().clip_contents.values();
        if !self.cur.song_doc.can_redo() && contents.any(|c| matches!(c, ClipContent::Midi(m) if replaces(m))) {
            self.edit_midi_contents_during_nudge(true, |content| add(content, false));
        }
        self.edit_midi_contents_during_nudge(false, |content| add(content, true));
    }
}

/// クリップ `clip` の MIDI の中身。
pub(crate) fn midi_content_mut(song: &mut Song, clip: ClipKey) -> Option<&mut common::model::MidiContent> {
    let content_id = song.clip_by_key(clip)?.content_id;
    song.clip_contents.get_mut(&content_id)?.midi_mut()
}

#[cfg(test)]
mod tests {
    use common::model::{Clip, ClipKey, Note, NoteSource, NoteWant, Track};

    use super::*;
    use crate::app::{NoteKey, NotePlacement};
    use crate::event::NudgeStep;
    use crate::event_split::{SplitAt, SplitJoinEvent, SplitSurface};
    use crate::note_ops::PlaceKind;

    const A: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
    const B: ClipKey = ClipKey { track_id: 1, clip_id: 2 };

    /// 1 拍ずつのノートに本文を流し込んだ中身。
    fn sung(text: &str, notes: u32, pitch: u8) -> ClipContent {
        let note = |id: u32| Note { id, start_beat: f64::from(id - 1), duration_beats: 1.0, pitch, ..Note::default() };
        let mut content = MidiContent {
            notes: (1..=notes).map(note).collect(),
            next_note_id: notes + 1,
            lyric_text: text.into(),
            ..MidiContent::default()
        };
        common::lyric_text::apply(&mut content);
        ClipContent::Midi(content)
    }

    /// 曲の 0 拍と 8 拍に、8 拍のクリップ A (高さ 60) と B (高さ 62) を並べて開く。
    fn app_with(a: ClipContent, b: ClipContent) -> AppData {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            song.tracks.clear();
            song.clip_contents.insert(101, a);
            song.clip_contents.insert(102, b);
            let clip = |id, start_beat, content_id| Clip { id, start_beat, length_beats: 8.0, content_id, ..Clip::default() };
            song.tracks.push(Track { id: 1, clips: vec![clip(1, 0.0, 101), clip(2, 8.0, 102)], next_clip_id: 3, ..Track::default() });
        });
        app.handle_event(AppEvent::SetClipSelection(vec![A, B]));
        app
    }

    /// クリップの本文と、時刻順のノートのかな (`_` = 無い)。
    fn lyrics(app: &AppData, key: ClipKey) -> (String, String) {
        let song = app.cur.song_doc.song();
        let ClipContent::Midi(c) = &song.clip_contents[&song.clip_by_key(key).unwrap().content_id] else { panic!("midi") };
        let mut notes: Vec<&Note> = c.notes.iter().collect();
        notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        (c.lyric_text.clone(), notes.iter().map(|n| n.lyric.as_deref().unwrap_or("_")).collect::<Vec<_>>().join("・"))
    }

    fn note(clip: ClipKey, note: u32) -> NoteKey {
        NoteKey { clip, note }
    }

    fn sakura() -> AppData {
        app_with(sung("さくら", 3, 60), sung("うみ", 2, 62))
    }

    /// ピアノロールの E を、曲の拍 `at` で押す。
    fn split(app: &mut AppData, at: f64) {
        app.cur.peph.pianoroll_hover_beat_song_raw = Some(at);
        app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Split { surface: SplitSurface::Notes, at: SplitAt::Cursor { snap: false } }));
    }

    fn pair(text: &str, kana: &str) -> (String, String) {
        (text.into(), kana.into())
    }

    /// 同じクリップの中でノートを消す・描く・動かす・結合しても本文は変わらず、かなが前から流し直される。取り消し 1 回で両方戻る。
    #[test]
    fn 同じクリップの中の操作は本文を変えず_かなを流し直す() {
        type Edit = (&'static str, &'static str, fn(&mut AppData));
        let edits: [Edit; 7] = [
            ("消す", "さ・く", |app| app.handle_event(AppEvent::DeleteNotes(vec![note(A, 2)]))),
            // 押し出された最後のノートは本文が足りずに余り、今のかなのまま。
            ("描く", "さ・く・ら・ら", |app| app.handle_event(AppEvent::PlaceNotes(NotePlacement::drawing(A, 1.5, 0.25, 64, false)))),
            ("動かす", "さ・く・ら", |app| app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(note(A, 1), 3.0, 60)])))),
            ("上書きで消す", "さ・く", |app| app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(note(A, 3), 1.0, 60)])))),
            ("割る", "さ・く・ら・ら", |app| split(app, 0.5)),
            ("ステップ入力", "さ・く・ら・ら", |app| {
                app.handle_event(AppEvent::SetClipSelection(vec![A]));
                (app.cur.recording.step_size_beats, app.cur.recording.step_cursor) = (0.25, Some((A, 1.5)));
                app.step_input_note_on(64, 100);
            }),
            ("結合", "さ・く", |app| {
                app.handle_event(AppEvent::SetNoteSelection(vec![note(A, 1), note(A, 2)]));
                app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Notes }));
            }),
        ];
        for (what, kana, edit) in edits {
            let mut app = sakura();
            let depth = app.cur.song_doc.history_current();
            edit(&mut app);
            assert_eq!(lyrics(&app, A), pair("さくら", kana), "{what}");
            assert_eq!(app.cur.song_doc.history_current(), depth + 1, "{what}: 取り消しは 1 段");
            app.cur.song_doc.undo();
            assert_eq!(lyrics(&app, A), pair("さくら", "さ・く・ら"), "{what}: 取り消し");
        }
    }

    /// 割って結合で戻すと、かなも戻る。クリップの分割で切れたノートも同じ。本文の無いクリップの後ろの片は「ー」、本文に手で書いた
    /// 「ー」は伸ばす音のまま。
    #[test]
    fn 割った片も本文を前から歌う() {
        let mut app = sakura();
        split(&mut app, 0.5);
        let tail = {
            let song = app.cur.song_doc.song();
            let notes = song.clip_notes(song.clip_by_key(A).unwrap());
            notes.iter().find(|n| n.start_beat == 0.5).unwrap().id
        };
        app.handle_event(AppEvent::SetNoteSelection(vec![note(A, 1), note(A, tail)]));
        app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Notes }));
        assert_eq!(lyrics(&app, A), pair("さくら", "さ・く・ら"));

        let mut app = sakura();
        app.edit_song(|song| song.split_clips(&[(A, vec![0.5])]));
        assert_eq!(lyrics(&app, A), pair("さくら", "さ・く・ら・ら"), "クリップの分割");

        let mut plain = sung("", 2, 60);
        plain.midi_mut().unwrap().notes[0].lyric = Some("ど".into());
        let mut app = app_with(plain, sung("うみ", 2, 62));
        split(&mut app, 0.5);
        assert_eq!(lyrics(&app, A), pair("", "ど・ー・_"));

        let mut app = app_with(sung("さーら", 3, 60), sung("うみ", 2, 62));
        assert_eq!(lyrics(&app, A), pair("さーら", "さ・ー・ら"));
        app.handle_event(AppEvent::DeleteNotes(vec![note(A, 1)]));
        assert_eq!(lyrics(&app, A), pair("さーら", "さ・ー"));
    }

    /// 受け持つ字の変わらないノートの、手で直したかなは、関係の無い編集で本文の字に戻らない。
    #[test]
    fn 手で直したかなは_ほかの編集で戻らない() {
        let mut app = sakura();
        app.handle_event(AppEvent::SetNoteLyrics(vec![(note(A, 1), Some("しゃら".into()))]));
        app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(note(A, 1), 0.0, 65)])));
        app.handle_event(AppEvent::DeleteNotes(vec![note(A, 2)]));
        assert_eq!(lyrics(&app, A), pair("さくら", "しゃら・く"));

        // 本文のほかの行を直しても戻らない (L で空にしたノートも、空のまま)。受け持つ字が変われば、その字になる。
        let write = |app: &mut AppData, text: &str| app.handle_event(AppEvent::Lyrics(LyricEvent::SetClipText { clip: A, text: text.into() }));
        let mut app = app_with(sung("さくら\nうみ", 5, 60), sung("", 0, 62));
        app.handle_event(AppEvent::SetNoteLyrics(vec![(note(A, 1), Some("しゃら".into())), (note(A, 4), None)]));
        write(&mut app, "さくら\nうめ");
        assert_eq!(lyrics(&app, A), pair("さくら\nうめ", "しゃら・く・ら・_・め"));
        write(&mut app, "さけ\nうめ");
        assert_eq!(lyrics(&app, A), pair("さけ\nうめ", "しゃら・け・う・め・め"), "後ろは 1 つずつ前へ");
        write(&mut app, "");
        write(&mut app, "さくら\nうみ");
        assert_eq!(lyrics(&app, A), pair("さくら\nうみ", "さ・く・ら・う・み"), "本文を入れ直せば、全部その字になる");

        // 直した字で隣の「う」の歌い方が変わったら、隣のかなも変わる。
        let mut spoken = sung("そうだ", 3, 60);
        spoken.midi_mut().unwrap().lyric_readings.insert("そうだ".into(), "そおだ".into());
        common::lyric_text::apply(spoken.midi_mut().unwrap());
        let mut app = app_with(spoken, sung("", 0, 62));
        assert_eq!(lyrics(&app, A), pair("そうだ", "そ・お・だ"), "前提");
        app.handle_event(AppEvent::SetNoteLyrics(vec![(note(A, 1), Some("か".into()))]));
        assert_eq!(lyrics(&app, A), pair("かうだ", "か・う・だ"));

        // 漢字の読みが届いても、その読みと関係の無いノートは戻らない。続けて動かして隣へ移っている途中でも同じ。
        for away in [0, 1] {
            let mut app = app_with(sung("さく雪", 4, 60), sung("", 0, 62));
            app.handle_event(AppEvent::SetNoteLyrics(vec![(note(A, 1), Some("しゃら".into()))]));
            app.handle_event(AppEvent::SetNoteSelection(vec![note(A, 1)]));
            let press = |app: &mut AppData, steps| app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Bar, steps });
            press(&mut app, 2 * away);
            let readings = LyricEvent::ReadingsLoaded { project: app.pk(), readings: vec![pair("雪", "ゆき")], queried: vec!["雪".into()], answered: true };
            app.handle_event(AppEvent::Lyrics(readings));
            press(&mut app, away);
            if away == 1 {
                assert_eq!(lyrics(&app, B), pair("", "しゃら"));
                press(&mut app, -3);
            }
            assert_eq!(lyrics(&app, A), pair("さく雪", "しゃら・く・ゆ・き"), "{away}");
        }
    }

    /// 写しと貼り付けは、別のクリップへ入れても本文を変えない (歌詞が原本で、そこへノートを足したのと同じ)。写したノートは先の本文を
    /// 前から歌い、本文が足りない所と本文の無いクリップでは、写したかなのまま。
    #[test]
    fn 別のクリップへの写しと貼り付けは本文を変えない() {
        let copy = |app: &mut AppData, start| {
            let want = NoteWant { source: NoteSource::Copy(note(A, 2)), start, len: None, pitch: 64 };
            app.handle_event(AppEvent::PlaceNotes(NotePlacement { kind: PlaceKind::Copy, wants: vec![want], alt: false }));
        };
        let umi = || sung("うみ", 2, 62);
        let into = |b, edit: &dyn Fn(&mut AppData)| {
            let mut app = app_with(sung("さくら", 3, 60), b);
            edit(&mut app);
            assert_eq!(lyrics(&app, A), pair("さくら", "さ・く・ら"));
            lyrics(&app, B)
        };
        assert_eq!(into(umi(), &|app| copy(app, 8.5)), pair("うみ", "う・み・み"));
        assert_eq!(into(umi(), &|app| copy(app, 10.0)), pair("うみ", "う・み・く"));
        assert_eq!(into(sung("", 0, 62), &|app| copy(app, 8.0)), pair("", "く"));
        let paste = |app: &mut AppData| {
            let ku = Note { duration_beats: 0.25, pitch: 64, lyric: Some("く".into()), ..Note::default() };
            assert_eq!(app.paste_notes_at(vec![ku], 8.5), 1);
        };
        assert_eq!(into(umi(), &paste), pair("うみ", "う・み・み"));
        // D: 5〜9 拍の範囲を 1 つ後ろへ。7 拍の音が、隣の 11 拍 (中身の 3 拍) へ落ちる。
        let duplicate = |app: &mut AppData| {
            app.edit_song(|song| {
                song.clip_contents.get_mut(&101).and_then(ClipContent::midi_mut).unwrap().notes[2].start_beat = 7.0;
            });
            app.handle_event(AppEvent::SetNoteSelection(vec![note(A, 3)]));
            app.handle_event(AppEvent::DuplicateSelectedNotes);
        };
        let (text, kana) = into(umi(), &duplicate);
        assert_eq!((text.as_str(), kana.matches('・').count()), ("うみ", 2), "{kana}");
    }

    /// 隣のクリップへ移しても、どちらの本文も変わらない。移った先に本文があればそれを前から歌い、無ければ (声の違うクリップでも、
    /// 歌わないクリップでも) かなはそのまま。戻せば元のかなで歌う。
    #[test]
    fn 隣へ移しても本文は変わらず_かなは失われない() {
        let ku = |b, speaker| {
            let mut app = app_with(sung("さくら", 3, 60), b);
            app.edit_song(|song| song.tracks[0].clips[1].speaker_id = speaker);
            app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(note(A, 2), 8.5, 64)])));
            let there = [A, B].map(|key| lyrics(&app, key));
            let moved = app.selected_note_ids()[0];
            app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(moved, 1.0, 60)])));
            assert_eq!(lyrics(&app, A), pair("さくら", "さ・く・ら"), "戻す");
            there
        };
        assert_eq!(ku(sung("うみ", 2, 62), 3), [pair("さくら", "さ・く"), pair("うみ", "う・み・み")]);
        for speaker in [0, 3, 3002] {
            assert_eq!(ku(sung("", 0, 62), speaker), [pair("さくら", "さ・く"), pair("", "く")]);
        }
    }

    /// カーソルキーで隣を通り抜けて戻せば、本文もかなも元どおり。
    #[test]
    fn キーで隣へ移して戻すと_かなも元どおり() {
        let mut app = sakura();
        let start = [A, B].map(|key| lyrics(&app, key));
        app.handle_event(AppEvent::SetNoteSelection(vec![note(A, 2)]));
        let press = |app: &mut AppData, steps| app.handle_event(AppEvent::NudgeSelectedNoteTime { step: NudgeStep::Bar, steps });
        press(&mut app, 1);
        assert_eq!(lyrics(&app, A), pair("さくら", "さ・く・ら"), "同じクリップの中");
        press(&mut app, 1);
        assert_eq!([A, B].map(|key| lyrics(&app, key)), [pair("さくら", "さ・く"), pair("うみ", "う・み・く")]);
        press(&mut app, -2);
        assert_eq!([A, B].map(|key| lyrics(&app, key)), start);
    }

    /// トラックのクリップを全部、範囲の J で 1 つにする。1 つになったクリップの本文とかなを返す。
    fn glue_all(app: &mut AppData) -> (String, String) {
        let clips = |app: &AppData| -> Vec<ClipKey> {
            app.cur.song_doc.song().tracks[0].clips.iter().map(|c| ClipKey { track_id: 1, clip_id: c.id }).collect()
        };
        app.handle_event(AppEvent::SetClipSelection(clips(app)));
        app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips }));
        let left = clips(app);
        assert_eq!(left.len(), 1, "1 つになる");
        lyrics(app, left[0])
    }

    /// クリップを J で 1 つにしても、歌詞の本文が原本。割った片どうしなら本文は 1 回、写し (同じ所をもう一度歌う) と別のクリップは
    /// 字が同じでも曲の順に続ける。ノートは続けた本文を前から歌い、受け持つ字の変わらないノートの手で直したかなは残る。取り消しは
    /// 1 回で本文とかなの両方が戻る。
    #[test]
    fn クリップを一つにしても歌詞の本文を前から歌う() {
        type Setup = fn(&mut AppData);
        /// クリップ B を、A の中身を `offset` から見る長さ 8 拍のクリップに替える。
        fn relink(app: &mut AppData, offset: f64, len: f64) {
            app.edit_song(|song| {
                let clips = &mut song.tracks[0].clips;
                (clips[1].content_id, clips[1].content_offset_beats, clips[1].length_beats) = (clips[0].content_id, offset, len);
            });
        }
        fn cut(app: &mut AppData, cuts: &[(ClipKey, Vec<f64>)]) {
            app.edit_song(|song| song.split_clips(cuts));
        }
        fn only_a(app: &mut AppData) {
            app.edit_song(|song| song.tracks[0].clips.truncate(1));
        }
        let cases: [(&str, &str, &str, &str, Setup); 13] = [
            ("別の本文", "うみ", "さくら\nうみ", "さ・く・ら・う・み", |_| {}),
            ("同じ字の別のクリップ", "さくら", "さくら\nさくら", "さ・く・ら・さ・く", |_| {}),
            ("リンクした写し", "うみ", "さくら\nさくら", "さ・く・ら・さ・く・ら", |app| relink(app, 0.0, 8.0)),
            ("音の切れ目で割った片", "うみ", "さくら", "さ・く・ら", |app| {
                only_a(app);
                cut(app, &[(A, vec![1.0])]);
            }),
            ("3 つに割った片", "うみ", "さくら", "さ・く・ら", |app| {
                only_a(app);
                cut(app, &[(A, vec![1.0, 2.0])]);
            }),
            // 割れた 2 つのノートは、続けて歌う同じ高さの 2 つのノートと見分けられないので、つながらない。
            ("音の途中で割った片", "うみ", "さくら", "さ・く・ら・ら", |app| {
                only_a(app);
                cut(app, &[(A, vec![0.5])]);
            }),
            ("割った片の並びを替えた", "うみ", "さくら", "さ・く・ら", |app| {
                only_a(app);
                cut(app, &[(A, vec![1.0])]);
                app.edit_song(|song| {
                    let head = song.tracks[0].clips.iter_mut().find(|c| c.start_beat == 0.0).unwrap();
                    head.start_beat = 8.0;
                });
            }),
            ("リンクした写しを両方割った", "うみ", "さくら\nさくら", "さ・く・ら・さ・く・ら", |app| {
                relink(app, 0.0, 8.0);
                cut(app, &[(A, vec![1.0]), (B, vec![9.0])]);
            }),
            ("割った片と別の本文", "うみ", "さくら\nうみ", "さ・く・ら・う・み", |app| cut(app, &[(A, vec![1.0])])),
            ("頭のノートを隠した", "うみ", "さくら\nうみ", "さ・く・ら・う", |app| {
                app.edit_song(|song| {
                    let clip = &mut song.tracks[0].clips[0];
                    (clip.start_beat, clip.length_beats, clip.content_offset_beats) = (1.0, 7.0, 1.0);
                });
            }),
            ("本文の無いクリップが後ろ", "", "さくら", "さ・く・ら・_・_", |_| {}),
            ("片を独立させた", "うみ", "さくら\nさくら", "さ・く・ら", |app| {
                only_a(app);
                cut(app, &[(A, vec![1.0])]);
                app.edit_song(|song| {
                    let tail = song.tracks[0].clips.iter().find(|c| c.start_beat == 1.0).unwrap().id;
                    song.unshare_clip(ClipKey { track_id: 1, clip_id: tail })
                });
            }),
            ("手で直したかな", "うみ", "さくら\nうみ", "しゃら・く・ら・う・らん", |app| {
                app.handle_event(AppEvent::SetNoteLyrics(vec![(note(A, 1), Some("しゃら".into())), (note(B, 2), Some("らん".into()))]));
            }),
        ];
        let all = |app: &AppData| {
            let clips = &app.cur.song_doc.song().tracks[0].clips;
            clips.iter().map(|c| lyrics(app, ClipKey { track_id: 1, clip_id: c.id })).collect::<Vec<_>>()
        };
        for (what, b, text, kana, setup) in cases {
            let mut app = app_with(sung("さくら", 3, 60), sung(b, 2, 62));
            setup(&mut app);
            let before = all(&app);
            assert_eq!(glue_all(&mut app), pair(text, kana), "{what}");
            app.handle_event(AppEvent::Undo);
            assert_eq!(all(&app), before, "{what}: 取り消しは 1 回");
        }

        let mut app = app_with(sung("", 2, 60), sung("さくら", 3, 62));
        assert_eq!(glue_all(&mut app), pair("さくら", "さ・く・ら・く・ら"), "本文の無いクリップが先");
        let mut app = app_with(sung("", 2, 60), sung("", 1, 62));
        app.handle_event(AppEvent::SetNoteLyrics(vec![(note(B, 1), Some("ど".into()))]));
        assert_eq!(glue_all(&mut app), pair("", "_・_・ど"), "どちらも本文が無い");

        // 漢字の読みの表は両方のものを合わせる。
        let read = |text: &str, notes, pitch, surface: &str, kana: &str| {
            let mut content = sung(text, notes, pitch);
            let midi = content.midi_mut().unwrap();
            midi.lyric_readings.insert(surface.into(), kana.into());
            common::lyric_text::apply(midi);
            content
        };
        let mut app = app_with(read("雪", 2, 60, "雪", "ゆき"), read("空", 2, 62, "空", "そら"));
        assert_eq!(glue_all(&mut app), pair("雪\n空", "ゆ・き・そ・ら"));
    }

    fn arrives(app: &AppData) -> AppEvent {
        AppEvent::Lyrics(LyricEvent::ReadingsLoaded { project: app.pk(), readings: vec![pair("雪", "ゆき")], queried: vec!["雪".into()], answered: true })
    }

    /// 読みは VOICEVOX から決まるので、取り消しの段にならない: 1 回の取り消しで本文を打つ前に戻り、やり直しても読みは残る。
    #[test]
    fn 届いた読みは取り消しで消えない() {
        let mut app = app_with(sung("", 2, 60), sung("", 0, 62));
        app.handle_event(AppEvent::Lyrics(LyricEvent::SetClipText { clip: A, text: "雪".into() }));
        app.cur.song_doc.mark_saved();
        let depth = app.cur.song_doc.history_current();
        let epoch = app.cur.song_doc.edit_epoch();
        app.handle_event(arrives(&app));
        assert_eq!(lyrics(&app, A), pair("雪", "ゆ・き"));
        assert_eq!(app.cur.song_doc.history_current(), depth);
        assert!(!app.cur.song_doc.is_dirty(), "未保存の印は付かない");
        assert_ne!(app.cur.song_doc.edit_epoch(), epoch, "かなから作るクリップの名前も変わる");
        app.handle_event(AppEvent::Undo);
        assert_eq!(lyrics(&app, A), pair("", "_・_"));
        app.handle_event(AppEvent::Redo);
        assert_eq!(lyrics(&app, A), pair("雪", "ゆ・き"));
    }

    /// 読みを待つ間に手で入れたかなが読みで替わるときは、1 回の取り消しでそのかなに戻る。やり直しが残っていれば替えない。
    #[test]
    fn 読みを待つ間に手で入れたかなは_取り消しで戻る() {
        let typed = || {
            let mut app = app_with(sung("雪", 2, 60), sung("", 0, 62));
            app.handle_event(AppEvent::SetNoteLyrics(vec![(note(A, 1), Some("す".into()))]));
            app
        };
        let mut app = typed();
        app.handle_event(arrives(&app));
        assert_eq!(lyrics(&app, A), pair("雪", "ゆ・き"));
        app.handle_event(AppEvent::Undo);
        assert_eq!(lyrics(&app, A), pair("雪", "す・き"));
        app.handle_event(AppEvent::Redo);
        assert_eq!(lyrics(&app, A), pair("雪", "ゆ・き"), "やり直しも残る");

        let mut app = typed();
        app.edit_song(|song| song.tracks[0].name = "x".into());
        app.handle_event(AppEvent::Undo);
        app.handle_event(arrives(&app));
        assert_eq!(lyrics(&app, A), pair("雪", "す・き"));
        app.handle_event(AppEvent::Redo);
        assert_eq!((app.cur.song_doc.song().tracks[0].name.as_str(), lyrics(&app, A)), ("x", pair("雪", "す・き")));
    }

    /// 取り消しで戻った本文に、まだ聞けていない漢字があれば聞く。
    #[test]
    fn 取り消しで戻った漢字も聞く() {
        let mut app = app_with(sung("雪", 2, 60), sung("", 0, 62));
        app.handle_event(AppEvent::Lyrics(LyricEvent::SetClipText { clip: A, text: "うみ".into() }));
        app.voicevox.lyric_reading_inflight.clear();
        app.handle_event(AppEvent::Undo);
        assert!(app.voicevox.lyric_reading_inflight.contains_key("雪"));
    }

    /// 書き出しの間に届いた読みは曲に入れられないので、終わったら聞き直す。
    #[test]
    fn 書き出しの間に届いた読みは_終わったら聞き直す() {
        let mut app = app_with(sung("雪", 2, 60), sung("", 0, 62));
        app.cur.transport.export_stage = Some(crate::app_types::ExportStage::AudioRender { done: 0, total: 0 });
        app.handle_event(arrives(&app));
        assert_eq!(lyrics(&app, A), pair("雪", "_・_"), "前提: 書き出し中は入らない");
        app.handle_event(AppEvent::SetPianoRollSnapEnabled(true));
        assert!(app.voicevox.lyric_reading_inflight.is_empty(), "書き出し中は聞かない");
        app.cur.transport.export_stage = None;
        app.handle_event(AppEvent::SetPianoRollSnapEnabled(true));
        assert!(app.voicevox.lyric_reading_inflight.contains_key("雪"), "終わったら聞く");
    }

    /// エンジンが応答しなければ、応答したと分かるまで聞き続けない。断られた漢字は聞き直さない。
    #[test]
    fn 応答しなかったエンジンには_つながったと分かってから聞き直す() {
        let singer = || crate::voicevox_client::VoiceVoxSinger { name: "声".into(), styles: Vec::new() };
        let mut app = app_with(sung("雪", 2, 60), sung("", 0, 62));
        let other = |app: &mut AppData| app.handle_event(AppEvent::SetPianoRollSnapEnabled(true));
        let asked = |app: &AppData| app.voicevox.lyric_reading_inflight.contains_key("雪");
        let unread = |app: &AppData, answered| {
            AppEvent::Lyrics(LyricEvent::ReadingsLoaded { project: app.pk(), readings: Vec::new(), queried: vec!["雪".into()], answered })
        };
        app.handle_event(unread(&app, false));
        other(&mut app);
        app.handle_event(AppEvent::SingersLoaded(Vec::new()));
        assert!(!asked(&app), "つながらない間は聞かない");
        app.handle_event(AppEvent::SingersLoaded(vec![singer()]));
        assert!(asked(&app), "つながったら聞く");
        app.handle_event(unread(&app, true));
        other(&mut app);
        assert!(!asked(&app), "断られた漢字");
    }

    /// 2 つのタブに同じ漢字があると、後のタブは先のタブの答えを待ってから聞く (答えは聞いたタブにだけ届く)。
    #[test]
    fn ほかのタブが聞いている漢字は_済んだら聞く() {
        let mut app = app_with(sung("雪", 2, 60), sung("", 0, 62));
        app.voicevox.lyric_reading_inflight.insert("雪".into(), std::time::Instant::now());
        app.request_lyric_readings();
        let first = app.voicevox.lyric_reading_inflight["雪"];
        app.handle_event(AppEvent::SetPianoRollSnapEnabled(true));
        assert_eq!(app.voicevox.lyric_reading_inflight["雪"], first, "前提: 待っている");
        app.voicevox.lyric_reading_inflight.clear();
        app.handle_event(AppEvent::SetPianoRollSnapEnabled(true));
        assert!(app.voicevox.lyric_reading_inflight.contains_key("雪"));
    }
}
