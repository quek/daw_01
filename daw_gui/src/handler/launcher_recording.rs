//! アレンジへ録る行を、録音の始まりでランチャーからアレンジへ返す。

use common::model::{AutomationLaneKey, RowPlayback};
use common::protocol::{ArrangerReturn, RowRecording};

use crate::event_launcher::{LauncherAudioCommand, LauncherRow};
use crate::state::{AppData, RecordedRow};

impl AppData {
    /// 録音の開始を送った: `audio` (オーディオ入力から録るトラック) と録音待機の MIDI のトラックを、録音の始まりで
    /// アレンジへ返す (録ったクリップが、止めた後の再生で鳴るように)。返すのは録る行だけで、グループの子孫へは広げない。
    /// 読み込み待ちで録音を預かっている間に手で撃った行は、返さずセルのまま鳴らす。
    pub(crate) fn start_recorded_rows(&mut self, audio: Vec<u32>) {
        self.cur.recording.recorded_rows.clear();
        self.set_recorded_tracks(audio.into_iter().map(|track| (track, true)).chain(self.midi_recorded_tracks()).collect());
        self.cur.recording.fired_before_recording.clear();
    }

    /// 録音中の 1 刻み: MIDI は打鍵ごとに今の録音待機のトラックへ録るので、録る行も今の待機に合わせる。録音が始まっていれば、
    /// engine が返した行を `Song` にも書く (カウントインの間は元のまま)。
    pub(crate) fn sync_recorded_rows(&mut self) {
        let audio = self.cur.recording.recorded_rows.iter().filter(|r| r.audio).map(|r| (r.track, true));
        self.set_recorded_tracks(audio.chain(self.midi_recorded_tracks()).collect());
        if !self.cur.recording.live {
            return;
        }
        let rows = &mut self.cur.recording.recorded_rows;
        let returned: Vec<u32> = rows.iter_mut().filter_map(|r| std::mem::take(&mut r.returning).then_some(r.track)).collect();
        for track in returned {
            self.set_row_playback(LauncherRow::Track(track), RowPlayback::Arranger);
        }
    }

    /// 録音を閉じた: どの行ももう録っていない。始まる前に閉じたなら、engine だけが先に返していた行も元へ戻る。
    pub(crate) fn end_recorded_rows(&mut self) {
        self.set_recorded_tracks(Vec::new());
    }

    /// トラックの行の主導権を書いた (`fires` = セルを撃った)。録音の開始を待つ間に撃ったセルは、自動で返すのより優先する。
    /// 始まる前に止めたら (■・Gate の離し)、鳴らし続けるセルはもう無いので、やはり録音の始まりで返す。
    pub(super) fn recorded_row_was_set(&mut self, track: u32, fires: bool) {
        let waits = self.cur.transport.waits_to_record();
        let recording = &mut self.cur.recording;
        if waits {
            recording.fired_before_recording.retain(|t| *t != track);
            recording.fired_before_recording.extend(fires.then_some(track));
        }
        let live = recording.live;
        if let Some(r) = recording.recorded_rows.iter_mut().find(|r| r.track == track)
            && r.returning == fires
            && (fires || !live)
        {
            r.returning = !fires;
            let recording = if fires { RowRecording::Stay } else { RowRecording::Return };
            self.send_launcher_audio(LauncherAudioCommand::SetRowRecording { track, recording });
        }
    }

    fn midi_recorded_tracks(&self) -> impl Iterator<Item = (u32, bool)> + use<> {
        self.midi_armed_track_ids().into_iter().map(|track| (track, false))
    }

    /// 録る行の一覧を `tracks` (トラック、オーディオか) に揃え、増えた行と減った行を engine へ伝える。
    fn set_recorded_tracks(&mut self, tracks: Vec<(u32, bool)>) {
        let recording = &mut self.cur.recording;
        let (rows, fired) = (&mut recording.recorded_rows, &recording.fired_before_recording);
        let mut changes = Vec::new();
        rows.retain(|r| {
            let stays = tracks.contains(&(r.track, r.audio));
            if !stays {
                changes.push(LauncherAudioCommand::SetRowRecording { track: r.track, recording: RowRecording::Off });
            }
            stays
        });
        for (track, audio) in tracks {
            if !rows.iter().any(|r| r.track == track) {
                // セルへ録っている行は、録ったセルが受け持つ。
                let returning = !fired.contains(&track) && !recording.cell_takes.records_track(track);
                rows.push(RecordedRow { track, audio, returning });
                let recording = if returning { RowRecording::Return } else { RowRecording::Stay };
                changes.push(LauncherAudioCommand::SetRowRecording { track, recording });
            }
        }
        self.send_launches(false, changes);
    }

    /// オートメーションをアレンジのレーンへ録り始めた: その行を今すぐアレンジへ返す。
    pub(crate) fn return_recorded_lane(&mut self, lane: AutomationLaneKey) {
        let row = LauncherRow::Lane(lane);
        self.set_row_playback(row, RowPlayback::Arranger);
        self.send_launcher_audio(LauncherAudioCommand::SwitchRowToArranger { row, when: ArrangerReturn::Now });
    }
}
