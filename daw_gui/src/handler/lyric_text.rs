//! 歌詞の本文 (`docs/plan_daw_screen_mv.md` P5)。対応の規則は `common::lyric_text`。

use std::collections::HashSet;

use common::model::{ClipContent, ContentId, Song, Track};

use crate::app::{AppData, AppEvent, ClipKey};
use crate::event_lyrics::LyricEvent;

impl AppData {
    pub(crate) fn handle_lyric_event(&mut self, ev: LyricEvent) {
        match ev {
            LyricEvent::SetClipText { clip, text } => self.set_clip_lyric_text(clip, text),
            LyricEvent::OpenEdit { clip, place, caret } => self.open_lyric_edit(clip, place, caret),
            LyricEvent::OpenEditAtSelection => self.open_lyric_edit_at_selection(),
            LyricEvent::Typed { serial, text } => self.lyric_typed(serial, text),
            LyricEvent::FinishEdit { serial, how } => self.finish_lyric_edit(serial, how),
            LyricEvent::Returned { clip, serial } => self.return_to_lyric_edit(clip, serial),
            LyricEvent::SheetTyped { clip, key, place, text } => self.lyric_sheet_typed(clip, key, place, text),
            LyricEvent::SheetClosed { clip, key, write } => self.close_lyric_sheet(clip, key, write),
            LyricEvent::SheetReturned { clip, key, place } => self.return_to_lyric_sheet(clip, key, place),
            LyricEvent::Refused { clip } => {
                self.refuse_lyric_write(clip);
            }
            LyricEvent::DropWaiting => self.drop_waiting_lyric(),
            LyricEvent::ReadingsLoaded { readings, queried, answered, .. } => self.apply_lyric_readings(&readings, &queried, answered),
            LyricEvent::SetSubtitleTrack { clips, track } => {
                for clip in clips {
                    self.mutate_clip_text(clip, |t| t.lyric_track = track);
                }
            }
        }
    }

    /// クリップ `clip` の本文を `text` にする。読みの分からない漢字があれば VOICEVOX に聞く
    /// (届くまで、その漢字から先は歌わない)。ロック中トラックは変えない。
    pub(super) fn set_clip_lyric_text(&mut self, clip: ClipKey, text: String) {
        if !self.reject_write_if_pianoroll_locked(clip) {
            self.put_lyric_text(clip, text);
        }
    }

    /// [`Self::set_clip_lyric_text`] の、書いてよいと分かっているときの中身。
    pub(super) fn put_lyric_text(&mut self, clip: ClipKey, text: String) {
        self.edit_song_checked(|song| {
            midi_content_mut(song, clip).is_some_and(|c| {
                let changed = c.lyric_text != text;
                c.lyric_text = text;
                changed
            })
        });
        self.follow_lyric_edit();
        self.request_lyric_readings();
    }

    /// 歌声トラックが歌う中身が増えていたら、その本文の読みを聞く。曲を開く・貼り付け・取り込み・トラックを歌声にするなど、増える道を
    /// 数え上げずに、曲を子プロセスへ流すとき ([`Self::flush_song_sync`]) に見る。
    pub(crate) fn ask_readings_of_new_vocals(&mut self) {
        let sung = sung_contents(self.cur.song_doc.song());
        let grew = !sung.is_subset(&self.cur.pvv.sung_contents);
        self.cur.pvv.sung_contents = sung;
        if grew {
            self.request_lyric_readings();
        }
    }

