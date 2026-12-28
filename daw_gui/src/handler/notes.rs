//! handler::notes — note 編集 + scale + clip voice/talk param + lyric + note clipboard
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use std::collections::{HashMap, HashSet};

use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use crate::note_ops::{edit_notes, join_notes};
use common::model::{ClipKey, ContentId, Note};

/// r.md #67: カーソルキーで音程を変えたときの試聴音の長さ。
/// 消音は `on_tick` (33ms 間隔) が拾うので、それより十分長く取る。
pub(super) const NUDGE_AUDITION_LEN: std::time::Duration = std::time::Duration::from_millis(220);

impl AppData {
    /// 選択中ノートを clipboard envelope (`ClipboardPayload::Notes`) JSON に。
    /// 何も copy できない (選択無し / シリアライズ失敗) 場合は `None`。
    /// 戻り値は `(json, note_count)`。status_message は `&self` を保つため呼び出し側で書く。
    /// 時間は選択群の最早 start を 0 とした相対に正規化する (paste でマウス拍に置く)。
    pub fn copy_notes_clip(&self) -> Option<(String, usize)> {
        // 選択は表示中の全クリップに跨る。各ノートを所属クリップの content 原点で
        // song の拍に直してから集める (最早を 0 にそろえるので、クリップを跨いでも並びが保たれる)。
        let mut copied: Vec<Note> = self
            .selected_notes()
            .map(|n| Note { start_beat: n.origin + n.note.start_beat, ..n.note.clone() })
            .collect();
        if copied.is_empty() {
            return None;
        }
        let earliest = copied
            .iter()
            .map(|n| n.start_beat)
            .fold(f64::INFINITY, f64::min);
        if earliest.is_finite() {
            for n in &mut copied {
                n.start_beat -= earliest;
            }
        }
        let count = copied.len();
        let json = crate::clipboard::ClipboardEnvelope::new(
            self.clipboard_source(),
            crate::clipboard::ClipboardPayload::Notes(copied),
        )
        .to_json()?;
        Some((json, count))
    }

    /// gui_01 #018 (M14 Phase 64) / r.md #163: piano_roll 下段のレーン (ベロシティ / 発音確率) の drag の
    /// release frame で 1 batch 発行される `(ノート, 値)` 列を一括適用。 値はレーンの範囲
    /// (ベロシティ 0..=127 / 発音確率 0..=100) に収める。 1 batch を 1 Undo step とし、host への LoadSong は
    /// edit_song の epoch bump を runner の frame flush が 1 frame 1 回で送る。
    pub(crate) fn set_note_lane_values(&mut self, lane: common::model::PianoRollLane, updates: &[(NoteKey, u8)]) {
        use common::model::{FULL_NOTE_PROBABILITY, Note, PianoRollLane};
        let set: fn(&mut Note, u8) = match lane {
            PianoRollLane::Velocity => |n, v| n.velocity = v.min(127),
            PianoRollLane::Probability => |n, v| n.probability = v.min(FULL_NOTE_PROBABILITY),
        };
        // 所属クリップごとに分配して書く。複数クリップに跨る選択の drag をまとめて反映
        // (どちらの値の変更も重なりを生まない)。
        self.for_each_note_clip_group(updates.iter().copied(), |app, r, items| {
            app.edit_song(|song| {
                if let Some(notes) = song.notes_in_clip_mut(r) {
                    edit_notes(notes, items, set);
                }
            });
        });
    }

    pub(crate) fn resize_track_peak_display(&mut self) {
        let n = self.cur.song_doc.song().tracks.len();
        self.cur.transport.live.track_peak_display.resize(n, (0.0, 0.0));
    }

    // -------- Note operations ----------------------------------------------

    // -------- Phase 7 B5 (`docs/plan_scale.html`): Scale operations -------

