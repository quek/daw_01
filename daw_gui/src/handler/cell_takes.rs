//! handler::cell_takes — セルへの録音 (`docs/plan_session_cell_recording.md`) の、始まりから曲に入れるまで。
//!
//! 押した意味は [`crate::handler::launcher_press`]、台帳と曲を作る関数は [`crate::state::cell_take`]。いつ始まりいつ終わるかは
//! engine が決めるので、ここは頼んで、届いた知らせで台帳を進めるだけ。

use common::cell_take::{CellTakeEnd, CellTakeFinished, CellTakeProgress, CellTakeRequest, MAX_CELL_TAKES};
use common::model::{AudioSourceId, RecordedWav, RowPlayback, TrackInput, beats_per_bar};
use common::protocol::AudioCommand;

use super::audio_rec::{dropped_note, recorded_frames};
use crate::event_launcher::{LauncherAudioCommand, LauncherRow};
use crate::state::cell_take::{CellTake, REPEAT_PRESS, TakeAudio, TakeCut, TakePlace, bars_up_to, insert_take};
use crate::state::{AppData, LauncherFocus, PlayFrom, PlayRequest, UnwrittenTake};
use crate::widgets::select_modifier::SelectModifier;

/// 録音中のセルの段階 (画面の見え方)。
/// 並びは、まとめセルに出す優先の低い順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TakePhase {
    /// 次の小節の頭を待っている。
    Waiting,
    /// 終わりの小節の区切りを待っている。
    Finishing,
    Recording,
}

/// 録音中のセルの見え方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellTakeView {
    pub take: u64,
    pub phase: TakePhase,
    /// 今が何小節目か (今押して終えたときのセルの長さ)。始まり待ちなら、カウントインの残りの小節数 (その間でなければ `None`)。
    pub bars: Option<u32>,
}

/// 終わったオーディオの録音。
struct TakeSound {
    wav: RecordedWav,
    /// 録っていたときの名前 ([`UnwrittenTake`])。
    kept_name: Option<std::path::PathBuf>,
    /// 欠けた所などの知らせ。
    note: Option<String>,
}

impl AppData {
    fn take_bpm(&self) -> f64 {
        f64::from(self.cur.song_doc.song().bpm)
    }

    fn take_bar(&self) -> f64 {
        beats_per_bar(self.cur.song_doc.song().time_sig)
    }

    // ------------------------------------------------------------------
    // 始める / 終える
    // ------------------------------------------------------------------

    /// トラック `track_id` の入力 `input` を、表示順で `scene_index` 番目の列へ録り始める (§2.1 の 3)。止まっていれば再生も始める。
    pub(crate) fn start_cell_take(&mut self, track_id: u32, scene_index: usize, input: TrackInput) {
        if self.cur.pipc.guard_pending_action.is_some() {
            self.ui_ephemeral.status_message = "このタブを閉じる途中なので、録音を始められません".into();
            return;
        }
        if let Some(reason) = self.offline_render_refuses_play() {
            self.ui_ephemeral.status_message = reason.into();
            return;
        }
        if self.cur.recording.cell_takes.iter().count() >= MAX_CELL_TAKES {
            self.ui_ephemeral.status_message = format!("同時に録れるセルは {MAX_CELL_TAKES} 個までです");
            return;
        }
        self.settle_cell_takes();
        let Some((clip_id, content, source)) = self.cur.song_doc.alloc_cell_ids(track_id, !input.is_midi()) else { return };
        let audio = match source {
            Some(source) => match self.reserve_take_audio(track_id, source, input) {
                Some(audio) => Some(audio),
                None => return,
            },
            None => None,
        };
        let place = TakePlace::at(self.cur.song_doc.song(), scene_index);
        let clip = common::model::ClipKey { track_id, clip_id };
        let bpm = self.take_bpm();
        let takes = &mut self.cur.recording.cell_takes;
        let id = takes.next_id();
        takes.add(CellTake::new(id, clip, content, place, audio, bpm));
        takes.own_row(id);
        // セルを撃ったときと同じく、この行は上部の Rec の始まりでアレンジへ返さない。
        self.recorded_row_was_set(track_id, true);
        self.forget_replaced_cell_home(LauncherRow::Track(track_id), RowPlayback::LauncherStopped);
        if self.cur.transport.is_playing {
            self.reserve_cell_takes();
        } else {
            let count_in = self.arm_count_in();
            // 予約は、再生が本当に始まるときに Play と同じ括りで届く。断られたら台帳ごと捨てる (どちらも `start_transport`)。
            self.start_transport(PlayRequest { count_in, ..PlayRequest::plain(PlayFrom::Home) });
        }
    }

