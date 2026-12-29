//! handler::audio_rec — オーディオ入力の録音 (r.md #156)。
//!
//! - トラックの「入力」と「モニター」の編集 (インスペクタ)。`Song` の編集なので `edit_song` を通り、
//!   engine へはフレーム末の同期 (`LoadSong`) で届く。
//! - デバイスの入力 ch の一覧 ([`AppData::audio_input_choices`]): インスペクタの「入力」の選択肢。
//! - 録音の開始と終了: 開始で録音待機のオーディオ入力のトラックごとに書き先を決めて engine に渡し
//!   ([`AppData::send_start_recording`])、engine が書き終えたら WAV を素材にしてクリップを置く
//!   ([`AppData::handle_audio_takes_finished`])。音は wire を通らない (不変条件 2)。位置の補正
//!   (入出力のレイテンシ・先読み) は engine が済ませていて、返ってきた拍へそのまま置く。
//! - 録れた音を失わないこと: 閉じる / 終了は録音を止めてクリップになるのを待ち
//!   ([`AppData::stop_recording_before_closing`])、engine が居なくなったら書けた所までをクリップにする
//!   ([`AppData::salvage_recordings_of_lost_engine`])。クリップになれなかったファイルは残して
//!   ([`UNFINISHED_TAKE_SUFFIX`](common::audio_take::UNFINISHED_TAKE_SUFFIX))、場所を知らせる。クリップになったファイルも、
//!   曲の控えか保存を書けるまでその名前を残す ([`UnwrittenTake`])。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::audio_take::{
    AudioTakeProgress, AudioTakeRequest, AudioTakeResult, AudioTakeSegment, AudioTakeSpec, AudioTakesFinished, TAKE_PEAK_FRAMES,
};
pub use common::model::RecordableInputs;
use common::model::{AudioSourceId, AudioSourcePath, InputRules, MonitorMode, RecordedWav, Song, TrackInput};
use common::protocol::AudioCommand;

use crate::event_audio_rec::AudioRecEvent;
use crate::media_dest::{MediaDest, MediaPool};
use crate::state::*;

/// 「入力元」で、MIDI を録れないトラックの既定 (MIDI) の表示 ([`AppData::audio_input_choices`])。
pub const INPUT_UNSET: &str = "未選択";
/// 「入力元」に今の入力が無いときの注記: デバイスに無い入力。
pub const INPUT_MISSING: &str = "無い入力";
/// 「入力元」に今の入力が無いときの注記: そのトラックで録れない入力 (`common::model::InputRules`)。
pub const INPUT_NOT_RECORDABLE: &str = "録れない";

/// 閉じる / 終了の前に、止めた録音の結果を待つ上限。engine は普通なら入出力のレイテンシぶん (数十 ms)、デバイスが止まって
/// いても 1 秒 (`daw_audio::audio_rec::writer` の `ABANDON_AFTER`) で返す。
const TAKE_LIMIT: Duration = Duration::from_secs(3);
/// 上の結果を待つ間の status。
const FINISHING_TAKES: &str = "録音を止めて、クリップにしています…";
/// [`AppData::report_unfinished_takes`] の status の始まり。
const UNFINISHED_TAKES: &str = "クリップになっていない録音のファイルがあります";

/// インスペクタの「入力」の選択肢 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct InputChoice {
    pub input: TrackInput,
    pub label: String,
}

/// インスペクタの「入力」の帯の対象 1 本 ([`AppData::input_targets`])。
#[derive(Debug, Clone, Copy)]
pub struct InputTarget<'s> {
    pub track: &'s common::model::Track,
    /// このトラックで録れる入力の種類 (規則は `common::model::InputRules`)。
    pub kinds: RecordableInputs,
}

/// engine に頼んだ録音 1 回ぶん (結果待ち)。
#[derive(Debug, Clone)]
pub struct PendingAudioTake {
    pub take_id: u64,
    pub tracks: Vec<PendingTakeTrack>,
    /// WAV のサンプルレート (途中経過で届く。`0` = まだ何も届いていない)。
    pub sample_rate: u32,
    /// 途中経過で届いた区間の全部。最後のものがいま録っている区間: WAV のこのフレームから先が、曲のこの拍から。engine が
    /// 居なくなったら、これでクリップにする。
    pub segments: Vec<AudioTakeSegment>,
    /// 閉じる / 終了がこの結果を待っている期限。過ぎた後は待たない (遅れて届けばクリップにする)。
    pub wait_until: Option<Instant>,
}

/// 録音 1 回のうちの 1 トラックぶん。
#[derive(Debug, Clone)]
pub struct PendingTakeTrack {
    pub track_id: u32,
    /// engine が書くファイル (絶対パス)。クリップになったときに `source_path` の名前へ変える。
    pub file: PathBuf,
    /// Song に記録する形 (bundle 相対。未保存なら絶対)。
    pub source_path: AudioSourcePath,
    pub channels: u16,
    /// event に付ける音程 (`AppData::recorded_pitch`)。
    pub pitch_semitones: f32,
    /// 途中経過で届いた長さ (フレーム)。ここまでの折り返しと seek は [`PendingAudioTake::segments`] に全部ある。
    pub known_frames: u64,
    /// WAV に書けなくなった (録っている間の知らせに並べる)。
    pub failed: bool,
}