    /// Transport bar の root / scale dropdown commit handler。
    /// `scale_changes` が空なら beat=0 で新規追加、 そうでなければ
    /// `scale_at(playhead)` で見つかる event を update。 plan §4.1 と一致。
    pub(crate) fn set_scale_at_playhead(&mut self, root: u8, scale: common::scale::Scale) {
        let playhead = self
            .cur.transport.playhead_beat.unwrap_or(0.0)
            .max(0.0);
        let root = root.min(11);
        if self.cur.song_doc.song().scale_changes.is_empty() {
            self.edit_song(move |song| {
                song.scale_changes.push(common::scale::ScaleChange {
                    beat: 0.0,
                    root,
                    scale,
                });
            });
            return;
        }
        // `scale_at` の semantics に合わせて「playhead 以下の最新 event」
        // を update。 playhead 未満の event が無ければ最初の event を update
        // (Cubase Transport の Chord Track edit と同じ idiom)。
        let target_idx = self.cur.song_doc.song().scale_index_at(playhead).unwrap_or(0);
        self.edit_song(|song| {
            if let Some(ev) = song.scale_changes.get_mut(target_idx) {
                ev.root = root;
                ev.scale = scale;
            }
        });
    }

    /// note の pitch を最寄り in-scale に一括補正。対象は選択ノート (表示中の全クリップに跨る) か、
    /// 選択が無ければ `selected_clip` の鳴る全ノート。
    /// 各 note の start_beat 時点の scale を尊重 (転調をまたぐ note は
    /// それぞれの local scale で snap される)。
    pub(crate) fn quantize_pitches_to_scale(&mut self, target: QuantizePitchTarget) {
        if self.cur.song_doc.song().scale_changes.is_empty() {
            self.ui_ephemeral.status_message =
                "Scale が設定されていません (Transport bar の Key dropdown で設定)".to_string();
            return;
        }
        let notes = match target {
            QuantizePitchTarget::SelectedNotes => self.selected_note_ids(),
            QuantizePitchTarget::SelectedClipAllNotes => {
                let Some(r) = self.selected_clip_ref() else {
                    return;
                };
                if self.reject_write_if_pianoroll_locked(r) {
                    return;
                }
                let notes = crate::note_ops::NoteRef::in_clip(self.cur.song_doc.song(), r);
                notes.filter(|n| !n.is_hidden()).map(|n| n.key).collect()
            }
        };
        let mut count = 0;
        self.keep_note_selection(|app| {
            // 所属クリップ (content) ごとに分けて、そのクリップの中で寄せる。
            app.for_each_note_clip_group(notes.into_iter().map(|k| (k, ())), |app, r, items| {
                count += app.snap_note_pitches_to_scale(r, &items.into_iter().map(|(id, ())| id).collect());
            });
        });
        self.ui_ephemeral.status_message = if count == 0 {
            "対象 note は既に in-scale です".to_string()
        } else {
            format!("{count} 件の note を scale に補正しました")
        };
    }

    /// クリップ `r` のノート `ids` の pitch を、各ノートの開始位置の scale へ寄せる。戻り値は寄せたノートの数。
    fn snap_note_pitches_to_scale(&mut self, r: ClipKey, ids: &HashSet<u32>) -> usize {
        let song = self.cur.song_doc.song();
        let origin = song.editor_origin_beat(r);
        let snap = |n: &Note| {
            let pitch = song.scale_at(self.scale_beat_of(r, origin + n.start_beat))?.snap(n.pitch);
            (pitch != n.pitch).then_some((n.id, pitch))
        };
        let snaps: Vec<(u32, u8)> = self.notes_of(r).iter().filter(|n| ids.contains(&n.id)).filter_map(snap).collect();
        let count = snaps.len();
        if count > 0 {
            // 違う pitch が同じ pitch に丸まると重なりうるので、寄せたノートを勝者として解消する。
            self.edit_clip_notes(r, snaps, |n, pitch| n.pitch = pitch);
        }
        count
    }

    /// ノートを消す。 Delete キー (`DeleteSelectedNotes` = 選択ノート) と
    /// ピアノロールの右ドラッグ削除 (`DeleteNotes`、r.md #162) の共通の口。
    pub(crate) fn delete_notes(&mut self, keys: &[NoteKey]) {
        // 所属クリップごとに分配し、複数クリップに跨るノートをまとめて消す (1 event = 1 undo step)。
        self.for_each_note_clip_group(keys.iter().map(|&k| (k, ())), |app, r, items| {
            let gone: HashSet<u32> = items.into_iter().map(|(id, ())| id).collect();
            app.rewrite_clip_notes(r, |notes| {
                notes.retain(|n| !gone.contains(&n.id));
                Some(Vec::new())
            });
        });
    }