    /// オーディオの録音の書き先を決める。置き場が使えなければ、理由を status に出して `None`。
    fn reserve_take_audio(&mut self, track_id: u32, source: AudioSourceId, input: TrackInput) -> Option<TakeAudio> {
        let sample_rate = self.audio_device.info.as_ref()?.sample_rate;
        let name = self.cur.song_doc.song().track_by_id(track_id)?.name.clone();
        let pitch_semitones = self.recorded_pitch(track_id);
        let (file, path) = self.reserve_take_path(&name)?;
        Some(TakeAudio { source, input, file, path, sample_rate, pitch_semitones, peaks: Vec::new() })
    }

    /// まだ予約していない録音の、始まりの予約を engine へ届ける。先に実体と仮のセルを届ける。
    pub(crate) fn reserve_cell_takes(&mut self) {
        self.flush_song_sync();
        for id in self.unreserved_cell_takes() {
            if let Some(take) = self.cur.recording.cell_takes.get_mut(id) {
                take.reserved = true;
            }
            self.send_launcher_audio(LauncherAudioCommand::RecordCell { take: id });
        }
    }

    pub(crate) fn unreserved_cell_takes(&self) -> Vec<u64> {
        self.cur.recording.cell_takes.active().filter(|t| !t.reserved).map(|t| t.id).collect()
    }

    /// 再生を始められない / 始める前に止めた: 予約を待っていた録音を捨てる。
    pub(crate) fn drop_unreserved_cell_takes(&mut self) {
        for id in self.unreserved_cell_takes() {
            self.withdraw_cell_take(id);
        }
    }

    /// 録音 `id` の場所をもう一度押した: 始まり待ちなら取り消し、録音中なら次の小節の区切りで終える。どちらになるかを決めるのは
    /// engine (画面の状態は遅れるので、取り消しを頼んだときにもう始まっていれば、終わりの予約になる)。
    pub(crate) fn press_cell_take(&mut self, id: u64) {
        let takes = &mut self.cur.recording.cell_takes;
        let owned = |t: &CellTake, takes: &crate::state::cell_take::CellTakes| takes.owner(t.clip.track_id) == Some(id);
        let Some(take) = takes.get(id).filter(|t| t.active()) else { return };
        if take.pressed_at.elapsed() < REPEAT_PRESS || (take.finishing && owned(take, takes)) {
            return;
        }
        if !take.reserved {
            self.withdraw_cell_take(id);
            return;
        }
        let started = take.started();
        if let Some(take) = takes.get_mut(id) {
            take.finishing = true;
        }
        takes.own_row(id);
        if started {
            self.send_launcher_audio(LauncherAudioCommand::RecordCell { take: id });
        } else {
            self.send_audio(AudioCommand::CancelCellTake { project: self.pk(), take_id: id });
        }
    }

