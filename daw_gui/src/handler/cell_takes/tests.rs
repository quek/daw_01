//! engine の役 (印と終わりの知らせ) は、ここで組み立てて送る。

use common::cell_take::{CellTakeEnd, CellTakeFinished, CellTakeMark, CellTakeProgress};
use common::model::{Note, RowPlayback, Track};
use common::protocol::{AudioCommand, AudioEvent};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::app::AppEvent;
use crate::app_types::{ExportStage, ImportTrackTarget, track_with};
use crate::event_launcher::*;
use crate::state::cell_take::TakePlace;
use crate::state::{AppData, LauncherFocus};
use crate::widgets::select_modifier::SelectModifier;

use super::TakePhase;

mod audio;
mod launchpad;

/// 120 BPM の 1 拍 (ns)。
const BEAT: u64 = 500_000_000;
/// 録音の頭が聞こえた時刻。
const START: u64 = 100 * BEAT;

struct Bench {
    app: AppData,
    rx: UnboundedReceiver<AudioCommand>,
}

/// MIDI で録れるトラック 1・2 と、`scenes` 個の列。
fn bench(scenes: usize) -> Bench {
    bench_of(crate::test_support::headless_app(), scenes)
}

fn bench_of(mut app: AppData, scenes: usize) -> Bench {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    app.ipc.audio_tx = Some(tx);
    app.edit_song(|song| {
        song.tracks.clear();
        for id in [1, 2] {
            song.tracks.push(track_with(|t| {
                (t.id, t.name, t.armed) = (id, format!("T{id}"), true);
            }));
        }
        song.ids.next_track_id = 3;
        for i in 0..scenes {
            song.ensure_scene_at(i);
        }
    });
    app.handle_event(AppEvent::SetMetronomeEnabled(false));
    let mut b = Bench { app, rx };
    b.sent();
    b
}

const fn row(track: u32) -> LauncherRow {
    LauncherRow::Track(track)
}

impl Bench {
    fn sent(&mut self) -> Vec<AudioCommand> {
        let mut out = Vec::new();
        while let Ok(c) = self.rx.try_recv() {
            out.push(c);
        }
        out
    }

    fn launcher(&mut self, e: LauncherEvent) {
        self.app.handle_event(AppEvent::Launcher(e));
    }

    fn press(&mut self, track: u32, scene_index: usize) {
        self.launcher(LauncherEvent::PressSlot { row: row(track), scene_index, immediate: false });
    }

    /// 2 度打ちとみなされない間を空けて押す。
    fn press_later(&mut self, track: u32, scene_index: usize) {
        for t in self.app.cur.recording.cell_takes.iter_mut() {
            t.pressed_at -= super::REPEAT_PRESS;
        }
        self.press(track, scene_index);
    }

    fn play(&mut self) {
        let project = self.app.pk();
        self.app.handle_event(AppEvent::Tick { project, samples: 0, beat: 0.0, preroll: 0, playing: true, recording_live: false });
    }

    fn take(&self) -> u64 {
        self.app.cur.recording.cell_takes.iter().last().expect("録音がある").id
    }

    /// 録り始めて `beats` 拍まで聞こえた。
    fn heard(&mut self, take_id: u64, beats: u64) {
        let marks = marks(beats);
        let progress = Box::new(CellTakeProgress { take_id, from: 0, marks, peaks: vec![] });
        self.app.handle_event(AppEvent::Audio(AudioEvent::CellTakeProgress { project: self.app.pk(), progress }));
    }

    fn finish(&mut self, take_id: u64, end: CellTakeEnd, beats: u64) {
        let marks = if end == CellTakeEnd::Withdrawn { Vec::new() } else { marks(beats) };
        let result = Box::new(CellTakeFinished { take_id, end, marks, wav: None });
        self.app.handle_event(AppEvent::Audio(AudioEvent::CellTakeFinished { project: self.app.pk(), result }));
    }

    fn looped(&mut self, take_id: u64, beats: u64) {
        #[allow(clippy::cast_precision_loss)]
        self.finish(take_id, CellTakeEnd::Looped { length_beats: beats as f64 }, beats);
    }

    /// `beat` 拍に弾いて `end` 拍に離した。
    fn note(&mut self, pitch: u8, beat: f64, end: f64) {
        self.app.handle_event(AppEvent::MidiNoteOn { at_ns: at(beat), channel: 0, pitch, velocity: 100 });
        self.app.handle_event(AppEvent::MidiNoteOff { at_ns: at(end), channel: 0, pitch });
    }