    /// per-clip 声を設定。 Clip Inspector の 2 段 dropdown から
    /// `SetClipVoice` 経由で呼ばれる。 stable `ClipKey` で対象 clip を引き (複数選択なら全部、1 undo step)、
    /// 声 3 値を焼き込んで builtin へ再 flush (= 新しい声で再合成)。
    pub(crate) fn set_clip_voice(
        &mut self,
        keys: &[common::model::ClipKey],
        speaker_id: u32,
        singer_name: String,
        style_name: String,
    ) {
        let live: Vec<common::model::ClipKey> = keys.iter().filter_map(|k| self.live_clip_key(*k)).collect();
        if live.is_empty() {
            return;
        }
        // builtin への再 flush (= 新しい声で再合成) と口パクの再生成 (talk の声は phoneme も変える) は、
        // 編集で epoch が進んだフレームの `flush_song_sync` が担う。
        self.edit_song_checked(move |song| {
            let mut changed = false;
            for r in &live {
                let Some(clip) = song.track_by_id_mut(r.track_id).and_then(|t| t.clip_by_id_mut(r.clip_id)) else {
                    continue;
                };
                if clip.speaker_id == speaker_id && clip.singer_name == singer_name && clip.style_name == style_name {
                    continue;
                }
                clip.speaker_id = speaker_id;
                clip.singer_name.clone_from(&singer_name);
                clip.style_name.clone_from(&style_name);
                changed = true;
            }
            changed
        });
    }

    /// (talk) `SetClipTalkParam` 経由。Text clip の読み上げスケール 1 項目を
    /// `Clip::talk` に焼き込み (複数選択なら全部)、builtin へ再 flush (= 新スケールで再合成)。全項目が
    /// 既定なら `None` に畳む (serialize しない)。値が変わらないなら no-op。
    pub(crate) fn set_clip_talk_param(
        &mut self,
        keys: &[common::model::ClipKey],
        param: TalkParamKind,
        value: f32,
    ) {
        let live: Vec<common::model::ClipKey> = keys.iter().filter_map(|k| self.live_clip_key(*k)).collect();
        if live.is_empty() {
            return;
        }
        // 再合成と口パク (話速は phoneme 長 = 口パクのタイミングを変える) の再生成は `flush_song_sync` が担う。
        self.edit_song_checked(|song| {
            let mut changed = false;
            for r in &live {
                let Some(clip) = song.track_by_id_mut(r.track_id).and_then(|t| t.clip_by_id_mut(r.clip_id)) else {
                    continue;
                };
                let mut talk = clip.talk.unwrap_or_default();
                // VOICEVOX `audio_query` の受理範囲にクランプ (範囲外は 422 を返す)。
                match param {
                    TalkParamKind::Speed => talk.speed_scale = value.clamp(0.5, 2.0),
                    TalkParamKind::Pitch => talk.pitch_scale = value.clamp(-0.15, 0.15),
                    TalkParamKind::Intonation => talk.intonation_scale = value.clamp(0.0, 2.0),
                    TalkParamKind::Volume => talk.volume_scale = value.clamp(0.0, 2.0),
                }
                let new_talk = if talk == common::model::TalkParams::default() { None } else { Some(talk) };
                if clip.talk != new_talk {
                    clip.talk = new_talk;
                    changed = true;
                }
            }
            changed
        });
    }