    /// 録音のある列のシーンかまとめセルを撃った: 赤いセルをその列のセルとみなす。録音中なら次の区切りでループに移り、始まり
    /// 待ちなら待ちのまま (§2.2)。戻り値 = 撃つ命令の **後ろ** に同じ括りで送るもの (前の予約を、撃つ命令が置き換えるため)。
    pub(crate) fn continue_cell_takes(&mut self, ids: &[u64]) -> Vec<LauncherAudioCommand> {
        let takes = &mut self.cur.recording.cell_takes;
        for &id in ids {
            takes.own_row(id);
            if let Some(take) = takes.get_mut(id) {
                take.finishing |= take.started();
            }
        }
        ids.iter().map(|&take| LauncherAudioCommand::RecordCell { take }).collect()
    }

    // ------------------------------------------------------------------
    // engine とのやり取り
    // ------------------------------------------------------------------

    /// `flush_song_sync` の頭: 場所を曲に合わせ、録音の中身が変わったかを返す。オフライン描画の間は、描いている曲を上書きしないように、
    /// 終わるまで送らない。
    pub(crate) fn cell_takes_need_sync(&mut self) -> bool {
        self.settle_cell_takes();
        if self.offline_render_busy() {
            return false;
        }
        let bpm = self.take_bpm();
        self.cur.recording.cell_takes.take_wire_change(bpm)
    }

    /// 録音の実体を engine に届ける。仮のセルの載った `LoadSong` より先に呼ぶ。
    pub(crate) fn announce_cell_takes(&mut self) {
        let requests: Vec<_> = (self.cur.recording.cell_takes.active_mut().filter(|t| !t.announced))
            .map(|t| {
                t.announced = true;
                CellTakeRequest { take_id: t.id, track_id: t.clip.track_id, clip_id: t.clip.clip_id, audio: t.audio_request() }
            })
            .collect();
        for request in requests {
            self.send_audio(AudioCommand::StartCellTake { project: self.pk(), request });
        }
    }

    pub(crate) fn on_cell_take_progress(&mut self, progress: CellTakeProgress) {
        self.cur.recording.cell_takes.progress(progress);
    }

    pub(crate) fn on_cell_take_finished(&mut self, result: CellTakeFinished) {
        // 台帳に無いのは、こちらで先に捨てた録音 (トラックを消した / 始まる前にやめた)。
        let Some(take) = self.cur.recording.cell_takes.get_mut(result.take_id).filter(|t| t.active()) else { return };
        take.finish(result);
        self.place_finished_cell_takes();
        self.settle_count_in();
    }

    /// 終わった録音を曲に入れる。書き出し / 焼き込みの間は曲を編集できないので、終わるまで台帳に預かる。
    pub(crate) fn place_finished_cell_takes(&mut self) {
        let finished = |t: &CellTake| {
            let result = t.finished.as_ref()?;
            Some((t.id, result.end, result.wav.as_ref().and_then(|w| w.error.clone())))
        };
        let ends: Vec<_> = self.cur.recording.cell_takes.iter().filter_map(finished).collect();
        if ends.is_empty() {
            return;
        }
        let busy = self.offline_render_busy();
        for (id, end, error) in ends {
            match TakeCut::of(end, self.take_bar()) {
                Some(cut) if !busy => self.place_cell_take(id, cut),
                Some(_) => {}
                None => {
                    self.withdraw_cell_take(id);
                    if end == CellTakeEnd::Refused {
                        let why = error.map_or_else(String::new, |e| format!(": {e}"));
                        self.ui_ephemeral.status_message = format!("セルへの録音を始められませんでした{why}");
                    }
                }
            }
        }
    }