    /// 再生しながら、トラック `track` の `scene_index` 列に 1 小節録ってループに移す。戻り値は録った clip id。
    fn record_bar(&mut self, track: u32, scene_index: usize) -> u32 {
        self.play();
        self.press(track, scene_index);
        let (id, clip) = {
            let t = self.app.cur.recording.cell_takes.iter().last().unwrap();
            (t.id, t.clip.clip_id)
        };
        self.heard(id, 1);
        self.note(60, 1.0, 2.0);
        self.press_later(track, scene_index);
        self.looped(id, 4);
        clip
    }

    fn track(&self, id: u32) -> &Track {
        self.app.cur.song_doc.song().track_by_id(id).unwrap()
    }

    fn notes(&self, track: u32) -> Vec<Note> {
        let song = self.app.cur.song_doc.song();
        song.clip_notes(&self.track(track).session_clips[0].clip).to_vec()
    }

    fn scenes(&self) -> usize {
        self.app.cur.song_doc.song().scenes.len()
    }

    fn rename(&mut self, track: u32, name: &str) {
        self.app.edit_song(|song| song.track_by_id_mut(track).unwrap().name = name.into());
        // 操作の終わりの後処理まで通す。
        self.play();
    }

    fn undo(&mut self) {
        self.app.handle_event(AppEvent::Undo);
    }