    /// VOICEVOX engine が ready になったら `/singers` を取得して
    /// `SingersLoaded` を発行する (既存の死に配線を初めて発火させる)。 engine
    /// 起動 (`ensure_voicevox_engine`) と「再取得」(`RefetchSingers`) から呼ぶ。
    /// background thread (= ready 待ち + blocking HTTP) で走らせる。
    pub(crate) fn spawn_fetch_singers(&self) {
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            // engine が ready になるまで待つ (未起動なら timeout で抜ける)。
            crate::voicevox_engine::wait_until_ready(|| true);
            let singers = crate::voicevox_client::fetch_singers().unwrap_or_else(|e| {
                tracing::warn!(error = ?e, "VOICEVOX /singers fetch failed");
                Vec::new()
            });
            proxy.send(AppEvent::SingersLoaded(singers));
        });
    }

    /// (talk) VOICEVOX engine が ready になったら `/speakers` (talk 声一覧) を取得して
    /// `SpeakersLoaded` を発行する。engine 起動 (`ensure_voicevox_engine`) と「再取得」
    /// (`RefetchSpeakers`) から呼ぶ。background thread (= ready 待ち + blocking HTTP)。
    pub(crate) fn spawn_fetch_speakers(&self) {
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            crate::voicevox_engine::wait_until_ready(|| true);
            let speakers = crate::voicevox_client::fetch_speakers().unwrap_or_else(|e| {
                tracing::warn!(error = ?e, "VOICEVOX /speakers fetch failed");
                Vec::new()
            });
            proxy.send(AppEvent::SpeakersLoaded(speakers));
        });
    }

    /// gui_01 #017 (M14 Phase 59): piano_roll widget が L キー → Enter
    /// commit で発行する歌詞分配 batch を適用する。 各 entry は `(ノート, Option<String>)`
    /// (所属クリップごとに分けて書く)。 widget 側で空文字列
    /// は `None` に正規化済み (= 歌詞削除)。
    pub(crate) fn set_note_lyrics(&mut self, updates: &[(NoteKey, Option<String>)]) {
        // r.md #64: ロック中トラックの note は編集不可 (歌詞編集は選択ノートから起動するので通常ここへ
        // 来ないが、選択したまま L でロックすると stale な選択が残る)。`for_each_note_clip_group` が
        // ロック中クリップの entry を落とす。
        let normalised = updates.iter().map(|(key, lyric)| {
            (*key, lyric.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string))
        });
        self.for_each_note_clip_group(normalised, |app, r, items| {
            app.edit_song_checked(|song| {
                let Some(c) = super::lyric_text::midi_content_mut(song, r) else { return false };
                // `docs/plan_daw_screen_mv.md` P5: 歌詞の本文があれば、直したかなを本文へ書き戻す (本文が正本)。
                let kana: Vec<(u32, String)> =
                    items.iter().filter_map(|(id, lyric)| Some((*id, lyric.clone()?))).collect();
                let mut changed = common::lyric_text::write_back_all(c, &kana);
                edit_notes(&mut c.notes, items, |n, lyric| {
                    changed |= n.lyric != lyric;
                    n.lyric = lyric;
                });
                changed
            });
        });
        // 本文が変わると、助詞の「は」「へ」を聞いた文節も変わりうる。
        self.request_lyric_readings();
    }

}