    /// 録り終えたセルを曲に入れる。録音 1 つ = 取り消し 1 回 (進行中のドラッグや上部の Rec の step には入れない)。
    fn place_cell_take(&mut self, id: u64, cut: TakeCut) {
        self.settle_cell_takes();
        let takes = &self.cur.recording.cell_takes;
        let Some(take) = takes.get(id).cloned() else { return };
        let sound = match take.audio.as_ref().map(|audio| self.close_take_audio(&take, audio)) {
            Some(None) => return,
            sound => sound.flatten(),
        };
        let takes = &self.cur.recording.cell_takes;
        let row = LauncherRow::Track(take.clip.track_id);
        let owns_row = takes.owner(take.clip.track_id) == Some(id);
        let bpm = self.take_bpm();
        let focus = self.launcher_focus();
        let save = self.cur.song_doc.enter_own_gesture("セルに録音");
        let placed = self.edit_song(|song| insert_take(song, &take, cut, sound.as_ref().map(|s| &s.wav), bpm)).flatten();
        self.cur.song_doc.leave_own_gesture(save);
        // 曲を編集できなかったら、次の機会まで預かったまま。
        let Some(scene_index) = placed else { return };
        self.cur.recording.cell_takes.remove(id);
        self.settle_cell_takes();
        if let (Some(sound), Some(audio)) = (sound, &take.audio) {
            self.cur.recording.unwritten_takes.extend(sound.kept_name.map(|file| UnwrittenTake { source: audio.source, file }));
            // 波形は裏で読む (長い録音で GUI を止めない)。
            self.begin_asset_decode("録音を読み込み中");
            if let Some(note) = sound.note {
                self.ui_ephemeral.status_message = note;
            }
        }
        // 行への最後の操作がこの録音なら、行は録ったセルが受け持つ (§3.3)。知らせが届く前にほかの操作をしていたら、そのまま。
        if owns_row {
            self.set_row_playback(row, RowPlayback::Launcher { clip_id: take.clip.clip_id });
        }
        // 録った空セルに置いてある焦点は、入ったセルを選んだ形にする (Enter と矢印が続けて効くように)。ほかを選んでいれば動かさない。
        let at = LauncherFocus { row, scene_index };
        if focus == Some(at) {
            self.select_launcher_slot(at, SelectModifier::Single, self.cur.launcher.focus_pane);
        }
        // ここで落ちても戻せるよう、すぐ控えに載せる。
        self.write_autosave();
    }

    /// 終わったオーディオの録音のファイルを、曲から参照できるようにする。1 フレームも録れていないか読めなければ、台帳から外し、知らせて
    /// `None`。
    fn close_take_audio(&mut self, take: &CellTake, audio: &TakeAudio) -> Option<TakeSound> {
        let result = take.finished.as_ref().and_then(|f| f.wav.as_ref());
        let (frames, error) = recorded_frames(&audio.file, result);
        let Some(frames) = frames.filter(|frames| *frames > 0) else {
            self.cur.recording.cell_takes.remove(take.id);
            if frames.is_none() {
                self.report_unfinished_takes(std::slice::from_ref(&audio.file));
            } else {
                let why = error.map_or_else(String::new, |e| format!(": {e}"));
                self.ui_ephemeral.status_message = format!("録音できませんでした{why}");
            }
            return None;
        };
        let settled = self.settle_recorded(&audio.file, &audio.path);
        let dropped = result.map_or(0, |r| r.dropped_frames);
        let note = match (error, settled.error) {
            (Some(e), _) => Some(format!("録音が途中で止まったので、録れた所までをセルにしました: {e}")),
            (None, Some(e)) => Some(format!("録音は元の場所のファイルを使っています: {e}")),
            (None, None) => (dropped > 0).then(|| dropped_note(dropped, audio.sample_rate)),
        };
        let wav = RecordedWav { path: settled.path, sample_rate: audio.sample_rate, channels: audio.input.file_channels(), frames };
        Some(TakeSound { wav, kept_name: settled.kept_name, note })
    }