/// 録り終えて、クリップにできる WAV 1 本。
struct FinishedTake {
    track_id: u32,
    wav: RecordedWav,
    pitch_semitones: f32,
    name: String,
    file: PathBuf,
    /// 録っていたときの名前 ([`AppData::settle_take`])。
    kept_name: Option<PathBuf>,
}

/// 曲から参照できる場所に置いた録音のファイル ([`AppData::settle_recorded`])。
pub(super) struct SettledTake {
    /// 曲に記録する形。
    pub path: AudioSourcePath,
    pub file: PathBuf,
    /// 録っていたときの名前 ([`AppData::settle_take`])。
    pub kept_name: Option<PathBuf>,
    /// 普通の名前にできず、録った場所のファイルを使う理由。
    pub error: Option<String>,
}

/// 録音のファイル `file` に入っているフレーム数 (`None` = 読めない) と、書き終わらなかった理由。`result` = engine の結果。1 フレームも
/// 録れていないファイルは消す。
pub(super) fn recorded_frames(file: &std::path::Path, result: Option<&AudioTakeResult>) -> (Option<u64>, Option<String>) {
    let error = result.map_or_else(|| Some("音声エンジンが書き終えませんでした".to_string()), |r| r.error.clone());
    let frames = match (result, &error) {
        (Some(result), None) => Ok(result.frames),
        // 書き終わらなかった: ファイルに入っている所まで。
        _ => common::audio_take::recover_take(file),
    };
    let frames = frames.inspect_err(|e| tracing::error!(error = %e, path = %file.display(), "cannot read an unfinished audio take"));
    if matches!(frames, Ok(0)) {
        let _ = std::fs::remove_file(file);
    }
    (frames.ok(), error)
}

/// 取りこぼした `frames` フレームを無音で埋めたことの知らせ。
pub(super) fn dropped_note(frames: u64, sample_rate: u32) -> String {
    let ms = frames * 1000 / u64::from(sample_rate.max(1));
    format!("録音の一部を取りこぼしました (約 {ms} ms 無音になっています。ディスクへの書き込みが間に合っていません)")
}

/// 曲を手放す理由 ([`AppData::stop_recording_before_closing`])。録音が、曲を編集できない描画の終わりを待っているときに、どの描画を
/// やめて先にクリップにするかを決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Leaving {
    /// 焼き込みをやめる。書き出し / 解析中のタブは閉じられない ([`AppData::close_tab_now`])。
    CloseTab,
    /// 書き出しと解析もやめる (「保存しますか」でキャンセルしても、やめた書き出しは戻らない)。
    Quit,
    /// `Quit` と同じ。映像の書き手が閉じるのは待たない (画面が無いと、知らせが届かないものもある)。
    EventLoopLost,
}

/// 録音中にレーンへ出す帯。
#[derive(Debug, Clone, PartialEq)]
pub struct LiveTakeRegion {
    pub take_id: u64,
    /// 録っているトラック。
    pub track_ids: Vec<u32>,
    /// 帯の `[始まり, 終わり)` の拍。`None` = まだ録り始めていない (count-in 中)。始まりは録音が始まった位置
    /// (ループで折り返したら折り返し先)、終わりは直近の Tick のプレイヘッド。
    pub span: Option<(f64, f64)>,
    /// 帯の中に描く波形 (途中経過から積む): トラックごとの山 (WAV の先頭から `TAKE_PEAK_FRAMES` フレームごと)。
    pub peaks: Vec<(u32, Vec<u8>)>,
}

impl AppData {
    /// [`AppEvent::AudioRec`](crate::app::AppEvent::AudioRec) の入口。
    pub fn handle_audio_rec_event(&mut self, ev: AudioRecEvent) {
        use AudioRecEvent as E;
        match ev {
            E::SetTrackInput { track_ids, input } => self.set_tracks_input(&track_ids, input),
            E::SetTrackMonitor { track_ids, monitor } => self.set_tracks_monitor(&track_ids, monitor),
        }
    }