impl AppData {
    /// ピアノロールの `j` = **Join Notes** (Live §10.5.8.3 の `Ctrl+J`)。
    ///
    /// 選択中のノートのうち**同じピッチのもの**を 1 本に繋げる。 結果は
    /// 「最も早い開始 〜 最も遅い終了」 の 1 ノートで、ベロシティ / 歌詞 / mute は
    /// 最も早いノートのものを引き継ぐ (間に隙間があっても 1 本に繋がる — Live と同じ)。
    /// 同じピッチのノートが 2 本未満のピッチは何もしない。つなぐのは同じクリップで鳴るノートだけで、クリップの境目はまたがない
    /// (またぐと、割った片の後ろのノートが消えて鳴らなくなる)。
    ///
    /// アレンジャーの `j` (= 範囲を 1 クリップへ焼き込む) とはビューで意味が分かれる
    /// (`docs/plan_range_selection.md` §7.4)。
    pub(crate) fn action_join_selected_notes(&mut self) {
        let selected = self.selected_note_ids();
        if selected.len() < 2 {
            self.ui_ephemeral.status_message =
                "Join: 同じ音のノートを 2 つ以上選択してください".into();
            return;
        }
        let shown = self.shown_pianoroll_clips();
        type Held = (ContentId, u32);
        let mut groups: Vec<((ClipKey, u8), Vec<Held>)> = Vec::new();
        for n in self.selected_notes().filter(|n| !n.is_hidden() && !self.is_pianoroll_clip_locked_in(&shown, n.key.clip)) {
            let (group, note) = ((n.key.clip, n.note.pitch), (n.clip.content_id, n.key.note));
            match groups.iter_mut().find(|(of, _)| *of == group) {
                Some((_, notes)) => notes.push(note),
                None => groups.push((group, vec![note])),
            }
        }
        // 同じノートはリンクした写しの両方の組に出る。つなぐのは大きい組が先で 1 回だけ (つないだ結果をほかの組がまたつなぐと、
        // 頭が前へ伸びて、先の写しで鳴らなくなる)。
        groups.sort_by_key(|(_, notes)| std::cmp::Reverse(notes.len()));
        let mut taken: HashSet<Held> = HashSet::new();
        let mut by_clip: Vec<(ClipKey, HashSet<u32>)> = Vec::new();
        for ((clip, _), notes) in &groups {
            let free: Vec<_> = notes.iter().copied().filter(|note| !taken.contains(note)).collect();
            if free.len() < 2 {
                continue;
            }
            let ids = free.iter().map(|(_, id)| *id);
            match by_clip.iter_mut().find(|(of, _)| of == clip) {
                Some((_, joining)) => joining.extend(ids),
                None => by_clip.push((*clip, ids.collect())),
            }
            taken.extend(free);
        }
        let mut joined = false;
        for (clip, ids) in by_clip {
            joined |= self.rewrite_clip_notes(clip, |notes| join_notes(notes, &ids).then(|| ids.into_iter().collect()));
        }
        let mut rows: HashMap<u8, HashSet<Held>> = HashMap::new();
        for ((_, pitch), notes) in groups {
            rows.entry(pitch).or_default().extend(notes);
        }
        // (選択は範囲 1 本なので、ノートを結合しても指す先は変わらない。 捨てない。)
        self.ui_ephemeral.status_message = if joined {
            "Join: ノートを結合しました".into()
        } else if rows.values().any(|notes| notes.len() >= 2) {
            "Join: 別のクリップのノートとはつなげません".into()
        } else {
            "Join: 同じ音のノートが 2 つ以上ありません".into()
        };
    }
}

#[cfg(test)]
mod tests {
    use common::model::{Clip, ClipContent, ClipKey, MidiContent, Note, Track};
    use common::scale::{Scale, ScaleChange};

    use crate::app::{AppData, AppEvent, NoteKey, QuantizePitchTarget};

    /// C major の曲に、クリップ a (曲 0 拍: C# 61 と D# 63) と b (曲 8 拍: C# 61) を並べてピアノロールに出し、
    /// **両方のクリップに跨る**選択で a と b の C# を選ぶ (矩形選択と同じく、両クリップの鍵盤行が範囲に入る)。
    /// a の D# は選んでいない。
    fn app_selecting_across_two_clips() -> (AppData, ClipKey, ClipKey) {
        let mut app = crate::test_support::headless_app();
        let (a, b) = (ClipKey { track_id: 1, clip_id: 1 }, ClipKey { track_id: 1, clip_id: 2 });
        app.edit_song(|song| {
            song.tracks.clear();
            song.scale_changes.push(ScaleChange { beat: 0.0, root: 0, scale: Scale::Major });
            let note = |id, start_beat, pitch| Note { id, start_beat, duration_beats: 1.0, pitch, velocity: 100, ..Note::default() };
            let midi = |notes| ClipContent::Midi(MidiContent { notes, next_note_id: 3, ..Default::default() });
            song.clip_contents.insert(101, midi(vec![note(1, 0.5, 61), note(2, 2.5, 63)]));
            song.clip_contents.insert(102, midi(vec![note(1, 0.5, 61)]));
            let clip = |id, start_beat, content_id| Clip { id, start_beat, length_beats: 4.0, content_id, ..Clip::default() };
            song.tracks.push(Track { id: 1, clips: vec![clip(1, 0.0, 101), clip(2, 8.0, 102)], next_clip_id: 3, ..Track::default() });
        });
        app.handle_event(AppEvent::SelectClip { target: a, additive: false });
        app.handle_event(AppEvent::SelectClip { target: b, additive: true });
        app.set_note_selection(&[a, b].map(|clip| NoteKey { clip, note: 1 }));
        assert_eq!(app.shown_pianoroll_clips(), vec![a, b], "前提: 2 クリップを並べて出している");
        assert_eq!(app.selected_note_ids().len(), 2, "前提: 両クリップの C# を選んでいる");
        (app, a, b)
    }