    /// 始まらずに終わった録音を、台帳から外す。何も残さない。
    fn withdraw_cell_take(&mut self, id: u64) {
        let takes = &mut self.cur.recording.cell_takes;
        let Some(take) = takes.get(id) else { return };
        let track = take.clip.track_id;
        let (owned, tell) = (takes.owner(track) == Some(id), take.active() && take.announced);
        let file = take.audio.as_ref().map(|a| a.file.clone());
        takes.remove(id);
        crate::unsaved_place::remove_files(file.as_slice(), "cell take that never started");
        if tell {
            self.send_audio(AudioCommand::CancelCellTake { project: self.pk(), take_id: id });
        }
        // 同じトラックの前の録音がまだ動いていれば、行はそちらのまま。終わりの予約はこの録音が置き換えたので、押し直せば終わる。
        let takes = &mut self.cur.recording.cell_takes;
        let earlier = takes.active().rfind(|t| t.clip.track_id == track).map(|t| t.id);
        if let Some(earlier) = earlier.filter(|_| owned) {
            takes.own_row(earlier);
            takes.get_mut(earlier).into_iter().for_each(|t| t.finishing = false);
        }
        self.settle_count_in();
    }

    /// 録音の場所を今の曲に合わせる (§3.2)。トラックが消えた録音は、知らせずにファイルごと捨てる。
    pub(crate) fn settle_cell_takes(&mut self) {
        let epoch = self.cur.song_doc.edit_epoch();
        let takes = &mut self.cur.recording.cell_takes;
        if !takes.unsettled_since(epoch) {
            return;
        }
        let gone = takes.settle(self.cur.song_doc.song(), epoch);
        for take in gone.iter().filter(|t| t.active() && t.announced) {
            self.send_audio(AudioCommand::CutCellTake { project: self.pk(), take_id: take.id });
        }
        let files: Vec<_> = gone.iter().filter_map(|t| t.audio.as_ref()).map(|a| a.file.clone()).collect();
        crate::unsaved_place::remove_files(&files, "cell take of a deleted track");
        if !gone.is_empty() {
            self.settle_count_in();
        }
    }

    // ------------------------------------------------------------------
    // 途中で終わる (§7)
    // ------------------------------------------------------------------

    /// オフライン描画を始めるので、録音を全部ここで閉じる。結果は描き終わった後に曲に入る。
    pub(crate) fn cut_cell_takes(&mut self) {
        self.drop_unreserved_cell_takes();
        let ids: Vec<u64> = self.cur.recording.cell_takes.active().map(|t| t.id).collect();
        for take_id in ids {
            self.send_audio(AudioCommand::CutCellTake { project: self.pk(), take_id });
        }
    }

    /// engine が居なくなった / 返事をしない: 台帳にある分を、録れた所までのセルにする。始まっていなかったものは捨てる。
    pub(crate) fn salvage_cell_takes(&mut self) {
        let (bpm, now) = (self.take_bpm(), common::mono_time::now_ns());
        for take in self.cur.recording.cell_takes.active_mut() {
            let written = |a: &TakeAudio| common::audio_take::recover_take(&a.file).unwrap_or(0);
            let end = match take.started() {
                true => {
                    let heard = take.beats_of(take.audio.as_ref().map_or(0, written), bpm);
                    CellTakeEnd::Closed { length_beats: take.last_heard_beat(now, bpm).max(heard) }
                }
                false => CellTakeEnd::Withdrawn,
            };
            take.finish(CellTakeFinished { take_id: take.id, end, marks: Vec::new(), wav: None });
        }
        self.place_finished_cell_takes();
        self.settle_count_in();
    }

    /// 閉じる / 終了の前に待つ期限が過ぎても、engine の終わりの知らせが来ない。
    pub(crate) fn settle_overdue_cell_takes(&mut self) {
        let now = std::time::Instant::now();
        if self.cur.recording.cell_takes.active().any(|t| t.wait_until.is_some_and(|until| until <= now)) {
            tracing::warn!("daw_audio did not finish a cell recording in time; keeping what was played");
            self.salvage_cell_takes();
        }
    }