    fn view(&self, track: u32, scene_index: usize) -> Option<(TakePhase, Option<u32>)> {
        self.app.cell_take_view(track, scene_index).map(|v| (v.phase, v.bars))
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
fn at(beat: f64) -> u64 {
    (START as f64 + beat * BEAT as f64) as u64
}

#[allow(clippy::cast_precision_loss)]
fn marks(beats: u64) -> Vec<CellTakeMark> {
    (0..=beats).map(|b| CellTakeMark { beat: b as f64, frame: b * 24_000, heard_ns: START + b * BEAT }).collect()
}

fn records(sent: &[AudioCommand]) -> Vec<u64> {
    sent.iter().filter_map(|c| if let AudioCommand::RecordCell { take_id, .. } = c { Some(*take_id) } else { None }).collect()
}

fn position(sent: &[AudioCommand], what: impl Fn(&AudioCommand) -> bool) -> usize {
    sent.iter().position(what).unwrap_or_else(|| panic!("送られていない: {sent:?}"))
}

/// 止まっているときに押すと、実体 → 仮のセルの載った曲 → 再生 → 予約の順に届き、曲そのものは変わらない。録り終えると、
/// 同じ id のセルが行を受け持つ。
#[test]
fn a_press_on_an_empty_armed_slot_records_until_pressed_again() {
    let mut b = bench(1);
    let undo = b.app.cur.song_doc.can_undo();
    b.press(1, 0);
    let (id, clip) = (b.take(), b.app.cur.recording.cell_takes.iter().last().unwrap().clip);
    let sent = b.sent();
    let start = position(&sent, |c| matches!(c, AudioCommand::StartCellTake { .. }));
    let load = position(&sent, |c| matches!(c, AudioCommand::LoadSong { song, .. }
        if song.tracks[0].session_clips.iter().any(|sc| sc.scene_id == 0 && sc.clip.id == clip.clip_id)));
    let play = position(&sent, |c| matches!(c, AudioCommand::Play { .. }));
    let record = position(&sent, |c| matches!(c, AudioCommand::RecordCell { .. }));
    assert!(start < load && load < play && play < record, "{sent:?}");
    assert!(b.track(1).session_clips.is_empty(), "録っている間は曲に無い");
    assert_eq!(b.app.cur.song_doc.can_undo(), undo);
    assert!(!b.app.cur.recording.requested, "上部の Rec は点かない");
    assert_eq!(b.view(1, 0), Some((TakePhase::Waiting, None)));

    b.play();
    b.press(1, 0);
    assert_eq!(b.take(), id, "すぐ後の 2 回目は無視する");
    b.heard(id, 5);
    b.sent();
    b.note(60, 1.0, 2.0);
    b.press_later(1, 0);
    assert_eq!(records(&b.sent()), [id]);
    assert_eq!(b.view(1, 0).map(|v| v.0), Some(TakePhase::Finishing));
    b.looped(id, 8);

    let cell = &b.track(1).session_clips[0];
    assert_eq!((cell.clip.id, cell.clip.length_beats), (clip.clip_id, 8.0));
    assert_eq!(b.track(1).launcher, RowPlayback::Launcher { clip_id: clip.clip_id });
    let notes: Vec<_> = b.notes(1).iter().map(|n| (n.pitch, n.start_beat, n.duration_beats)).collect();
    assert_eq!(notes, [(60, 1.0, 1.0)]);
    assert!(b.app.cur.recording.cell_takes.iter().next().is_none());
}

/// 小節の頭を過ぎてから録り終えを押しても小節数は戻らず、終わりの区切りを過ぎても、終わりの知らせが届くまで増えない。
#[test]
fn the_bar_count_stays_at_the_end_until_the_cell_is_placed() {
    use common::audio_bridge::{LAUNCHER_STATE_PLAYING, LAUNCHER_STATE_RECORDING, LauncherRowSnapshot};
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let (id, clip) = (b.take(), b.app.cur.recording.cell_takes.iter().last().unwrap().clip.clip_id);
    // 曲の 16 拍目から録り始め、`beats` 拍と 1/10 が聞こえた。行には `queued` 拍の予約がある。
    let heard = |b: &mut Bench, beats: u64, state: u32, queued: Option<f64>| {
        let end = common::mono_time::now_ns() - BEAT / 10;
        let marks = (0..=beats).map(|i| CellTakeMark { beat: i as f64, frame: i * 24_000, heard_ns: end - (beats - i) * BEAT }).collect();
        let progress = Box::new(CellTakeProgress { take_id: id, from: 0, marks, peaks: vec![] });
        b.app.handle_event(AppEvent::Audio(AudioEvent::CellTakeProgress { project: b.app.pk(), progress }));
        let queued_clip_id = if queued.is_some() { clip } else { 0 };
        let queued_at_beat = queued.unwrap_or(0.0);
        let row = LauncherRowSnapshot { state, playing_clip_id: clip, queued_clip_id, queued_at_beat, progress: 0.0, launch_beat: 16.0 };
        b.app.on_launcher_rows_tick(vec![(1 << 32, row)]);
    };
    heard(&mut b, 4, LAUNCHER_STATE_RECORDING, None);
    assert_eq!(b.view(1, 0), Some((TakePhase::Recording, Some(2))));
    b.press_later(1, 0);
    assert_eq!(b.view(1, 0), Some((TakePhase::Finishing, Some(2))), "押した直後");
    heard(&mut b, 4, LAUNCHER_STATE_RECORDING, Some(24.0));
    assert_eq!(b.view(1, 0), Some((TakePhase::Finishing, Some(2))), "終わりが決まった");
    heard(&mut b, 8, LAUNCHER_STATE_RECORDING, Some(24.0));
    assert_eq!(b.view(1, 0), Some((TakePhase::Finishing, Some(2))), "区切りを過ぎた");
    heard(&mut b, 8, LAUNCHER_STATE_PLAYING, None);
    assert_eq!(b.view(1, 0), Some((TakePhase::Finishing, Some(2))), "行はもうループしている");
}

/// 頭で押さえていた音は頭から、区切りで押さえていた音は終わりまで。頭より前に離した音と、区切りの後の音は入らない。
#[test]
fn notes_are_cut_at_both_ends_of_the_cell() {
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.note(50, -0.5, -0.1);
    b.note(51, -0.2, 0.5);
    b.heard(id, 1);
    b.app.handle_event(AppEvent::MidiNoteOn { at_ns: at(3.5), channel: 0, pitch: 52, velocity: 100 });
    b.note(53, 4.2, 4.5);
    b.looped(id, 5);
    // `looped` は長さも 5 拍で送る。終わりは 5 拍目。
    let mut notes: Vec<_> = b.notes(1).iter().map(|n| (n.pitch, n.start_beat, n.start_beat + n.duration_beats)).collect();
    notes.sort_by_key(|n| n.0);
    let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
    assert_eq!(notes.iter().map(|n| n.0).collect::<Vec<_>>(), [51, 52, 53]);
    assert!(near(notes[0].1, 0.0) && near(notes[0].2, 0.5), "{notes:?}");
    assert!(near(notes[1].1, 3.5) && near(notes[1].2, 5.0), "{notes:?}");
}

/// 待機を外している間に弾いた音は入らず、離しは台帳で閉じる。
#[test]
fn notes_played_while_disarmed_are_not_recorded() {
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.heard(id, 1);
    b.app.handle_event(AppEvent::MidiNoteOn { at_ns: at(0.0), channel: 0, pitch: 60, velocity: 100 });
    b.app.handle_event(AppEvent::ToggleTrackArmed(1));
    b.app.handle_event(AppEvent::MidiNoteOff { at_ns: at(1.0), channel: 0, pitch: 60 });
    b.note(61, 1.0, 2.0);
    b.looped(id, 4);
    let notes: Vec<_> = b.notes(1).iter().map(|n| (n.pitch, n.duration_beats)).collect();
    assert_eq!(notes, [(60, 1.0)]);
}

/// 待機していないトラックの空セルは行を止める。待機しているのに録れないトラックでは、止めずに理由を出す。
#[test]
fn a_press_that_cannot_record_stops_or_explains() {
    let mut b = bench(1);
    b.play();
    b.app.handle_event(AppEvent::ToggleTrackArmed(1));
    b.sent();
    b.press(1, 0);
    assert!(b.sent().iter().any(|c| matches!(c, AudioCommand::StopRow { .. })));
    b.app.edit_song(|song| song.tracks[1].enabled = false);
    b.press(2, 0);
    assert!(!b.sent().iter().any(|c| matches!(c, AudioCommand::StopRow { .. })));
    assert!(b.app.ui_ephemeral.status_message.contains("録音できません"), "{}", b.app.ui_ephemeral.status_message);
    assert!(b.app.cur.recording.cell_takes.iter().next().is_none());
}

/// Enter・MIDI の割り当て・Launchpad のパッドも、画面の ● と同じに録り始め、もう一度で終わりを頼む。離しは何もしない。
#[test]
fn every_way_to_press_a_slot_records() {
    use crate::event_midi::MidiEvent;
    use common::model::{BindingTarget, MidiBindInput, MidiBinding};
    let pad = |b: &mut Bench, velocity: u8| {
        // 左上のパッド = 1 本目のトラックの最初の列。
        let event = MidiEvent::ControllerInput { controller: "LPProMK3 DAW".into(), bytes: vec![0x90, 81, velocity] };
        b.app.handle_event(AppEvent::Midi(event));
    };
    let key = |b: &mut Bench, on: bool| {
        b.app.handle_event(match on {
            true => AppEvent::MidiNoteOn { at_ns: 0, channel: 9, pitch: 36, velocity: 100 },
            false => AppEvent::MidiNoteOff { at_ns: 0, channel: 9, pitch: 36 },
        });
    };
    type Way<'a> = (&'a str, &'a dyn Fn(&mut Bench));
    let ways: [Way; 3] = [
        ("Enter", &|b| b.app.launch_focused_cell()),
        ("MIDI の割り当て", &|b| {
            key(b, true);
            key(b, false);
        }),
        ("Launchpad", &|b| {
            pad(b, 100);
            pad(b, 0);
        }),
    ];
    for (name, press) in ways {
        let mut b = bench(1);
        let scene_id = b.app.cur.song_doc.song().scenes[0].id;
        b.app.edit_song(|song| {
            let target = BindingTarget::LaunchCell { track_id: 1, scene_id };
            song.midi_bindings.push(MidiBinding { channel: 9, input: MidiBindInput::Note(36), legacy_controller: None, target });
        });
        b.app.handle_event(AppEvent::Midi(MidiEvent::ControllerConnected("LPProMK3 DAW".into())));
        b.launcher(LauncherEvent::SelectSlot { row: row(1), scene_index: 0, modifier: SelectModifier::Single, pane: LauncherPane::Band });
        b.app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
        b.play();
        b.sent();
        press(&mut b);
        let id = b.take();
        assert_eq!(records(&b.sent()), [id], "{name}");
        b.heard(id, 1);
        b.app.cur.recording.cell_takes.iter_mut().for_each(|t| t.pressed_at -= super::REPEAT_PRESS);
        press(&mut b);
        let sent = b.sent();
        assert_eq!(records(&sent), [id], "{name}");
        assert!(!sent.iter().any(|c| matches!(c, AudioCommand::StopRow { .. })), "{name}: {sent:?}");
        assert_eq!(b.view(1, 0).map(|v| v.0), Some(TakePhase::Finishing), "{name}");
    }
}

/// 1 回の取り消しで 1 本だけ消え、まだ無かった列も一緒に消える。間に挟んだ編集の控えに、空の列は残らない。
#[test]
fn undo_takes_back_one_recording_with_its_scene() {
    let mut b = bench(1);
    b.record_bar(1, 0);
    b.press(2, 2);
    let id = b.take();
    b.heard(id, 1);
    assert_eq!(b.scenes(), 1, "録っている間は列を作らない");
    b.rename(1, "改名");
    b.looped(id, 4);
    assert_eq!((b.scenes(), b.track(2).session_clips.len()), (3, 1));
    b.undo();
    assert_eq!((b.scenes(), b.track(2).session_clips.len(), b.track(1).session_clips.len()), (1, 0, 1));
    b.undo();
    assert_eq!((b.scenes(), b.track(1).name.as_str(), b.track(1).session_clips.len()), (1, "T1", 1));
    b.undo();
    assert_eq!(b.track(1).session_clips.len(), 0);
}

/// 録っている間の取り消しは直前の編集を戻すだけで、録音は続き、録った音は残る。
#[test]
fn undo_while_recording_keeps_the_take() {
    let mut b = bench(1);
    b.rename(1, "改名");
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.heard(id, 1);
    b.note(60, 0.0, 1.0);
    b.undo();
    b.looped(id, 4);
    assert_eq!(b.notes(1).len(), 1);
    assert_eq!(b.track(1).name, "T1");
}

/// 列の無い曲で 2 本のトラックの同じ位置を録ると、同じ列に入る。
#[test]
fn two_takes_at_the_same_place_share_the_new_scene() {
    let mut b = bench(0);
    b.play();
    b.press(1, 0);
    let first = b.take();
    b.press(2, 0);
    let second = b.take();
    b.heard(first, 1);
    b.heard(second, 1);
    b.looped(first, 4);
    b.looped(second, 4);
    assert_eq!(b.scenes(), 1);
    assert_eq!(b.track(1).session_clips[0].scene_id, b.track(2).session_clips[0].scene_id);
}

/// 録音中の列を消すと、最初の空きへ移って続く。消したセルの場所で録っている間に取り消すと、戻ったセルが残る。
#[test]
fn a_take_moves_when_its_place_is_gone_or_taken() {
    let mut b = bench(3);
    b.play();
    b.press(1, 2);
    let gone = b.app.cur.song_doc.song().scenes[2].id;
    b.launcher(LauncherEvent::DeleteScenes(vec![gone]));
    assert_eq!(b.view(1, 0).map(|v| v.0), Some(TakePhase::Waiting), "最初の空きへ移る");

    let mut b = bench(2);
    let clip = b.record_bar(1, 0);
    b.launcher(LauncherEvent::DeleteCells(vec![LauncherCellKey::Track(common::model::ClipKey { track_id: 1, clip_id: clip })]));
    b.press(1, 0);
    let id = b.take();
    b.undo();
    assert_eq!(b.track(1).session_clips[0].clip.id, clip);
    b.heard(id, 1);
    b.looped(id, 4);
    assert_eq!(b.track(1).session_clips.len(), 2);
}

/// 録音中のトラックを消すと録ったものは消え、知らせも出さず、後から届く終わりの知らせも何もしない。
#[test]
fn deleting_the_track_drops_its_take_silently() {
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.heard(id, 1);
    b.sent();
    b.app.ui_ephemeral.status_message.clear();
    b.app.handle_event(AppEvent::DeleteTracks(vec![1]));
    assert!(b.sent().iter().any(|c| matches!(c, AudioCommand::CutCellTake { take_id, .. } if *take_id == id)));
    b.finish(id, CellTakeEnd::Closed { length_beats: 1.0 }, 1);
    assert!(b.app.cur.song_doc.song().track_by_id(1).is_none());
    assert!(b.track(2).session_clips.is_empty());
    assert_eq!(b.app.ui_ephemeral.status_message, "");
}

/// 録音中の場所には、どの口からも置けない。
#[test]
fn nothing_can_be_put_on_a_recording_slot() {
    let mut b = bench(3);
    let clip = b.record_bar(2, 0);
    b.press(2, 1);
    let cell = LauncherCellKey::Track(common::model::ClipKey { track_id: 2, clip_id: clip });
    let at = LauncherFocus { row: row(2), scene_index: 1 };
    let scenes = b.scenes();
    b.launcher(LauncherEvent::CreateCell { row: row(2), scene_index: 1 });
    let moves = vec![LauncherCellMove { from: cell, to_row: row(2), to_scene_index: 1 }];
    b.launcher(LauncherEvent::MoveCells { moves, mode: LauncherDropMode::CopyLinked });
    assert_eq!((b.track(2).session_clips.len(), b.scenes()), (1, scenes));
    let point = crate::view::session_drop::CellPoint { row: Some(row(2)), scene_index: 1, gap: None };
    assert_eq!(point.import_target(&b.app), None);
    let target = ImportTrackTarget::LauncherCell { track_id: 2, scene_index: 1 };
    assert_eq!(b.app.open_import_track(target), None);
    assert!(b.app.cell_is_recording(at.row, at.scene_index));
    // 複製は、録音中の列を飛ばして次の空きへ。
    b.launcher(LauncherEvent::DuplicateCells { cells: vec![cell], unique: false });
    let song = b.app.cur.song_doc.song();
    let made: Vec<_> = b.track(2).session_clips.iter().filter_map(|sc| song.scene_index(sc.scene_id)).collect();
    assert_eq!(made, [0, 2]);
}

/// 録り終える知らせが届く前にした操作は、そのまま残る。別のセルを撃ってから録音の列のシーンへ戻せば、録ったセルになる。
#[test]
fn the_last_press_decides_who_plays_the_row() {
    let mut b = bench(2);
    let other = b.record_bar(1, 0);
    b.press(1, 1);
    let id = b.take();
    let clip = b.app.cur.recording.cell_takes.get(id).unwrap().clip.clip_id;
    b.heard(id, 1);
    b.launcher(LauncherEvent::StopRow { row: row(1), immediate: false });
    b.finish(id, CellTakeEnd::Closed { length_beats: 1.0 }, 1);
    assert_eq!(b.track(1).launcher, RowPlayback::LauncherStopped);
    assert_eq!(b.track(1).session_clips.iter().find(|sc| sc.clip.id == clip).unwrap().clip.length_beats, 4.0);

    let mut b2 = bench(2);
    let other2 = b2.record_bar(1, 0);
    assert_eq!(other, other2);
    b2.press(1, 1);
    let id = b2.take();
    let clip = b2.app.cur.recording.cell_takes.get(id).unwrap().clip.clip_id;
    b2.heard(id, 1);
    let scene_id = b2.app.cur.song_doc.song().scenes[1].id;
    b2.press(1, 0);
    assert_eq!(b2.track(1).launcher, RowPlayback::Launcher { clip_id: other });
    b2.sent();
    b2.launcher(LauncherEvent::LaunchScene { scene_id, pressed: true, immediate: false });
    let sent = b2.sent();
    let scene = position(&sent, |c| matches!(c, AudioCommand::LaunchScene { .. }));
    assert!(scene < position(&sent, |c| matches!(c, AudioCommand::RecordCell { .. })), "{sent:?}");
    b2.looped(id, 4);
    assert_eq!(b2.track(1).launcher, RowPlayback::Launcher { clip_id: clip });
}

/// まだ無い列のシーンの ▶: 録っている行は録り終え、ほかの行は止まる。
#[test]
fn launching_a_scene_that_does_not_exist_yet_finishes_its_take() {
    let mut b = bench(0);
    b.play();
    b.press(1, 1);
    let id = b.take();
    b.heard(id, 1);
    b.sent();
    b.launcher(LauncherEvent::LaunchBeyond { group: None, scene_index: 1, immediate: false });
    let sent = b.sent();
    assert_eq!(records(&sent), [id]);
    let stops: Vec<_> = sent.iter().filter_map(|c| if let AudioCommand::StopRow { track_id, .. } = c { Some(*track_id) } else { None }).collect();
    assert_eq!(stops, [2]);
}

/// 前に撃った Gate のセルの離しは、録音の始まった行を止めない。
#[test]
fn letting_go_of_a_gate_cell_leaves_the_recording_row_alone() {
    let mut b = bench(2);
    let clip = b.record_bar(1, 0);
    b.app.edit_song(|song| song.tracks[0].session_clips[0].launch.mode = common::model::LaunchMode::Gate);
    let pressed = [LauncherEvent::PressSlot { row: row(1), scene_index: 0, immediate: false }];
    let hold = b.app.held_press(&pressed);
    b.press(1, 0);
    b.press(1, 1);
    b.app.release(hold);
    assert_eq!(b.track(1).launcher, RowPlayback::Launcher { clip_id: clip });
    assert!(b.app.cur.recording.cell_takes.any_active());
}

/// 焦点を置いた空セルに録ると、入ったセルが選ばれる。
#[test]
fn the_focused_slot_selects_the_recorded_cell() {
    let mut b = bench(1);
    b.launcher(LauncherEvent::SelectSlot { row: row(1), scene_index: 0, modifier: SelectModifier::Single, pane: LauncherPane::Band });
    let clip = b.record_bar(1, 0);
    let key = LauncherCellKey::Track(common::model::ClipKey { track_id: 1, clip_id: clip });
    assert_eq!(b.app.cur.selection.selected_launcher_cells, [key]);
}

/// カウントインのために点けたメトロノームは、最後の録音が終わったときに戻る。Rec の取り消しは、待っている録音の数えを縮めない。
#[test]
fn the_metronome_comes_back_when_the_last_recording_ends() {
    let mut b = bench(1);
    b.app.handle_event(AppEvent::SetCountInBars(1));
    b.press(1, 0);
    let first = b.take();
    assert!(b.app.cur.transport.metronome_enabled);
    assert!(b.sent().iter().any(|c| matches!(c, AudioCommand::Play { preroll_samples: 96_000, .. })));
    b.play();
    b.press(2, 0);
    let second = b.take();
    b.app.handle_event(AppEvent::ToggleMidiRecording);
    b.app.handle_event(AppEvent::ToggleMidiRecording);
    assert!(!b.sent().iter().any(|c| matches!(c, AudioCommand::CancelCountIn { .. })));
    b.heard(first, 1);
    b.looped(first, 4);
    assert!(b.app.cur.transport.metronome_enabled);
    b.finish(second, CellTakeEnd::Withdrawn, 0);
    assert!(!b.app.cur.transport.metronome_enabled);
}

/// 書き出しの間に終わった録音は預かり、描き終わったら入れる。
#[test]
fn a_take_that_ends_during_a_render_waits_for_it() {
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.heard(id, 1);
    b.app.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 1 });
    b.app.cut_cell_takes();
    assert!(b.sent().iter().any(|c| matches!(c, AudioCommand::CutCellTake { .. })));
    b.finish(id, CellTakeEnd::Closed { length_beats: 1.5 }, 1);
    assert!(b.track(1).session_clips.is_empty());
    b.app.cur.transport.export_stage = None;
    b.play();
    assert_eq!(b.track(1).session_clips[0].clip.length_beats, 4.0);
}