    /// インスペクタの「入力 / モニター」が編集するトラック (選んだ順) と、それぞれで録れる入力の種類:
    /// 複数選択ならその全部、そうでなければ cursor track。録れる入力が 1 つも無いトラック (master /
    /// グループのバス / リターン / 画像・映像のトラック、`common::model::InputRules`) は含めない。
    ///
    /// 帯を出すか・帯の対象・選択肢・書き込み先の絞り込みが、1 フレームに 1 回だけ呼んだこの結果を共有する
    /// (規則の表を作るのも、選択中のトラックを引くのも 1 回)。
    #[must_use]
    pub fn input_targets(&self) -> Vec<InputTarget<'_>> {
        let song = self.cur.song_doc.song();
        let selected = &self.cur.selection.selected_track_ids;
        let cursor = self.cursor_track_id();
        let ids: &[u32] = if selected.len() > 1 { selected } else { cursor.as_slice() };
        if ids.is_empty() {
            return Vec::new();
        }
        let rules = InputRules::new(song);
        // 何本も選んでいれば id → トラックの表を 1 回だけ作る (選んだ順は保つ)。
        let by_id: std::collections::HashMap<u32, &common::model::Track> =
            if ids.len() > 1 { song.tracks.iter().map(|t| (t.id, t)).collect() } else { Default::default() };
        ids.iter()
            .filter_map(|id| if ids.len() > 1 { by_id.get(id).copied() } else { song.track_by_id(*id) })
            .map(|track| InputTarget { track, kinds: rules.recordable(track) })
            .filter(|t| t.kinds.any())
            .collect()
    }

    /// 今開いているデバイスで **engine に届いている** 入力 ch (`(デバイスの ch 番号, 名前)`、ch 番号順)。
    /// デバイスにあっても開いていない ch (設定の入力 ch の範囲の外) は含めない — 選んでも無音しか来ない。
    #[must_use]
    pub fn device_inputs(&self) -> Vec<(u16, &str)> {
        let Some(info) = self.audio_device.info.as_ref() else { return Vec::new() };
        info.input_channels
            .iter()
            .filter(|c| info.input_is_active(c.index))
            .map(|c| (c.index, c.name.as_str()))
            .collect()
    }

    /// 入力 `input` の ch が全部 engine に届いているか (MIDI は常に真)。
    #[must_use]
    pub fn track_input_available(&self, input: TrackInput) -> bool {
        let active = |ch: u16| self.audio_device.info.as_ref().is_some_and(|i| i.input_is_active(ch));
        input.audio_channels().is_none_or(|(l, r)| active(l) && active(r))
    }

    /// 「入力元」の選択肢: 録れる種類 (`kinds`) のうち、MIDI、デバイスの入力 ch (モノ)、隣り合う 2 ch
    /// (ステレオ、1+2 / 3+4 …)。`current` (いま選ばれている入力) が選択肢に無ければ、末尾に「無い入力」
    /// (デバイスに無い) / 「録れない」(そのトラックで意味が無い) として足す (黙って別の入力に付け替えない)。
    ///
    /// ただし MIDI を録れないトラックの MIDI は「未選択」と出す: `TrackInput` の既定は MIDI なので、音声だけの
    /// トラック (取り込んだ音声 / 効果だけのトラック) は誰も選んでいないのに MIDI を持っている。それを
    /// 「録れない」と出すと、何も触っていない普通の状態が警告に見える。選べば書けるのは録れるトラックだけ
    /// (インスペクタの書き込み側が絞る) なので、この項目を選んでも何も変わらない。
    #[must_use]
    pub fn audio_input_choices(&self, current: &[TrackInput], kinds: RecordableInputs) -> Vec<InputChoice> {
        let mut out = Vec::new();
        if kinds.midi {
            out.push(InputChoice { input: TrackInput::Midi, label: TrackInput::Midi.label() });
        }
        let inputs = if kinds.audio { self.device_inputs() } else { Vec::new() };
        for &(channel, name) in &inputs {
            let input = TrackInput::AudioMono { channel };
            let label = if name.is_empty() { input.label() } else { format!("{} ({name})", input.label()) };
            out.push(InputChoice { input, label });
        }
        // ステレオの組は ch 番号の偶数始まり (1+2 / 3+4 …) で、両方が届いているものだけ。
        for &(left, _) in inputs.iter().filter(|(ch, _)| ch % 2 == 0) {
            let input = TrackInput::AudioStereo { left };
            if self.track_input_available(input) {
                out.push(InputChoice { input, label: format!("{} (ステレオ)", input.label()) });
            }
        }
        for &input in current {
            if !out.iter().any(|c| c.input == input) {
                let label = if input.is_midi() && !kinds.midi {
                    INPUT_UNSET.to_string()
                } else {
                    let why = if kinds.allows(input) { INPUT_MISSING } else { INPUT_NOT_RECORDABLE };
                    format!("{} ({why})", input.label())
                };
                out.push(InputChoice { input, label });
            }
        }
        out
    }

    /// 録音の開始を engine へ送る。録音待機でオーディオ入力のトラックがあれば、**先に** その書き先を渡す
    /// (`StartAudioTakes` → `StartRecording` の順。engine は届いた順に消費する)。
    /// **`StartRecording` を送るのはここだけ** (パンチイン / 停止からの録音 / 読み込み待ち明けの録音)。
    /// 録るトラックは、録音の開始でアレンジへ返す。止まった所から始めるなら、続く `Play` と同じ `send_atomic` の中で呼ぶ
    /// (engine は、再生していない間に届いた「返す」を捨てる)。
    pub(crate) fn send_start_recording(&mut self) {
        let audio = self.request_audio_takes();
        self.send_audio(AudioCommand::StartRecording { project: self.pk() });
        self.start_recorded_rows(audio);
    }

    /// 録音待機でオーディオ入力のトラックごとに WAV の書き先を決め、engine に録音を頼む。
    /// 置き場は取り込んだ音声と同じ (`samples/`。未保存ならこの文書の置き場)。
    /// 録るのは、音声入力がそのトラックで **効く** ものだけ (`common::model::InputRules::effective_input`。インスペクタの
    /// 入力の帯・engine のモニターと同じ規則): 画像を置いた / グループのバスやリターンになったトラックは、音声入力を
    /// 保存したまま待機していても録らない (無音のクリップを作らない)。外したトラックは status に名前を出す。
    /// 戻り値 = 実際に録るトラック。
    fn request_audio_takes(&mut self) -> Vec<u32> {
        let song = self.cur.song_doc.song();
        let rules = InputRules::new(song);
        let mut wanted: Vec<(u32, String, TrackInput)> = Vec::new();
        let mut not_recordable = Vec::new();
        for t in song.tracks.iter().filter(|t| t.armed && !t.input.is_midi() && song.track_effectively_enabled(t.id)) {
            if rules.effective_input(t).is_some() {
                wanted.push((t.id, t.name.clone(), t.input));
            } else {
                not_recordable.push(song.track_display_name(t.id).into_owned());
            }
        }
        let mut tracks = Vec::new();
        let mut takes = Vec::new();
        let mut missing = Vec::new();
        for (track_id, name, input) in wanted {
            // デバイスに無い入力は録らない (無音のクリップを作らない)。黙って別の ch へ付け替えもしない。
            if !self.track_input_available(input) {
                missing.push(format!("{name} ({})", input.label()));
                continue;
            }
            // 置き場が使えなければ `reserve_take_path` が理由を status に出している。
            let Some((file, source_path)) = self.reserve_take_path(&name) else { continue };
            tracks.push(PendingTakeTrack {
                track_id,
                file: file.clone(),
                source_path,
                channels: input.file_channels(),
                pitch_semitones: self.recorded_pitch(track_id),
                known_frames: 0,
                failed: false,
            });
            takes.push(AudioTakeSpec { track_id, input, path: file });
        }
        let mut skipped = Vec::new();
        if !missing.is_empty() {
            skipped.push(format!("入力がデバイスに無いため録音しません: {}", missing.join(" / ")));
        }
        if !not_recordable.is_empty() {
            skipped.push(format!("このトラックでは音声を録れないため録音しません: {}", not_recordable.join(" / ")));
        }
        if !skipped.is_empty() {
            self.ui_ephemeral.status_message = skipped.join(" ・ ");
        }
        if takes.is_empty() {
            return Vec::new();
        }
        let track_ids: Vec<u32> = tracks.iter().map(|t| t.track_id).collect();
        let rec = &mut self.cur.recording;
        let take_id = rec.next_audio_take_id;
        rec.next_audio_take_id = take_id.wrapping_add(1);
        rec.audio_rec_region = Some(LiveTakeRegion {
            take_id,
            track_ids: track_ids.clone(),
            span: None,
            peaks: Vec::new(),
        });
        rec.audio_takes.push(PendingAudioTake {
            take_id,
            tracks,
            sample_rate: 0,
            segments: Vec::new(),
            wait_until: None,
        });
        self.send_audio(AudioCommand::StartAudioTakes { project: self.pk(), request: AudioTakeRequest { take_id, takes } });
        track_ids
    }

    /// 書き出し / 焼き込みの間預かっていた結果を、終わっていればクリップにする。
    fn place_deferred_takes(&mut self) {
        self.place_finished_cell_takes();
        if self.offline_render_busy() {
            return;
        }
        for result in std::mem::take(&mut self.cur.recording.deferred_audio_takes) {
            self.handle_audio_takes_finished(result);
        }
    }

    /// Tick ごと: 録音中の帯をプレイヘッドまで伸ばす。録り終えた帯は、クリップが置かれるまでそのまま残す
    /// (止めた瞬間に帯が消えてからクリップが出る、にしない)。書き出しの間預かっていた結果は、終わったらクリップにする。
    pub(crate) fn audio_rec_tick(&mut self, playhead_beat: f64) {
        self.place_deferred_takes();
        let live = self.cur.recording.live;
        let Some(region) = self.cur.recording.audio_rec_region.as_mut() else { return };
        if !live {
            return;
        }
        region.span = Some(match region.span {
            // 進んだ。
            Some((start, end)) if playhead_beat >= end => (start, playhead_beat),
            // 戻った (ループの折り返し / seek) か、録り始め。
            _ => (playhead_beat, playhead_beat),
        });
    }

    /// `AudioEvent::AudioTakeProgress`: 録音中の波形の山と区間が増えた。帯に積む (もう別の録音に替わっていたら捨てる)。
    pub(crate) fn handle_audio_take_progress(&mut self, progress: AudioTakeProgress) {
        if let Some(take) = self.cur.recording.audio_takes.iter_mut().find(|t| t.take_id == progress.take_id) {
            take.sample_rate = progress.sample_rate;
            take.segments.extend_from_slice(&progress.new_segments);
            // engine は、WAV に書いた所までの区間を山と同じ便に載せる。
            for t in &progress.tracks {
                if let Some(track) = take.tracks.iter_mut().find(|p| p.track_id == t.track_id) {
                    track.known_frames += t.peaks.len() as u64 * u64::from(TAKE_PEAK_FRAMES);
                }
            }
            if !progress.failures.is_empty() {
                self.report_failing_tracks(&progress);
            }
        }
        let region = self.cur.recording.audio_rec_region.as_mut().filter(|r| r.take_id == progress.take_id);
        let Some(shown) = region.map(|r| &mut r.peaks) else { return };
        for t in progress.tracks {
            match shown.iter_mut().find(|(id, _)| *id == t.track_id) {
                Some((_, peaks)) => peaks.extend(t.peaks),
                None => shown.push((t.track_id, t.peaks)),
            }
        }
    }

    /// 録っている途中で書けなくなったトラックを、その場で知らせる。録音は止めない (ほかのトラックは録れている)。演奏中は目に
    /// 入らないこともあるので、録り終えたときにも出す。
    fn report_failing_tracks(&mut self, progress: &AudioTakeProgress) {
        let Some(take) = self.cur.recording.audio_takes.iter_mut().find(|t| t.take_id == progress.take_id) else { return };
        for f in &progress.failures {
            if let Some(track) = take.tracks.iter_mut().find(|p| p.track_id == f.track_id) {
                track.failed = true;
            }
        }
        // 知らせは 1 行なので、前に書けなくなったトラックも並べる。
        let song = self.cur.song_doc.song();
        let failed = take.tracks.iter().filter(|t| t.failed);
        let names: String = failed.filter_map(|t| song.track_by_id(t.track_id)).map(|t| format!("「{}」", t.name)).collect();
        if let Some(f) = progress.failures.last().filter(|_| !names.is_empty()) {
            self.ui_ephemeral.status_message = format!("{names}はこの先を録れていません: {}", f.error);
        }
    }

    /// `AudioEvent::AudioTakesFinished`: engine が録音を書き終えた。WAV を素材にして、録った区間にクリップを置く
    /// (録った全トラックぶんで 1 undo step)。
    pub(crate) fn handle_audio_takes_finished(&mut self, result: AudioTakesFinished) {
        // 書き出し / 焼き込みの間は曲を編集できない (`edit_song` が拒否する)。捨てずに終わるまで預かる。
        if self.offline_render_busy() {
            self.cur.recording.deferred_audio_takes.push(result);
            return;
        }
        let rec = &mut self.cur.recording;
        let Some(i) = rec.audio_takes.iter().position(|t| t.take_id == result.take_id) else {
            tracing::warn!(take = result.take_id, "AudioTakesFinished with no pending take; ignoring");
            return;
        };
        let pending = rec.audio_takes.remove(i);
        if rec.audio_rec_region.as_ref().is_some_and(|r| r.take_id == result.take_id) {
            rec.audio_rec_region = None;
        }

        let song = self.cur.song_doc.song();
        let mut wavs: Vec<FinishedTake> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut left: Vec<PathBuf> = Vec::new();
        let mut not_moved: Vec<String> = Vec::new();
        let mut dropped_frames = 0_u64;
        for p in &pending.tracks {
            let take = result.takes.iter().find(|take| p.track_id == take.track_id && p.file == take.path);
            let (frames, error) = recorded_frames(&p.file, take);
            errors.extend(error);
            let Some(frames) = frames else {
                left.push(p.file.clone());
                continue;
            };
            // 何も録れなかった (count-in 中の取り消し / 最初から書けなかった)。
            if frames == 0 {
                continue;
            }
            // 曲のどこで録ったか分からない (始まりの知らせが届く前に engine が居なくなった)。
            if result.segments.is_empty() {
                left.push(p.file.clone());
                continue;
            }
            let SettledTake { path, file, kept_name, error } = self.settle_recorded(&p.file, &p.source_path);
            not_moved.extend(error);
            dropped_frames += take.map_or(0, |t| t.dropped_frames);
            let name = song.track_by_id(p.track_id).map_or_else(String::new, |t| format!("{} 録音", t.name));
            let wav = RecordedWav {
                path,
                sample_rate: result.sample_rate,
                channels: p.channels,
                frames,
            };
            wavs.push(FinishedTake { track_id: p.track_id, wav, pitch_semitones: p.pitch_semitones, name, file, kept_name });
        }

        // 録音の step は MIDI の録音 (`GestureOwner::RecordingTake`) とは別 — engine の書き終わりは録音を閉じた
        // 後に届く。進行中のドラッグの bracket にも入れない。
        let gesture = self.cur.song_doc.enter_own_gesture("オーディオを録音");
        let segments = &result.segments;
        let place = |song: &mut Song| -> Vec<Option<AudioSourceId>> {
            wavs.iter().map(|t| song.place_recorded_take(t.track_id, t.wav.clone(), segments, t.pitch_semitones, &t.name)).collect()
        };
        // 1 本も録れていなければ、空の undo step を積まない。
        let placed = if wavs.is_empty() { None } else { self.edit_song(place) }.unwrap_or_default();
        self.cur.song_doc.leave_own_gesture(gesture);
        let mut count = 0;
        for (take, source) in wavs.into_iter().zip(placed) {
            if let Some(source) = source {
                count += 1;
                self.cur.recording.unwritten_takes.extend(take.kept_name.map(|file| UnwrittenTake { source, file }));
            } else {
                // 録音中にトラックが消えた: 置き先が無いので素材にしない。
                let files: Vec<PathBuf> = take.kept_name.into_iter().chain([take.file]).collect();
                crate::unsaved_place::remove_files(&files, "take of a deleted track");
            }
        }
        if count > 0 {
            // 波形は裏で読む (長い録音で GUI を止めない)。
            self.begin_asset_decode("録音を読み込み中");
            // ここで落ちてもクリップごと戻せるよう、すぐ控えに載せる。書けたら、録っていたときの名前を消す。
            self.write_autosave();
        }

        if !left.is_empty() {
            self.report_unfinished_takes(&left);
        } else if let Some(e) = errors.first() {
            let kept = if count > 0 { "録音が途中で止まったので、録れた所までをクリップにしました" } else { "録音できませんでした" };
            self.ui_ephemeral.status_message = format!("{kept}: {e}");
        } else if let Some(e) = not_moved.first() {
            self.ui_ephemeral.status_message = format!("録音は元の場所のファイルを使っています ({} 本): {e}", not_moved.len());
        } else if dropped_frames > 0 {
            self.ui_ephemeral.status_message = dropped_note(dropped_frames, result.sample_rate);
        } else if result.segments_dropped > 0 {
            self.ui_ephemeral.status_message =
                "録音中の折り返しが多すぎて、後ろの周がクリップに分かれていません".into();
        }
    }

    /// 録ったファイル `file` を、曲に記録するパス `path` の普通の名前にする。録っている間に別のフォルダへ Save As していれば、新しい
    /// フォルダへ置く。置けなければ、録った場所のファイルを使う。
    pub(super) fn settle_recorded(&self, file: &std::path::Path, path: &AudioSourcePath) -> SettledTake {
        let mut file = file.to_path_buf();
        match self.settle_take(&mut file, path) {
            Ok(kept_name) => SettledTake { path: path.clone(), file, kept_name, error: None },
            Err(e) => SettledTake { path: AudioSourcePath::Absolute(file.clone()), file, kept_name: None, error: Some(e) },
        }
    }

    /// daw_audio が居なくなった (crash / デバイスの切り替えでの起こし直し) 後、全タブの結果待ちの録音を、書けた所までクリップに
    /// する (1 秒ごとに flush しているので、ほぼ直前まで入っている)。**古い daw_audio が終わってから呼ぶ**。
    ///
    /// 戻り値は知らせ (無ければ空)。起こし直した結果の知らせと並べて出すのは呼び出し側 ([`Self::append_status`])。
    #[must_use]
    pub(crate) fn salvage_recordings_of_lost_engine(&mut self) -> String {
        let status = std::mem::take(&mut self.ui_ephemeral.status_message);
        self.for_each_tab(Self::salvage_recordings);
        std::mem::replace(&mut self.ui_ephemeral.status_message, status)
    }

    fn salvage_recordings(&mut self) {
        self.cur.recording.audio_rec_region = None;
        self.place_deferred_takes();
        self.salvage_cell_takes();
        // 書き出しの間預かっている結果は、いつもの道でクリップになる。
        let deferred = &self.cur.recording.deferred_audio_takes;
        let is_lost = |t: &&PendingAudioTake| !deferred.iter().any(|r| r.take_id == t.take_id);
        let lost: Vec<PendingAudioTake> = self.cur.recording.audio_takes.iter().filter(is_lost).cloned().collect();
        for take in lost {
            tracing::warn!(?take, "daw_audio went away before finishing an audio take; keeping what was written");
            let segments = self.segments_with_lost_wraps(&take);
            self.handle_audio_takes_finished(AudioTakesFinished {
                take_id: take.take_id,
                sample_rate: take.sample_rate,
                segments,
                segments_dropped: 0,
                takes: Vec::new(),
            });
        }
    }

    /// engine と一緒に失われた折り返しを補った、`take` の区間。engine は区間を 100 ms ごとに知らせるので、その間の折り返しは
    /// 届かない。補わないと、折り返した後の音が、ループの終わりを越えて次のクリップを削る。engine が折り返すのは終わりを含む
    /// ブロックの末尾なので、補った位置は 1 ブロック (21 ms) まで早い。
    fn segments_with_lost_wraps(&self, take: &PendingAudioTake) -> Vec<AudioTakeSegment> {
        let mut segments = take.segments.clone();
        let song = self.cur.song_doc.song();
        let (Some(last), Some((start, end))) = (segments.last().copied(), self.looped_span()) else { return segments };
        let frame_at = |beat| common::automation::beats_to_samples(song, take.sample_rate, beat);
        let lap = frame_at(end).saturating_sub(frame_at(start));
        let mut wrap = last.file_frame + frame_at(end).saturating_sub(frame_at(last.start_beat));
        // 終わりを過ぎても折り返していない (ループの後ろを録っている / 後からループを付けた)。
        let block = common::process_data::MAX_FRAMES as u64;
        let known = take.tracks.iter().map(|t| t.known_frames).max().unwrap_or(0);
        if lap == 0 || last.start_beat >= end || wrap + block < known {
            return segments;
        }
        let written = |t: &PendingTakeTrack| common::audio_take::recover_take(&t.file).unwrap_or(0);
        let frames = take.tracks.iter().map(written).max().unwrap_or(0);
        while wrap < frames {
            segments.push(AudioTakeSegment { file_frame: wrap, start_beat: start });
            wrap += lap;
        }
        segments
    }

    /// 録った音のクリップが書き出し / 解析の終わりを待っているので、やめる。映像の書き出しは、書き手のスレッドが閉じて
    /// `ExportFinished` が届くまで続く。
    fn stop_exports_holding_takes(&mut self, leaving: Leaving) {
        self.abort_loudness_analysis("録音をクリップにするため、ラウドネス解析を中止しました".into());
        self.abort_audio_export("録音をクリップにするため、書き出しを中止しました".into());
        if !self.export_or_analysis_busy() {
            return;
        }
        let cancelled = self.cur.transport.export_cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
        self.cancel_inflight_video_export();
        if leaving == Leaving::EventLoopLost {
            self.cur.transport.export_stage = None;
        } else if !cancelled {
            // 長い映像は閉じるのに時間が掛かる。終了シーケンスが待つのと同じだけ待つ。
            let until = Some(Instant::now() + crate::shutdown::DRAIN_TIMEOUT);
            self.cur.recording.audio_takes.iter_mut().for_each(|t| t.wait_until = until);
            self.cur.recording.cell_takes.iter_mut().for_each(|t| t.wait_until = until);
        }
    }

    /// このタブを閉じる / 終了する前: 録音中なら止め、録った音がクリップになるのを待つ。`true` = まだ待つ
    /// ([`TAKE_LIMIT`] まで)。待ち切れなかった録音はファイルのまま残し、場所を知らせる。セルへの録音は、台帳にある所までを
    /// セルにする ([`Self::settle_overdue_cell_takes`])。
    pub(crate) fn stop_recording_before_closing(&mut self, leaving: Leaving) -> bool {
        // 1 度止めたセルの録音は、期限を持っている。
        let cells = self.cur.recording.cell_takes.active().any(|t| t.wait_until.is_none());
        if self.cur.recording.requested || cells {
            self.stop();
        }
        let waits = !self.cur.recording.audio_takes.is_empty() || self.cur.recording.cell_takes.iter().next().is_some();
        if leaving != Leaving::CloseTab && waits {
            self.stop_exports_holding_takes(leaving);
        }
        let until = Instant::now() + TAKE_LIMIT;
        for take in &mut self.cur.recording.audio_takes {
            take.wait_until.get_or_insert(until);
        }
        for take in self.cur.recording.cell_takes.iter_mut() {
            take.wait_until.get_or_insert(until);
        }
        self.settle_overdue_cell_takes();
        // 焼き込みは閉じるときに中止する (`close_tab_now`)。録った音が終わりを待っているなら、先に中止して置く。
        let deferred = !self.cur.recording.deferred_audio_takes.is_empty()
            || self.cur.recording.cell_takes.iter().any(|t| !t.active());
        if deferred && !self.export_or_analysis_busy() {
            self.cancel_glue_bake("録音をクリップにするため、Glue の焼き込みを中止しました");
            self.abort_bounce();
            self.place_deferred_takes();
        }
        if self.cur.recording.is_unsettled() {
            self.ui_ephemeral.status_message = FINISHING_TAKES.into();
            return true;
        }
        let left: Vec<PathBuf> = self.cur.recording.take_files().cloned().collect();
        self.report_unfinished_takes(&left);
        false
    }

    /// 録音の終わりを待っていた「閉じる / 終了」の続き (全タブ)。どの event の後にも呼ばれる — engine が応答しないタブには
    /// Tick も来ない。plugin の state も待っていれば、そちらの応答が続ける ([`Self::advance_state_queue`])。
    pub(crate) fn resume_guards_after_takes(&mut self) {
        let waits = |ps: &crate::state::ProjectState| ps.pipc.guard_pending_action.is_some();
        if !waits(&self.cur) && !self.tabs.parked.iter().any(waits) {
            return;
        }
        self.for_each_tab(|app| {
            if app.cur.pipc.guard_pending_action.is_none() {
                return;
            }
            app.settle_overdue_cell_takes();
            app.place_deferred_takes();
            // ほかのことを聞いている間は残す (`request_guarded_action` が捨てる)。
            let asking = app.ui_ephemeral.dirty_guard.is_some() || app.ui_ephemeral.guard_after_save.is_some();
            if asking
                || !app.cur.pipc.pending_state_queue.is_empty()
                || app.cur.recording.is_unsettled()
            {
                return;
            }
            // 後ろに足された知らせ (`announce_ended_recordings` など) は残す。
            if let Some(rest) = app.ui_ephemeral.status_message.strip_prefix(FINISHING_TAKES) {
                app.ui_ephemeral.status_message = rest.to_string();
            }
            app.advance_state_queue();
        });
    }

    /// 今の status の後ろに `note` を並べる。
    pub(crate) fn append_status(&mut self, note: &str) {
        let status = &mut self.ui_ephemeral.status_message;
        if !status.is_empty() && !note.is_empty() {
            status.push_str(" — ");
        }
        status.push_str(note);
    }

    /// status を `message` にする。録音のファイルの場所を知らせていたら、消さずに後ろへ並べる。
    pub(crate) fn set_status_beside_takes(&mut self, message: String) {
        let before = std::mem::replace(&mut self.ui_ephemeral.status_message, message);
        if before.starts_with(UNFINISHED_TAKES) {
            self.append_status(&before);
        }
    }

    /// クリップになっていない録音のファイルの場所を知らせる。取り込めば全部鳴るよう、WAV の長さも直しておく。
    pub(crate) fn report_unfinished_takes(&mut self, files: &[PathBuf]) {
        let Some(first) = files.first() else { return };
        for file in files {
            if let Err(e) = common::audio_take::recover_take(file) {
                tracing::warn!(error = %e, path = %file.display(), "cannot repair the length of an unfinished audio take");
            }
        }
        tracing::warn!(?files, "audio takes that did not become clips are kept as files");
        let more = if files.len() > 1 { format!(" ほか {} 件", files.len() - 1) } else { String::new() };
        self.ui_ephemeral.status_message = format!("{UNFINISHED_TAKES}: {}{more}", first.display());
    }

    /// 開いた曲のフォルダと置き場に、前に途中で終わった録音が残っていれば知らせる。
    pub(crate) fn report_unfinished_takes_of_cur(&mut self) {
        let project_dir = self.project_dir();
        let mut found = self.ui_prefs.app_dirs.as_ref().map_or_else(Vec::new, |dirs| {
            crate::unsaved_place::unfinished_takes(dirs, self.cur.song_doc.unsaved.id())
        });
        if let Some(dir) = &project_dir {
            let samples = MediaDest::bundle(dir, MediaPool::Samples).dir();
            found.extend(common::audio_take::unfinished_takes_in(&samples));
        }
        if found.is_empty() {
            return;
        }
        // ほかのタブが録っている最中か、まだ控えに書けていないもの (Save As の後に元の曲を開いた)。
        let tabs = || std::iter::once(&self.cur).chain(&self.tabs.parked);
        let held = |f: &PathBuf| tabs().any(|ps| ps.recording.held_files().any(|t| t == f));
        let sources = self.cur.song_doc.song().media.audio_sources.values();
        let used: Vec<PathBuf> = sources.filter_map(|s| s.path.resolve(project_dir.as_deref())).collect();
        // `used` にあるのは、名前を変えられず、そのままクリップになったもの。
        found.retain(|f| !used.contains(f) && !held(f));
        // クリップになって曲も書けた後、録っていたときの名前を消す前に落ちたもの。
        let written = |f: &PathBuf| common::audio_take::finished_take_name(f).is_some_and(|name| used.contains(&name) && name.is_file());
        let (written, found): (Vec<PathBuf>, Vec<PathBuf>) = found.into_iter().partition(written);
        crate::unsaved_place::remove_files(&written, "take name left after its song was written");
        self.report_unfinished_takes(&found);
    }

    /// `track_ids` の入力を `input` に揃える (1 undo step、変化が無ければ何もしない)。
    fn set_tracks_input(&mut self, track_ids: &[u32], input: TrackInput) {
        self.edit_song_checked(|song| {
            let mut changed = false;
            for t in song.tracks.iter_mut().filter(|t| track_ids.contains(&t.id)) {
                changed |= t.input != input;
                t.input = input;
            }
            changed
        });
    }

    /// `track_ids` のモニターを `monitor` に揃える (1 undo step、変化が無ければ何もしない)。
    fn set_tracks_monitor(&mut self, track_ids: &[u32], monitor: MonitorMode) {
        self.edit_song_checked(|song| {
            let mut changed = false;
            for t in song.tracks.iter_mut().filter(|t| track_ids.contains(&t.id)) {
                changed |= t.monitor != monitor;
                t.monitor = monitor;
            }
            changed
        });
    }
}

#[cfg(test)]
pub(crate) mod tests;