    /// 控えに書く曲に、録っている途中の MIDI のセルを、いま次の小節の区切りで終えた形で足す (オーディオは、終わるまで録音のファイルとして
    /// 残っている)。
    pub(crate) fn put_cell_takes_in_autosave(&self, song: &mut common::model::Song) {
        let (bpm, bar, now) = (self.take_bpm(), self.take_bar(), common::mono_time::now_ns());
        for take in self.cur.recording.cell_takes.iter().filter(|t| t.has_notes()) {
            let so_far = || TakeCut::closed(take.beat_at(now, bpm).unwrap_or(0.0).max(0.0), bar);
            let cut = take.finished.as_ref().and_then(|f| TakeCut::of(f.end, bar)).unwrap_or_else(so_far);
            insert_take(song, take, cut, None, bpm);
        }
    }

    /// 控えを書くべきものがあるか: 未保存の編集か、中身のあるセルの録音。
    #[must_use]
    pub(crate) fn has_unsaved_work(&self) -> bool {
        self.cur.song_doc.is_dirty() || self.cur.recording.cell_takes.iter().any(CellTake::has_notes)
    }

    /// カウントインとそのためのメトロノームは、録音 (上部の Rec とセル) が 1 つも残っていなければ終える。
    pub(crate) fn settle_count_in(&mut self) {
        if self.cur.recording.requested || self.cur.recording.cell_takes.any_active() {
            return;
        }
        if let Some(play) = &mut self.cur.transport.pending_play {
            play.count_in = 0;
        }
        self.restore_metronome();
        self.send_audio(AudioCommand::CancelCountIn { project: self.pk() });
    }

    // ------------------------------------------------------------------
    // 見え方と、置けるかどうか
    // ------------------------------------------------------------------

    /// トラック `track` の行に出す録音中の場所 (表示順の列の位置 → 見え方)。純粋なグループなら、まとめセルが撃つ子の録音を
    /// 重ねる。
    #[must_use]
    pub fn cell_take_views(&self, track: u32) -> std::collections::HashMap<usize, CellTakeView> {
        let mut out = std::collections::HashMap::new();
        if self.cur.recording.cell_takes.iter().next().is_none() {
            return out;
        }
        let song = self.cur.song_doc.song();
        let group = song.track_is_pure_group(track);
        let shown = |t: u32| if group { song.group_launch_tracks(track).any(|c| c.id == t) } else { t == track };
        for take in self.cur.recording.cell_takes.iter().filter(|t| shown(t.clip.track_id)) {
            let Some(index) = take.place.index(song) else { continue };
            let view = self.view_of_take(take);
            let at = out.entry(index).or_insert(view);
            if view.phase > at.phase {
                *at = view;
            }
        }
        out
    }

    /// グループ `group` のまとめセルを撃つと録り終える録音のある列の id。
    pub(crate) fn recorded_scenes_under(&self, group: u32) -> Vec<u32> {
        let takes = &self.cur.recording.cell_takes;
        if !takes.any_active() {
            return Vec::new();
        }
        let song = self.cur.song_doc.song();
        let scene = |t: &CellTake| match t.place {
            TakePlace::Scene(id) if song.group_launch_tracks(group).any(|c| c.id == t.clip.track_id) => Some(id),
            _ => None,
        };
        takes.active().filter_map(scene).collect()
    }

    /// トラック `track` の、表示順で `scene_index` 番目の列を録っていれば、その見え方。
    #[must_use]
    pub fn cell_take_view(&self, track: u32, scene_index: usize) -> Option<CellTakeView> {
        self.cur.recording.cell_takes.at(self.cur.song_doc.song(), track, scene_index).map(|t| self.view_of_take(t))
    }

    /// 行の状態が届いた: 録っている行の予約から、終わる拍を控える (engine が決めた拍。GUI では求め直さない)。
    pub(crate) fn note_cell_take_ends(&mut self) {
        let rows = &self.cur.launcher.running;
        for take in self.cur.recording.cell_takes.active_mut() {
            let key = u64::from(take.clip.track_id) << 32;
            let recording = |r: &&(u64, common::audio_bridge::LauncherRowSnapshot)| {
                r.0 == key && r.1.state == common::audio_bridge::LAUNCHER_STATE_RECORDING && r.1.playing_clip_id == take.clip.clip_id
            };
            if let Some((_, row)) = rows.iter().find(recording) {
                take.ends_at = (row.queued_clip_id != 0).then_some(row.queued_at_beat - row.launch_beat);
            }
        }
    }