    /// 歌声トラックの本文に読みの分からない漢字があれば、まだ聞いていないものを VOICEVOX に聞く (background thread)。
    pub(crate) fn request_lyric_readings(&mut self) {
        let song = self.cur.song_doc.song();
        let mut queries: Vec<common::lyric_text::ReadingQuery> = Vec::new();
        for c in sung_contents(song).iter().filter_map(|id| match song.clip_contents.get(id)? {
            ClipContent::Midi(m) if !m.lyric_text.is_empty() => Some(m),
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

    /// 届いた読みを、その漢字を使っている本文の表に入れる。聞いたもの (`queried`、読めなかった
    /// ものも) は問い合わせ中から外す。
    ///
    /// 読みは本文から決まるので、取り消しの段にせず、履歴の中の曲にも書く (段にすると、取り消しで読みが消え、聞き直すとやり直しが
    /// 消える)。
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
        self.write_midi_contents_during_nudge(|content| common::lyric_text::add_readings(content, readings));
    }
}

/// 歌声トラックのクリップ (セルも) の中身。
fn sung_contents(song: &Song) -> HashSet<ContentId> {
    let vocals = song.tracks.iter().filter(|t| t.is_voicevox_vocal());
    vocals.flat_map(Track::all_clips).map(|c| c.content_id).collect()
}

/// クリップ `clip` の MIDI の中身。
pub(crate) fn midi_content_mut(song: &mut Song, clip: ClipKey) -> Option<&mut common::model::MidiContent> {
    let content_id = song.clip_by_key(clip)?.content_id;
    song.clip_contents.get_mut(&content_id)?.midi_mut()
}

#[cfg(test)]
mod tests {
    use common::lyric_text::Sung;
    use common::model::{Clip, ClipKey, Device, MidiContent, Note, NoteSource, NoteWant, PluginInstance};
    use common::port_config::PortConfig;

    use common::lipsync::PLACEMENT_GEN;

    use super::*;
    use crate::app::{NoteKey, NotePlacement};
    use crate::event::NudgeStep;
    use crate::event_split::{SplitAt, SplitJoinEvent, SplitSurface};
    use crate::note_ops::PlaceKind;

    const A: ClipKey = ClipKey { track_id: 1, clip_id: 1 };
    const B: ClipKey = ClipKey { track_id: 1, clip_id: 2 };

    /// 本文と、1 拍ずつのノートの中身。
    fn sung(text: &str, notes: u32, pitch: u8) -> ClipContent {
        let note = |id: u32| Note { id, start_beat: f64::from(id - 1), duration_beats: 1.0, pitch, ..Note::default() };
        ClipContent::Midi(MidiContent {
            notes: (1..=notes).map(note).collect(),
            next_note_id: notes + 1,
            lyric_text: text.into(),
            ..MidiContent::default()
        })
    }

    /// 曲の 0 拍と 8 拍に、8 拍のクリップ A (高さ 60) と B (高さ 62) を並べて開く。
    fn voicevox() -> Device {
        Device::Plugin(PluginInstance::with_ports(
            common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
            common::plugin_format::PluginFormat::Builtin,
            PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() },
        ))
    }

    fn app_with(a: ClipContent, b: ClipContent) -> AppData {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            song.tracks.clear();
            song.clip_contents.insert(101, a);
            song.clip_contents.insert(102, b);
            let clip = |id, start_beat, content_id| Clip { id, start_beat, length_beats: 8.0, content_id, ..Clip::default() };
            song.tracks.push(Track { id: 1, clips: vec![clip(1, 0.0, 101), clip(2, 8.0, 102)], next_clip_id: 3, devices: vec![voicevox()], ..Track::default() });
        });
        app.handle_event(AppEvent::SetClipSelection(vec![A, B]));
        app
    }

    /// クリップの本文と、時刻順のノートの歌うかな (`_` = 歌詞が足りない、`…` = 読み待ち)。
    fn lyrics(app: &AppData, key: ClipKey) -> (String, String) {
        let song = app.cur.song_doc.song();
        let ClipContent::Midi(c) = &song.clip_contents[&song.clip_by_key(key).unwrap().content_id] else { panic!("midi") };
        let mut notes: Vec<&Note> = c.notes.iter().collect();
        notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
        let sung = al.sung();
        let kana = notes.iter().map(|n| match sung[&n.id] {
            Sung::Kana(kana) => kana,
            Sung::NoLyric => "_",
            Sung::Waiting => "…",
        });
        (c.lyric_text.clone(), kana.collect::<Vec<_>>().join("・"))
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

    /// 同じクリップの中でノートを消す・描く・動かす・結合しても本文は変わらず、前から歌う。取り消し 1 回で戻る。
    #[test]
    fn 同じクリップの中の操作は本文を変えない() {
        type Edit = (&'static str, &'static str, fn(&mut AppData));
        let edits: [Edit; 7] = [
            ("消す", "さ・く", |app| app.handle_event(AppEvent::DeleteNotes(vec![note(A, 2)]))),
            ("描く", "さ・く・ら・_", |app| app.handle_event(AppEvent::PlaceNotes(NotePlacement::drawing(A, 1.5, 0.25, 64, false)))),
            ("動かす", "さ・く・ら", |app| app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(note(A, 1), 3.0, 60)])))),
            ("上書きで消す", "さ・く", |app| app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(note(A, 3), 1.0, 60)])))),
            ("割る", "さ・く・ら・_", |app| split(app, 0.5)),
            ("ステップ入力", "さ・く・ら・_", |app| {
                app.handle_event(AppEvent::SetClipSelection(vec![A]));
                app.cur.recording.step_input = true;
                (app.cur.recording.step_size_beats, app.cur.recording.step_run) = (0.25, Some(crate::state::StepRun::starting_at(A, 1.5)));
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

    /// 割って結合で戻すと、歌うかなも戻る。クリップの分割で切れたノートも同じ。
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
        assert_eq!(lyrics(&app, A), pair("さくら", "さ・く・ら・_"), "クリップの分割");

        let mut app = app_with(sung("さーら", 3, 60), sung("うみ", 2, 62));
        assert_eq!(lyrics(&app, A), pair("さーら", "さ・ー・ら"));
        app.handle_event(AppEvent::DeleteNotes(vec![note(A, 1)]));
        assert_eq!(lyrics(&app, A), pair("さーら", "さ・ー"));
    }

    /// 写しと貼り付けは、別のクリップへ入れても本文を変えない (歌詞が原本で、そこへノートを足したのと同じ)。写したノートも先の本文を
    /// 前から歌う。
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
        assert_eq!(into(umi(), &|app| copy(app, 8.5)), pair("うみ", "う・み・_"));
        assert_eq!(into(umi(), &|app| copy(app, 10.0)), pair("うみ", "う・み・_"));
        assert_eq!(into(sung("", 0, 62), &|app| copy(app, 8.0)), pair("", "_"));
        let paste = |app: &mut AppData| {
            let ku = Note { duration_beats: 0.25, pitch: 64, ..Note::default() };
            assert_eq!(app.paste_notes_at(vec![ku], 8.5), 1);
        };
        assert_eq!(into(umi(), &paste), pair("うみ", "う・み・_"));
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

    /// 隣のクリップへ移しても、どちらの本文も変わらない。移った先の本文を前から歌い (無ければ歌詞なし)、戻せば元どおりに
    /// 歌う。
    #[test]
    fn 隣へ移しても本文は変わらない() {
        for (b, there) in [(sung("うみ", 2, 62), pair("うみ", "う・み・_")), (sung("", 0, 62), pair("", "_"))] {
            let mut app = app_with(sung("さくら", 3, 60), b);
            app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(note(A, 2), 8.5, 64)])));
            assert_eq!([A, B].map(|key| lyrics(&app, key)), [pair("さくら", "さ・く"), there]);
            let moved = app.selected_note_ids()[0];
            app.handle_event(AppEvent::PlaceNotes(NotePlacement::moving([(moved, 1.0, 60)])));
            assert_eq!(lyrics(&app, A), pair("さくら", "さ・く・ら"), "戻す");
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
        assert_eq!([A, B].map(|key| lyrics(&app, key)), [pair("さくら", "さ・く"), pair("うみ", "う・み・_")]);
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
    /// 字が同じでも曲の順に続ける。ノートは続けた本文を前から歌う。取り消しは 1 回。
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
        let cases: [(&str, &str, &str, &str, Setup); 12] = [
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
            ("音の途中で割った片", "うみ", "さくら", "さ・く・ら・_", |app| {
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
        assert_eq!(glue_all(&mut app), pair("さくら", "さ・く・ら・_・_"), "本文の無いクリップが先");
        let mut app = app_with(sung("", 2, 60), sung("", 1, 62));
        assert_eq!(glue_all(&mut app), pair("", "_・_・_"), "どちらも本文が無い");

        // 漢字の読みの表は両方のものを合わせる。
        let read = |text: &str, notes, pitch, surface: &str, kana: &str| {
            let mut content = sung(text, notes, pitch);
            content.midi_mut().unwrap().lyric_readings.insert(surface.into(), kana.into());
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
        assert_eq!(lyrics(&app, A), pair("雪", "…・…"));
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
        assert_eq!(lyrics(&app, A), pair("雪", "…・…"), "前提: 書き出し中は入らない");
        app.handle_event(AppEvent::SetPianoRollSnapEnabled(true));
        assert!(app.voicevox.lyric_reading_inflight.is_empty(), "書き出し中は聞かない");
        app.cur.transport.export_stage = None;
        app.handle_event(AppEvent::SetPianoRollSnapEnabled(true));
        assert!(app.voicevox.lyric_reading_inflight.contains_key("雪"), "終わったら聞く");
    }

    /// ノートごとのかなだけの古い曲と古い写しは、そのかなの本文になる。曲は開いただけでは未保存にならず、まとめたことも知らせない
    /// (歌い方が変わったときだけ知らせる)。
    #[test]
    fn 古い曲と写しのかなは本文になる() {
        let old_notes = |content: &mut serde_json::Value, kana: [&str; 2]| {
            let content = content.as_object_mut().unwrap();
            content.remove("lyric_text");
            for (note, kana) in content["notes"].as_array_mut().unwrap().iter_mut().zip(kana) {
                note["lyric"] = kana.into();
            }
        };
        let app = app_with(sung("", 2, 60), sung("", 0, 62));
        let mut song = app.cur.song_doc.song().clone();
        let content_id = song.tracks[0].clips[0].content_id;
        let mouth = Clip { id: 1, length_beats: 2.0, content_id: 102, auto_lipsync: true, lipsync_gen: PLACEMENT_GEN, ..Clip::default() };
        song.tracks.push(Track { id: 2, clips: vec![mouth], next_clip_id: 2, ..Track::default() });
        let dir = tempfile::tempdir().unwrap();
        for (kana, text, told) in [(["は", "ー"], "はー", false), (["は", "らん"], "はら", true)] {
            let path = dir.path().join("old.daw");
            common::project::save(&path, &song).unwrap();
            let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            file["version"] = 58.into();
            old_notes(&mut file["song"]["clip_contents"][content_id.to_string()], kana);
            std::fs::write(&path, file.to_string()).unwrap();
            let mut opened = crate::test_support::headless_app();
            opened.ui_ephemeral.status_message.clear();
            opened.install_loaded_project(path.clone(), common::project::load_project(&path).unwrap());
            assert_eq!(lyrics(&opened, A).0, text);
            assert_eq!((opened.cur.song_doc.is_dirty(), opened.ui_ephemeral.status_message.contains("歌詞")), (false, told), "{text}");
            let mouth = opened.cur.song_doc.song().track_by_id(2).unwrap();
            assert_eq!(common::lipsync::has_outdated_lipsync(mouth), told, "{text}: 口パクは、歌い方が変わったときだけ作り直す");
        }

        let mut app = app;
        let lanes = vec![common::model::LaneRef::Track(1)];
        app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 2.0, lanes });
        let mut copy: serde_json::Value = serde_json::from_str(&app.copy_time_selection_clip().unwrap().0).unwrap();
        old_notes(&mut copy["payload"]["Clips"][0]["content"], ["は", "ー"]);
        let pasted = crate::clipboard::ClipboardEnvelope::from_json(&copy.to_string()).unwrap();
        let crate::clipboard::ClipboardPayload::Clips(clips) = pasted.payload else { panic!("clips") };
        let ClipContent::Midi(content) = &clips[0].content else { panic!("midi") };
        assert_eq!(content.lyric_text, "はー");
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

    /// 読みが届く前に写したクリップを別の曲へ貼ると、貼った先が聞く。歌声でないトラックなら、歌声にしたときに聞く。
    #[test]
    fn 別の曲へ貼った漢字も聞く() {
        let from = app_with(sung("雪", 2, 60), sung("", 0, 62));
        let song = from.cur.song_doc.song();
        let clip = &song.tracks[0].clips[0];
        let copy = crate::clipboard::ClipCopy::of(clip, song.clip_contents[&clip.content_id].clone(), None, 0, 0.0);
        for vocal in [true, false] {
            let mut app = app_with(sung("", 0, 60), sung("", 0, 62));
            if !vocal {
                app.edit_song(|song| song.tracks[0].devices.clear());
            }
            app.flush_song_sync();
            assert_eq!(app.paste_clips_at(vec![copy.clone()], 0, 1, 16.0, &Default::default()), 1);
            app.flush_song_sync();
            let asked = |app: &AppData| app.voicevox.lyric_reading_inflight.contains_key("雪");
            assert_eq!(asked(&app), vocal);
            app.edit_song(|song| song.tracks[0].devices = vec![voicevox()]);
            app.flush_song_sync();
            assert!(asked(&app));
        }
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

    /// 2 つのタブが同じ漢字を待っているとき、聞いていない側の描画も、自分の読みが届いてから始まる。頼むのが、先のタブに答えが届く
    /// 前でも後でも。
    #[test]
    fn ほかのタブが聞いた漢字の読みも_届いてから描き始める() {
        for render_first in [true, false] {
            let mut app = app_with(sung("雪", 2, 60), sung("", 0, 62));
            let song = app.cur.song_doc.song().clone();
            app.request_lyric_readings();
            let asked = arrives(&app);
            app.handle_event(AppEvent::Tab(crate::event_tabs::TabEvent::New));
            app.edit_song(|s| *s = song);
            app.request_lyric_readings();
            if render_first {
                app.begin_loudness_analysis(None);
                assert!(app.cur.transport.pending_render.is_some(), "前提: 読みを待つ");
            }
            app.handle_event(asked);
            if !render_first {
                app.begin_loudness_analysis(None);
            }
            assert!(!app.offline_render_busy() && app.cur.transport.pending_render.is_some(), "まだ始めない ({render_first})");
            app.handle_event(arrives(&app));
            assert!(app.offline_render_busy(), "届いたら始める ({render_first}): {}", app.ui_ephemeral.status_message);
            assert_eq!(lyrics(&app, A).1, "ゆ・き");
        }
    }
}