/// engine が居なくなったら、聞こえていた所までを小節に伸ばして残す。始まっていなかったものは残さない。
#[test]
fn losing_the_engine_keeps_what_was_played() {
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.heard(id, 5);
    b.note(60, 1.0, 2.0);
    b.press(2, 0);
    let _ = b.app.salvage_recordings_of_lost_engine();
    assert_eq!(b.track(1).session_clips[0].clip.length_beats, 8.0);
    assert_eq!(b.notes(1).len(), 1);
    assert!(b.track(2).session_clips.is_empty());
}

/// 閉じるときは録り終わりを待ち、engine の返事が来なければ台帳の分をセルにしてから、保存するかを聞く。
#[test]
fn closing_waits_for_the_take_and_then_asks() {
    let mut b = bench(1);
    // 閉じても窓が残るように、もう 1 つタブを開いておく。
    let key = b.app.pk();
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.heard(id, 1);
    b.note(60, 0.0, 1.0);
    b.sent();
    b.app.request_close_tabs(vec![key]);
    assert_eq!(b.sent().iter().filter(|c| matches!(c, AudioCommand::Stop { .. })).count(), 1);
    assert!(b.app.ui_ephemeral.dirty_guard.is_none(), "まだ聞かない");
    for t in b.app.cur.recording.cell_takes.iter_mut() {
        assert!(t.wait_until.is_some());
        t.wait_until = Some(std::time::Instant::now());
    }
    b.play();
    assert_eq!(b.track(1).session_clips.len(), 1);
    assert!(b.app.ui_ephemeral.dirty_guard.is_some());
}