    fn pitches(app: &AppData, key: ClipKey) -> Vec<u8> {
        let song = app.cur.song_doc.song();
        song.clip_notes(song.clip_by_key(key).expect("clip")).iter().map(|n| n.pitch).collect()
    }

    /// 選んだノートをそれぞれの所属クリップで寄せる (以前は 2 つ目のクリップの選択が無視され、代表クリップの同じ番号の
    /// ノートが寄っていた)。
    #[test]
    fn スケール補正はクリップを跨ぐ選択をそれぞれのクリップで寄せる() {
        let (mut app, a, b) = app_selecting_across_two_clips();
        app.handle_event(AppEvent::QuantizePitchesToScale(QuantizePitchTarget::SelectedNotes));
        assert_ne!(pitches(&app, a)[0], 61, "1 つ目のクリップの選んだノートが寄る");
        assert_eq!(pitches(&app, a)[1], 63, "選んでいないノートは動かさない");
        assert_ne!(pitches(&app, b)[0], 61, "2 つ目のクリップの選んだノートも寄る");
        assert_eq!(app.selected_note_ids().len(), 2, "寄せた後も選んだまま");
    }

    /// 歌詞の分配 (L → Enter) はノートの所属クリップへ書く (以前は 2 つ目のクリップのノートへの歌詞が黙って捨てられて
    /// いた)。
    #[test]
    fn 歌詞はクリップを跨いでも所属クリップのノートへ書く() {
        let (mut app, a, b) = app_selecting_across_two_clips();
        let lyric = |app: &AppData, key: ClipKey| {
            let song = app.cur.song_doc.song();
            song.clip_notes(song.clip_by_key(key).expect("clip"))[0].lyric.clone()
        };
        let updates = [(a, "あ"), (b, "い")].map(|(clip, l)| (NoteKey { clip, note: 1 }, Some(l.to_string())));
        app.handle_event(AppEvent::SetNoteLyrics(updates.to_vec()));
        assert_eq!(lyric(&app, a).as_deref(), Some("あ"));
        assert_eq!(lyric(&app, b).as_deref(), Some("い"), "2 つ目のクリップのノートにも書く");
    }

    /// コピーはクリップを跨ぐ選択を全部運び、曲の上の並び (8 拍差) を保つ。
    #[test]
    fn ノートのコピーはクリップを跨ぐ選択を曲の並びのまま運ぶ() {
        let (app, _, _) = app_selecting_across_two_clips();
        let (json, count) = app.copy_notes_clip().expect("copy");
        assert_eq!(count, 2);
        let Some(crate::clipboard::ClipboardPayload::Notes(notes)) =
            crate::clipboard::ClipboardEnvelope::from_json(&json).map(|e| e.payload)
        else {
            panic!("notes payload");
        };
        let starts: Vec<f64> = notes.iter().map(|n| n.start_beat).collect();
        assert_eq!(starts, vec![0.0, 8.0]);
    }

    /// 歌のノートを消すと、本文からもその字が抜け、残ったノートの字はずれない。
    #[test]
    fn 歌のノートを消すと本文の字も抜ける() {
        let (mut app, a, _) = app_selecting_across_two_clips();
        app.edit_song(|song| {
            let note = |id: u32, lyric: &str| Note {
                id,
                start_beat: f64::from(id),
                duration_beats: 1.0,
                pitch: 60,
                lyric: Some(lyric.into()),
                ..Note::default()
            };
            let notes = vec![note(1, "さ"), note(2, "く"), note(3, "ら")];
            let content = MidiContent { notes, next_note_id: 4, lyric_text: "さくら".into(), ..Default::default() };
            song.clip_contents.insert(101, ClipContent::Midi(content));
        });
        app.delete_notes(&[NoteKey { clip: a, note: 2 }]);
        let Some(ClipContent::Midi(content)) = app.cur.song_doc.song().clip_contents.get(&101) else { panic!("midi") };
        assert_eq!(content.lyric_text, "さら");
        assert_eq!(content.notes.iter().map(|n| n.lyric.as_deref()).collect::<Vec<_>>(), [Some("さ"), Some("ら")]);
    }
}