    pub(crate) fn view_of_take(&self, take: &CellTake) -> CellTakeView {
        use common::audio_bridge::LAUNCHER_STATE_RECORDING;
        let clip_id = take.clip.clip_id;
        let row = self.launcher_running_row(take.clip.track_id, 0).filter(|r| r.state == LAUNCHER_STATE_RECORDING && r.playing_clip_id == clip_id);
        if !take.started() && row.is_none() {
            #[allow(clippy::cast_possible_truncation)]
            let bars = self.count_in_remaining_bars().map(|bars| bars as u32);
            return CellTakeView { take: take.id, phase: TakePhase::Waiting, bars };
        }
        let ends = take.active() && (take.finishing || row.is_some_and(|r| r.queued_clip_id == clip_id));
        let beat = match take.finished.as_ref().map(|f| f.end) {
            Some(CellTakeEnd::Looped { length_beats } | CellTakeEnd::Closed { length_beats }) => length_beats,
            _ => take.beat_at(common::mono_time::now_ns(), self.take_bpm()).unwrap_or(0.0),
        };
        // 終わったという知らせは、区切りが聞こえてから少し遅れて届く。その間に終わりより先へ数えると、絵が縮んでから普通のセルに替わる。
        let beat = take.ends_at.map_or(beat, |end| beat.min(end));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let bars = bars_up_to(beat, self.take_bar()) as u32;
        CellTakeView { take: take.id, phase: if ends { TakePhase::Finishing } else { TakePhase::Recording }, bars: Some(bars) }
    }

    /// 予約中の標識を光らせる半拍か。カウントインの間はプレイヘッドが止まっているので、残りの拍で点滅させる。
    #[must_use]
    pub fn launcher_blink(&self) -> bool {
        let transport = &self.cur.transport;
        #[allow(clippy::cast_precision_loss)]
        let count_in = (transport.preroll_remaining > 0)
            .then(|| -(transport.preroll_remaining as f64) * self.take_bpm() / 60.0 / f64::from(self.ipc.sample_rate.max(1)));
        count_in.or(transport.playhead_beat).is_none_or(|b| b.rem_euclid(1.0) < 0.5)
    }

    /// 録音でふさがっている場所の全部 (編集の閉包の中で引く用)。
    pub(crate) fn recording_slots(&self) -> Vec<LauncherFocus> {
        let song = self.cur.song_doc.song();
        let slot = |t: &CellTake| Some(LauncherFocus { row: LauncherRow::Track(t.clip.track_id), scene_index: t.place.index(song)? });
        self.cur.recording.cell_takes.iter().filter_map(slot).collect()
    }

    /// 取り込みの行き先 `target` の、既存のトラック。録音中の場所なら `None` (新しいトラックに置く)。
    pub(crate) fn open_import_track(&self, target: crate::app_types::ImportTrackTarget) -> Option<u32> {
        let track = crate::handler::media::existing_import_track(self.cur.song_doc.song(), target)?;
        let cell = crate::handler::media::import_cell_index(target, 0);
        cell.is_none_or(|i| !self.cell_is_recording(LauncherRow::Track(track), i)).then_some(track)
    }

    /// 行 `row` の、表示順で `scene_index` 番目の列は録音でふさがっているか。セルを置く全部の口が、置く前にこれを引く。
    #[must_use]
    pub fn cell_is_recording(&self, row: LauncherRow, scene_index: usize) -> bool {
        match row {
            LauncherRow::Track(track) => {
                self.cur.recording.cell_takes.at(self.cur.song_doc.song(), track, scene_index).is_some()
            }
            LauncherRow::Lane(_) => false,
        }
    }
}

#[cfg(test)]
mod tests;