/// 控えには、録っている途中のセルが次の区切りで終えた形で載る (曲には入らない)。
#[test]
fn the_autosave_carries_a_take_in_progress() {
    let mut b = bench(0);
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.app.cur.song_doc.mark_saved();
    assert!(!b.app.has_unsaved_work(), "まだ何も弾いていない");
    let now = common::mono_time::now_ns();
    let marks = vec![CellTakeMark { beat: 0.0, frame: 0, heard_ns: now - 5 * BEAT }];
    let progress = Box::new(CellTakeProgress { take_id: id, from: 0, marks, peaks: vec![] });
    b.app.handle_event(AppEvent::Audio(AudioEvent::CellTakeProgress { project: b.app.pk(), progress }));
    b.app.handle_event(AppEvent::MidiNoteOn { at_ns: now - 2 * BEAT, channel: 0, pitch: 60, velocity: 100 });
    assert!(b.app.has_unsaved_work());
    let song = b.app.autosave_content().song;
    let cell = &song.tracks[0].session_clips[0];
    assert_eq!((cell.clip.length_beats, song.clip_notes(&cell.clip).len(), song.scenes.len()), (8.0, 1, 1));
    assert_eq!(b.scenes(), 0);
}

/// 別の列を足すと、「末尾の先」の録音はその列に入る。
#[test]
fn an_added_scene_takes_in_the_take_beyond_the_end() {
    let mut b = bench(1);
    b.play();
    b.press(1, 1);
    b.app.edit_song(|song| {
        song.ensure_scene_at(1);
    });
    b.rename(2, "x");
    let scene = b.app.cur.song_doc.song().scenes[1].id;
    assert_eq!(b.app.cur.recording.cell_takes.iter().last().unwrap().place, TakePlace::Scene(scene));
}

/// オフライン描画の間は、録音がどう変わっても曲を送らない (描いている曲を上書きする)。終わったら送る。
#[test]
fn the_song_is_not_sent_during_a_render() {
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.app.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 1 });
    b.sent();
    b.finish(id, CellTakeEnd::Withdrawn, 0);
    b.app.flush_song_sync();
    let loads = |b: &mut Bench| b.sent().iter().filter(|c| matches!(c, AudioCommand::LoadSong { .. })).count();
    assert_eq!(loads(&mut b), 0);
    b.app.cur.transport.export_stage = None;
    b.app.flush_song_sync();
    assert_eq!(loads(&mut b), 1);
}

/// 押さえたまま engine が居なくなっても、押さえていた音は残る。
#[test]
fn losing_the_engine_keeps_the_held_chord() {
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let take_id = b.take();
    let now = common::mono_time::now_ns();
    let marks = vec![CellTakeMark { beat: 0.0, frame: 0, heard_ns: now - 3 * BEAT }];
    let progress = Box::new(CellTakeProgress { take_id, from: 0, marks, peaks: vec![] });
    b.app.handle_event(AppEvent::Audio(AudioEvent::CellTakeProgress { project: b.app.pk(), progress }));
    for (pitch, ago) in [(60, 2 * BEAT), (64, 2 * BEAT - 5_000_000)] {
        b.app.handle_event(AppEvent::MidiNoteOn { at_ns: now - ago, channel: 0, pitch, velocity: 100 });
    }
    let _ = b.app.salvage_recordings_of_lost_engine();
    let notes = b.notes(1);
    assert_eq!(notes.len(), 2);
    assert!(notes.iter().all(|n| n.duration_beats > 1.9), "{notes:?}");
}

/// 録っている間にほかの所を選んだら、録り終えても選択は動かない。
#[test]
fn a_finished_take_leaves_another_selection_alone() {
    let mut b = bench(1);
    b.launcher(LauncherEvent::SelectSlot { row: row(1), scene_index: 0, modifier: SelectModifier::Single, pane: LauncherPane::Band });
    b.play();
    b.press(1, 0);
    let id = b.take();
    b.heard(id, 1);
    let scene = b.app.cur.song_doc.song().scenes[0].id;
    b.launcher(LauncherEvent::SelectScene { scene_id: scene, modifier: SelectModifier::Single });
    b.looped(id, 4);
    assert!(b.app.cur.selection.selected_launcher_cells.is_empty());
    assert_eq!(b.app.cur.selection.selected_scene_ids, [scene]);
}

/// まだ無い列のまとめセルで録り終えるとき、グループ自身の行には触らない (実在の列と同じ)。
#[test]
fn finishing_a_group_beyond_the_end_leaves_its_own_row_alone() {
    let mut b = bench(1);
    b.app.edit_song(|song| {
        song.tracks.push(track_with(|t| t.id = 3));
        song.ids.next_track_id = 4;
        song.tracks.iter_mut().filter(|t| t.id != 3).for_each(|t| t.parent_group_id = Some(3));
    });
    assert!(b.app.cur.song_doc.song().track_is_pure_group(3));
    b.play();
    b.press(1, 1);
    let id = b.take();
    b.heard(id, 1);
    b.sent();
    b.launcher(LauncherEvent::LaunchBeyond { group: Some(3), scene_index: 1, immediate: false });
    let sent = b.sent();
    assert_eq!(records(&sent), [id]);
    let stopped = |id: u32| b.track(id).launcher == RowPlayback::LauncherStopped;
    assert_eq!([1, 2, 3].map(stopped), [false, true, false]);
}

/// 録り終えるのを待つ間に次のセルを押して取り消したら、前の録音は続き、もう一度押せば終わる。
#[test]
fn a_take_can_still_be_finished_after_the_next_one_is_withdrawn() {
    let mut b = bench(2);
    b.play();
    b.press(1, 0);
    let first = b.take();
    b.heard(first, 1);
    b.press_later(1, 0);
    b.press(1, 1);
    let second = b.take();
    b.finish(second, CellTakeEnd::Withdrawn, 0);
    b.sent();
    b.press_later(1, 0);
    assert_eq!(records(&b.sent()), [first]);
}

/// 録っているだけのセルは、シーンへの取り込みの対象にしない (空の列ができない)。
#[test]
fn capture_ignores_a_cell_still_recording() {
    let mut b = bench(1);
    b.play();
    b.press(1, 0);
    let take = b.app.cur.recording.cell_takes.iter().last().unwrap().clip;
    let state = common::audio_bridge::LauncherRowSnapshot {
        state: common::audio_bridge::LAUNCHER_STATE_RECORDING,
        playing_clip_id: take.clip_id,
        queued_clip_id: 0,
        queued_at_beat: 0.0,
        progress: 0.0,
        launch_beat: 0.0,
    };
    b.app.cur.launcher.running = vec![(u64::from(take.track_id) << 32, state)];
    b.app.capture_scene();
    assert_eq!(b.scenes(), 1);
}
