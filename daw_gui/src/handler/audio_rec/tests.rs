//! 録った音が、クリップになる前に無くならないこと。

use std::path::{Path, PathBuf};
use std::time::Instant;

use common::app_dirs::AppDirs;
use common::audio_device::{AudioChannelInfo, AudioDeviceInfo, ChannelRange};
use common::audio_take::{
    AudioTakeFailure, AudioTakePeaks, AudioTakeProgress, AudioTakeResult, AudioTakeSegment, AudioTakesFinished, is_unfinished_take, recover_take,
};
use common::model::{Track, TrackInput};
use common::protocol::{AudioEvent, ProjectKey};

use super::PendingTakeTrack;
use crate::app_types::DirtyGuardAction;
use crate::event::AppEvent;
use crate::event_tabs::TabEvent;
use crate::shutdown::QuitRequest;
use crate::state::AppData;
use crate::test_support::headless_app_with_data_root;

const SEGMENT: AudioTakeSegment = AudioTakeSegment { file_frame: 0, start_beat: 8.0 };
/// ヘッダに書かれた長さと、実際に入っている長さ (frames)。
const FLUSHED: u32 = 4_800;
const WRITTEN: u32 = 7_200;

struct Bench {
    tmp: tempfile::TempDir,
    dirs: AppDirs,
    app: AppData,
}

impl Bench {
    /// 録音待機のオーディオ入力のトラックが 1 本ある曲。`saved` なら `a/p.daw` に保存済み。
    fn new(saved: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = AppDirs::under(tmp.path().join("appdata"));
        let mut bench = Self { app: headless_app_with_data_root(dirs.root()), tmp, dirs };
        bench.app.audio_device.info = Some(AudioDeviceInfo {
            input_channels: vec![AudioChannelInfo { index: 0, name: String::new() }],
            active_inputs: ChannelRange { first: 0, count: 1 },
            ..Default::default()
        });
        bench.app.edit_song(|song| {
            let input = TrackInput::AudioMono { channel: 0 };
            song.tracks = vec![Track { id: 1, name: "Vox".into(), input, armed: true, ..Track::default() }];
        });
        if saved {
            bench.save("a");
        }
        bench
    }

    fn daw(&self, dir: &str) -> PathBuf {
        self.tmp.path().join(dir).join("p.daw")
    }

    fn save(&mut self, dir: &str) {
        let daw = self.daw(dir);
        std::fs::create_dir_all(daw.parent().unwrap()).unwrap();
        self.app.cur.song_doc.file_path.get_or_insert_with(|| daw.clone());
        let (epoch, snapshot) = (self.app.cur.song_doc.edit_epoch(), Box::new(self.app.cur.song_doc.song().clone()));
        self.app.finish_save(snapshot, daw, epoch, None);
        assert!(!self.app.cur.song_doc.is_dirty(), "{}", self.app.ui_ephemeral.status_message);
    }

    /// 録り始め、途中まで書けている状態にする。戻り値は書き先。
    fn record(&mut self) -> PathBuf {
        let app = &mut self.app;
        app.cur.recording.requested = true;
        app.send_start_recording(0);
        let take = app.cur.recording.audio_takes.last().expect("録音が始まる");
        let (take_id, file) = (take.take_id, take.tracks[0].file.clone());
        write_partial(&file);
        let progress = AudioTakeProgress { take_id, sample_rate: 48_000, new_segments: vec![SEGMENT], tracks: vec![], failures: vec![] };
        let project = app.pk();
        app.handle_event(AppEvent::Audio(AudioEvent::AudioTakeProgress { project, progress: Box::new(progress) }));
        file
    }

    /// engine が書き終えた知らせ。
    fn finished(&self, file: &Path, error: Option<&str>) -> AppEvent {
        let take = AudioTakeResult {
            track_id: 1,
            path: file.to_path_buf(),
            frames: if error.is_some() { 0 } else { u64::from(WRITTEN) },
            dropped_frames: 0,
            error: error.map(str::to_string),
        };
        let result = AudioTakesFinished {
            take_id: self.app.cur.recording.next_audio_take_id - 1,
            sample_rate: 48_000,
            segments: vec![SEGMENT],
            segments_dropped: 0,
            takes: vec![take],
        };
        AppEvent::Audio(AudioEvent::AudioTakesFinished { project: self.app.pk(), result: Box::new(result) })
    }

    fn finish(&mut self, file: &Path) {
        recover_take(file).unwrap();
        let event = self.finished(file, None);
        self.app.handle_event(event);
    }

    fn tick(&mut self) {
        self.tick_tab(self.app.pk());
    }

    fn tick_tab(&mut self, project: ProjectKey) {
        self.app.handle_event(AppEvent::Tick {
            project,
            samples: 0,
            beat: 0.0,
            preroll: 0,
            playing: false,
            recording_live: false,
        });
    }

    /// 結果を待つ上限が過ぎた。
    fn expire(&mut self) {
        for take in &mut self.app.cur.recording.audio_takes {
            assert!(take.wait_until.is_some_and(|t| t > Instant::now()), "待っている");
            take.wait_until = Some(Instant::now());
        }
    }

    fn close(&mut self) -> ProjectKey {
        let key = self.app.pk();
        self.app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
        key
    }

    fn is_open(&self, key: ProjectKey) -> bool {
        self.app.tab(key).is_some()
    }

    fn status(&self) -> &str {
        &self.app.ui_ephemeral.status_message
    }

    fn asks(&self) -> bool {
        self.app.ui_ephemeral.dirty_guard.is_some()
    }

    /// 録った音が、全部の長さで 1 つのクリップになっていて、読める。
    #[track_caller]
    fn assert_clip(&self) {
        assert_eq!(recorded_frames(&self.app), [u64::from(WRITTEN)], "{}", self.status());
    }

    /// daw_gui を起こし直す (前のプロセスは落ちた)。
    fn restart(&mut self) {
        // 前のプロセスが置き場を手放してから起こす。
        drop(std::mem::replace(&mut self.app, headless_app_with_data_root(&self.tmp.path().join("other"))));
        self.app = headless_app_with_data_root(self.dirs.root());
    }
}

/// アクティブな曲の、読める音源のフレーム数。
fn recorded_frames(app: &AppData) -> Vec<u64> {
    let song = app.cur.song_doc.song();
    let clips: usize = song.tracks.iter().map(|t| t.clips.len()).sum();
    assert_eq!(clips, song.media.audio_sources.len());
    let sources = song.media.audio_sources.values();
    sources
        .map(|s| {
            let path = s.path.resolve(app.project_dir().as_deref()).unwrap();
            assert!(!is_unfinished_take(&path), "{}", path.display());
            assert_eq!(u64::from(hound::WavReader::open(&path).unwrap().duration()), s.frames);
            s.frames
        })
        .collect()
}

/// 録っている途中の WAV: ヘッダは最後の flush のままで、その後に書けた分も入っている。
fn write_partial(path: &Path) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let write = |path: &Path, frames: u32| {
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        (0..frames).for_each(|_| w.write_sample(0.5_f32).unwrap());
        w.finalize().unwrap();
        std::fs::read(path).unwrap()
    };
    let flushed = write(path, FLUSHED);
    let written = write(path, WRITTEN);
    std::fs::write(path, [&flushed[..68], &written[68..]].concat()).unwrap();
}

/// 録音中にタブを閉じると、録り終えてクリップになってから、保存するかを聞く。どの答えでも、録った音はその答えのとおりになる。
#[test]
fn closing_a_tab_while_recording_makes_a_clip_and_then_asks() {
    for saved in [false, true] {
        for answer in [AppEvent::DirtyGuardCancel, AppEvent::DirtyGuardDiscard, AppEvent::DirtyGuardSave] {
            let save = matches!(answer, AppEvent::DirtyGuardSave);
            if save && !saved {
                continue; // 保存先を聞く。
            }
            let mut b = Bench::new(saved);
            let file = b.record();
            let key = b.close();
            assert!(b.is_open(key) && !b.asks(), "録り終えるのを待つ");
            assert!(!b.app.cur.recording.requested);
            b.tick();
            assert!(b.is_open(key) && !b.asks());
            b.finish(&file);
            b.tick();
            assert!(b.is_open(key) && b.asks(), "{}", b.status());
            b.assert_clip();
            let cancel = matches!(answer, AppEvent::DirtyGuardCancel);
            b.app.handle_event(answer);
            assert_eq!(b.is_open(key), cancel);
            if cancel {
                b.assert_clip();
                assert!(!b.app.cur.recording.requested);
            }
            if save {
                b.app.handle_event(AppEvent::Tab(TabEvent::Open(b.daw("a"))));
                b.assert_clip();
            }
        }
    }
}

/// 録音中の終了も同じ。一度も保存していない曲は、録ったクリップごと次の起動へ持ち越す。
#[test]
fn quitting_while_recording_keeps_the_take() {
    for saved in [false, true] {
        let mut b = Bench::new(saved);
        let file = b.record();
        b.app.handle_event(AppEvent::Quit(QuitRequest::USER));
        assert!(!b.app.shutdown.is_shutting_down() && !b.asks());
        b.finish(&file);
        b.tick();
        b.assert_clip();
        if saved {
            assert!(matches!(b.app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(_))));
            b.app.handle_event(AppEvent::DirtyGuardSave);
        }
        assert!(b.app.shutdown.is_shutting_down());
        while b.app.shutdown.is_draining() {
            b.app.poll_shutdown();
        }
        b.restart();
        if saved {
            b.app.open_path_in_tab(b.daw("a"));
        } else {
            b.app.reopen_held_over_docs();
        }
        b.assert_clip();
    }
}

/// 待っている間にもう一度閉じる / 終了しても、待つのも聞くのも 1 回。
#[test]
fn closing_or_quitting_again_while_waiting_asks_once() {
    let mut b = Bench::new(true);
    let file = b.record();
    let key = b.close();
    b.close();
    b.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    b.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    b.close();
    assert!(b.is_open(key) && !b.asks());
    b.finish(&file);
    b.tick();
    assert!(matches!(b.app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Quit(_))), "後から頼んだ終了が残る");
    b.app.handle_event(AppEvent::DirtyGuardCancel);
    b.tick();
    assert!(b.is_open(key) && !b.asks() && !b.app.shutdown.is_shutting_down());
    b.assert_clip();
}

/// 裏のタブを閉じても同じ。聞くときは、そのタブを見せる。
#[test]
fn closing_a_background_tab_while_it_records() {
    let mut b = Bench::new(true);
    let file = b.record();
    let (key, event) = (b.app.pk(), b.finished(&file, None));
    b.app.handle_event(AppEvent::Tab(TabEvent::New));
    let front = b.app.pk();
    b.app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    b.app.handle_event(AppEvent::Tab(TabEvent::Switch(front)));
    recover_take(&file).unwrap();
    b.app.handle_event(event);
    b.tick_tab(front);
    b.tick_tab(key);
    assert!(b.asks() && b.app.pk() == key, "{}", b.status());
    b.assert_clip();
    b.app.handle_event(AppEvent::DirtyGuardDiscard);
    assert!(!b.is_open(key) && b.is_open(front));
}

/// 画面側が落ちて終わるときは、聞かずに、録った分をクリップにした控えを残す。
#[test]
fn losing_the_event_loop_while_recording_keeps_the_take_in_the_autosave() {
    let mut b = Bench::new(true);
    let file = b.record();
    recover_take(&file).unwrap();
    let mut event = Some(b.finished(&file, None));
    b.app.rescue_unsaved_docs(|_| event.take());
    b.restart();
    b.reopen_and_restore();
    b.assert_clip();
}

/// 録音中に音声エンジンが居なくなったら、録れた所までをクリップにする。保存してもファイルは消えない。
#[test]
fn losing_the_engine_while_recording_makes_a_clip_of_what_was_written() {
    for saved in [false, true] {
        let mut b = Bench::new(saved);
        b.record();
        b.app.handle_event(AppEvent::Audio(AudioEvent::ChildDisconnected));
        b.assert_clip();
        assert!(b.status().contains("録音"), "{}", b.status());
        b.save("a");
        b.assert_clip();
    }
}

/// 録音中に本体が落ちても、録ったファイルは次の起動でも次の保存でも消えない。場所を知らせる。
#[test]
fn a_take_cut_off_by_a_crash_is_never_swept() {
    for saved in [false, true] {
        let mut b = Bench::new(saved);
        let file = b.record();
        b.restart();
        if saved {
            b.app.open_path_in_tab(b.daw("a"));
        }
        assert!(b.status().contains(file.to_str().unwrap()), "{}", b.status());
        b.app.edit_song(|song| song.tracks.push(Track { id: 9, ..Track::default() }));
        b.save("a");
        assert!(file.exists(), "{}", b.status());
        assert_eq!(recover_take(&file).unwrap(), u64::from(WRITTEN));
    }
}

/// 録音の途中で書けなくなっても (ディスクが一杯)、書けた所までをクリップにする。
#[test]
fn a_take_that_failed_midway_becomes_a_clip_up_to_there() {
    let mut b = Bench::new(true);
    let file = b.record();
    let event = b.finished(&file, Some("No space left on device"));
    b.app.handle_event(event);
    b.assert_clip();
    assert!(b.status().contains("No space left on device"), "{}", b.status());
}

/// 録音中に別のフォルダへ Save As し、元の曲を別のタブで開いて保存しても、録っているファイルは消えない。
#[test]
fn saving_the_original_song_in_another_tab_keeps_the_take() {
    let mut b = Bench::new(true);
    let file = b.record();
    let (recording, event) = (b.app.pk(), b.finished(&file, None));
    b.save("b");
    b.app.open_path_in_tab(b.daw("a"));
    b.app.edit_song(|song| song.tracks.push(Track { id: 9, ..Track::default() }));
    b.save("a");
    assert!(file.exists(), "{}", b.status());
    b.app.switch_tab(recording);
    recover_take(&file).unwrap();
    b.app.handle_event(event);
    b.assert_clip();
}

/// 録音中の空のタブを、別の曲で置き換えない。
#[test]
fn opening_a_song_does_not_replace_a_recording_tab() {
    let mut b = Bench::new(true);
    b.app.handle_event(AppEvent::Tab(TabEvent::New));
    b.app.cur.recording.requested = true;
    let recording = b.app.pk();
    let daw = b.daw("a");
    let other = b.tmp.path().join("other.daw");
    std::fs::copy(daw, &other).unwrap();
    b.app.open_path_in_tab(other);
    assert!(b.is_open(recording) && b.app.pk() != recording);
}

/// engine が応答しなければ、上限の後に先へ進む。ファイルは残し、場所を知らせる。遅れて届いた結果は、曲がまだ開いていれば
/// クリップになる。
#[test]
fn an_unresponsive_engine_does_not_block_closing() {
    // 変更の無い曲はそのまま閉じる。
    let mut b = Bench::new(true);
    let file = b.record();
    let late = b.finished(&file, None);
    let key = b.close();
    b.expire();
    // engine の Tick は届かない。
    b.app.handle_event(AppEvent::DirtyGuardCancel);
    assert!(!b.is_open(key) && file.exists());
    assert!(b.status().contains(file.to_str().unwrap()), "{}", b.status());
    b.app.handle_event(late);
    assert!(file.exists(), "閉じた後に届いた結果で消えない");
    b.app.open_path_in_tab(b.daw("a"));
    b.save("a");
    assert!(file.exists());

    // 確認をキャンセルした後に届いた。
    let mut b = Bench::new(true);
    let file = b.record();
    b.app.edit_song(|song| song.tracks[0].name = "x".into());
    let key = b.close();
    b.expire();
    b.tick();
    assert!(b.asks() && b.is_open(key));
    b.app.handle_event(AppEvent::DirtyGuardCancel);
    b.finish(&file);
    b.assert_clip();
}

/// 位置の分からない録音 (始まりの知らせが届く前に engine が落ちた) は、クリップにできないのでファイルのまま残し、場所を知らせる。
#[test]
fn a_take_without_a_known_position_stays_as_a_file() {
    let mut b = Bench::new(true);
    let file = b.record();
    b.app.cur.recording.audio_takes[0].segments.clear();
    b.app.handle_event(AppEvent::Audio(AudioEvent::ChildDisconnected));
    assert!(b.status().contains(file.to_str().unwrap()), "{}", b.status());
    b.app.edit_song(|song| song.tracks[0].name = "x".into());
    b.save("a");
    assert!(file.exists());
}

/// 一度も保存していない曲を応答しない engine のまま終了しても、次の起動で録音の場所を知らせる。
#[test]
fn a_take_left_behind_by_quitting_is_reported_after_the_next_start() {
    let mut b = Bench::new(false);
    let file = b.record();
    b.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    b.expire();
    b.tick();
    assert!(b.app.shutdown.is_shutting_down());
    while b.app.shutdown.is_draining() {
        b.app.poll_shutdown();
    }
    b.restart();
    b.app.reopen_held_over_docs();
    assert!(b.status().contains("開き直しました") && b.status().contains(file.to_str().unwrap()), "{}", b.status());
}

/// 閉じるのを待っている間は、録音を始めない (閉じる操作が、その録音の終わりまで宙に浮く)。
#[test]
fn recording_does_not_start_while_closing() {
    let mut b = Bench::new(true);
    let file = b.record();
    b.close();
    b.app.start_recording();
    assert!(!b.app.cur.recording.requested && b.status().contains("閉じる途中"), "{}", b.status());
    b.finish(&file);
    assert!(b.asks());
}

/// 録音が閉じて焼き込みが始まった後に閉じると、焼き込みをやめ、預かっていた結果をクリップにしてから聞く。
#[test]
fn closing_during_a_bake_places_the_held_take_first() {
    let mut b = Bench::new(true);
    let file = b.record();
    let sel = common::model::TimeSelection { start_beat: 0.0, end_beat: 1.0, lanes: Vec::new() };
    b.app.cur.pipc.pending_glue_bake =
        Some(crate::handler::glue::PendingGlueBake { sel, jobs: Vec::new(), current: 0, label: "" });
    b.finish(&file);
    assert_eq!(b.app.cur.recording.deferred_audio_takes.len(), 1);
    b.close();
    assert!(b.asks(), "{}", b.status());
    b.assert_clip();
}

/// ほかのタブで焼き始めて終えた録音は、焼いている間に届いても、録ったタブの曲に 1 回だけ置く。焼いているタブには何も置かない。
#[test]
fn a_take_ended_by_a_bake_in_another_tab_is_placed_once_in_its_own_tab() {
    let mut b = Bench::new(true);
    let file = b.record();
    recover_take(&file).unwrap();
    let (rec_tab, finished) = (b.app.pk(), b.finished(&file, None));
    let steps = b.app.cur.song_doc.history_current();
    b.app.handle_event(AppEvent::Tab(TabEvent::New));
    let bake_tab = b.app.pk();
    b.app.end_recordings_for_bake();
    assert!(!b.app.tab(rec_tab).unwrap().recording.requested);
    let sel = common::model::TimeSelection { start_beat: 0.0, end_beat: 1.0, lanes: Vec::new() };
    b.app.cur.pipc.pending_glue_bake = Some(crate::handler::glue::PendingGlueBake { sel, jobs: Vec::new(), current: 0, label: "" });
    b.app.handle_event(finished.clone());
    assert!(b.app.cur.pipc.pending_glue_bake.is_some() && b.app.cur.recording.deferred_audio_takes.is_empty());
    b.app.cur.pipc.pending_glue_bake = None;
    b.tick_tab(bake_tab);
    b.tick_tab(rec_tab);
    b.app.handle_event(finished);
    assert!(b.app.cur.song_doc.song().tracks.iter().all(|t| t.clips.is_empty()));
    b.app.switch_tab(rec_tab);
    b.assert_clip();
    assert_eq!(b.app.cur.song_doc.history_current(), steps + 1);
}

/// 2 つのタブが待っているとき、先の確認に答えている間に後の方が録り終わっても、後の「閉じる」は残る。
#[test]
fn a_second_waiting_tab_is_asked_after_the_first() {
    let mut b = Bench::new(true);
    b.record();
    let first = b.close();
    b.app.handle_event(AppEvent::Tab(TabEvent::New));
    b.app.edit_song(|song| song.tracks = vec![Track { id: 1, armed: true, input: TrackInput::AudioMono { channel: 0 }, ..Track::default() }]);
    let file = b.record();
    let second = b.close();
    b.app.switch_tab(first);
    b.expire();
    b.app.edit_song(|song| song.tracks[0].name = "x".into());
    b.tick();
    assert!(b.asks() && b.app.pk() == first);
    b.app.with_project(second, |app| app.cur.recording.audio_takes[0].wait_until = Some(Instant::now()));
    b.tick_tab(second);
    b.app.handle_event(AppEvent::DirtyGuardCancel);
    b.tick();
    assert!(b.asks() && b.app.pk() == second, "{}", b.status());
    assert!(file.exists());
}

/// 描き始めて録音を終えた知らせが後ろに付いていても、録り終えたら「クリップにしています」は消え、知らせは残る。
#[test]
fn the_finishing_message_goes_away_even_with_a_note_after_it() {
    let mut b = Bench::new(true);
    let file = b.record();
    b.app.end_recordings_for_bake();
    b.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert!(b.status().starts_with(super::FINISHING_TAKES) && b.status().contains("録音を終えました"), "{}", b.status());
    b.finish(&file);
    assert!(b.asks());
    assert!(!b.status().contains(super::FINISHING_TAKES), "{}", b.status());
}

/// クリップになった直後に本体が落ちても、録音は次の起動の控えに載っている。
#[test]
fn a_crash_right_after_the_clip_keeps_the_take() {
    for saved in [false, true] {
        let mut b = Bench::new(saved);
        let file = b.record();
        b.finish(&file);
        b.assert_clip();
        settle_autosaves();
        b.restart();
        let kept = if saved {
            common::recovery::sidecar_for(&b.daw("a"))
        } else {
            b.app.ui_ephemeral.recovery_candidates[0].clone()
        };
        b.app.restore_recovery(kept);
        b.assert_clip();
    }
}

/// 録音の終わりを待つ間に plugin host が落ちても、閉じる操作は続く。
#[test]
fn losing_the_plugin_host_while_waiting_does_not_drop_the_close() {
    let mut b = Bench::new(true);
    let file = b.record();
    b.close();
    b.app.handle_event(AppEvent::Plugin(common::protocol::PluginEvent::ChildDisconnected));
    b.finish(&file);
    b.tick();
    assert!(b.asks(), "{}", b.status());
    b.assert_clip();
}

/// 頼んだ控えが全部書き終わるまで待つ。
fn settle_autosaves() {
    crate::autosave_writer::writer().wait_idle();
}

impl Bench {
    /// アクティブな曲の控えの置き場所。
    fn autosave(&self) -> PathBuf {
        match &self.app.cur.song_doc.file_path {
            Some(daw) => common::recovery::sidecar_for(daw),
            None => common::recovery::recovery_path_for(&self.dirs.recovery_dir(), self.app.cur.song_doc.unsaved.id()),
        }
    }

    /// 控えを書けなくする (ディスクが一杯のときなど。ここでは同じ名前のフォルダで塞ぐ)。
    fn block(&self) {
        std::fs::create_dir_all(self.autosave().join("x")).unwrap();
    }

    fn unblock(&self) {
        std::fs::remove_dir_all(self.autosave()).unwrap();
    }

    /// `a/p.daw` を開き直し、残っていた控えを復元する。
    fn reopen_and_restore(&mut self) {
        self.app.open_path_in_tab(self.daw("a"));
        let kept = common::recovery::scan_kept_sidecars(&self.daw("a")).pop().expect("控え");
        self.app.restore_recovery(kept);
    }

    /// 控えを書けないまま録音をクリップにする。
    fn finish_without_autosave(&mut self) -> PathBuf {
        let file = self.record();
        self.block();
        self.finish(&file);
        settle_autosaves();
        self.assert_clip();
        file
    }
}

/// クリップになっても、控えを書けないまま落ちたら、録音は次の起動で消えず、場所を知らせる。
#[test]
fn a_crash_without_a_written_autosave_keeps_the_recording() {
    for saved in [false, true] {
        let mut b = Bench::new(saved);
        let file = b.finish_without_autosave();
        b.unblock();
        b.restart();
        if saved {
            b.app.open_path_in_tab(b.daw("a"));
        }
        assert!(b.status().contains(file.to_str().unwrap()), "{}", b.status());
        if saved {
            b.app.edit_song(|song| song.tracks[0].name = "x".into());
            b.save("a");
        }
        assert_eq!(recover_take(&file).unwrap(), u64::from(WRITTEN));
    }
}

/// 控えか保存に載ったら、残しておいた名前は消える。捨てると答えたときも残さない。
#[test]
fn the_kept_name_goes_away_once_the_clip_is_written_or_discarded() {
    for saved in [false, true] {
        // 次の控え。
        let mut b = Bench::new(saved);
        let file = b.finish_without_autosave();
        assert!(file.exists());
        b.unblock();
        b.app.write_autosave();
        settle_autosaves();
        assert!(!file.exists());
        b.assert_clip();

        // 保存。
        let mut b = Bench::new(saved);
        let file = b.finish_without_autosave();
        b.unblock();
        b.save("a");
        assert!(!file.exists());
        b.assert_clip();

        // 「保存しない」。
        let mut b = Bench::new(saved);
        let file = b.finish_without_autosave();
        b.unblock();
        b.close();
        assert!(b.asks());
        b.app.handle_event(AppEvent::DirtyGuardDiscard);
        assert!(!file.exists());
        b.restart();
        if saved {
            b.app.open_path_in_tab(b.daw("a"));
        }
        assert!(!b.status().contains("録音"), "{}", b.status());
    }
}

/// 控えを書いている最中に「保存しない」と答えても、録っていたときの名前も控えも残らず、次の起動で知らせない。
#[test]
fn discarding_while_the_autosave_is_being_written_leaves_nothing() {
    for quit in [false, true] {
        let mut b = Bench::new(true);
        let file = b.record();
        b.finish(&file);
        if quit {
            b.app.handle_event(AppEvent::Quit(QuitRequest::USER));
        } else {
            b.close();
        }
        assert!(b.asks());
        b.app.handle_event(AppEvent::DirtyGuardDiscard);
        if quit {
            assert!(b.app.shutdown.is_shutting_down());
            b.app.on_shutdown();
        }
        settle_autosaves();
        assert!(!file.exists() && !b.autosave().exists(), "quit={quit}");
        b.restart();
        b.app.open_path_in_tab(b.daw("a"));
        assert!(!b.status().contains("録音"), "{}", b.status());
    }
}

/// クリップより前の曲を写した保存は、残しておいた名前を消さない。
#[test]
fn a_save_without_the_clip_does_not_release_the_recording() {
    let mut b = Bench::new(true);
    let (epoch, before) = (b.app.cur.song_doc.edit_epoch(), Box::new(b.app.cur.song_doc.song().clone()));
    let file = b.finish_without_autosave();
    b.app.finish_save(before, b.daw("a"), epoch, None);
    settle_autosaves();
    assert!(file.exists());
}

/// クリップより前の曲を写した保存が、クリップの載った控えを消したら、書き直す。
#[test]
fn a_save_that_misses_the_clip_leaves_an_autosave_with_it() {
    let mut b = Bench::new(true);
    let (epoch, before) = (b.app.cur.song_doc.edit_epoch(), Box::new(b.app.cur.song_doc.song().clone()));
    let file = b.record();
    b.finish(&file);
    settle_autosaves();
    assert!(b.autosave().exists() && !file.exists());
    b.app.finish_save(before, b.daw("a"), epoch, None);
    settle_autosaves();
    b.restart();
    b.reopen_and_restore();
    b.assert_clip();
}

/// 録音中にトラックを消したら、録ったファイルも消える。後から知らせも出ない。
#[test]
fn deleting_the_track_while_recording_deletes_the_recording() {
    for saved in [false, true] {
        let mut b = Bench::new(saved);
        let file = b.record();
        b.app.edit_song(|song| song.tracks.clear());
        b.finish(&file);
        settle_autosaves();
        let left: Vec<_> = std::fs::read_dir(file.parent().unwrap()).unwrap().map(|e| e.unwrap().path()).collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(!b.status().contains("ファイル"), "{}", b.status());
        b.restart();
        if saved {
            b.app.open_path_in_tab(b.daw("a"));
        }
        assert!(!b.status().contains("録音"), "{}", b.status());
    }
}

/// 書き出し / 解析が始まって録音の結果が待たされている間に終了すると、描くのをやめ、クリップにしてから聞く。
#[test]
fn quitting_during_an_export_or_analysis_places_the_held_take_first() {
    use crate::app_types::ExportStage;
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Render {
        Wav,
        Loudness,
        Video,
    }
    for render in [Render::Wav, Render::Loudness, Render::Video] {
        // 結果が、終了の前に届いている / 後に届く。
        for early in [true, false] {
            let mut b = Bench::new(true);
            let file = b.record();
            b.app.cur.recording.requested = false;
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            match render {
                Render::Wav => b.app.cur.transport.export_stage = Some(ExportStage::AudioRender { done: 0, total: 9 }),
                Render::Loudness => b.app.cur.loudness.phase = crate::state::LoudnessPhase::Running,
                Render::Video => {
                    b.app.cur.transport.export_stage = Some(ExportStage::VideoRender { done: 0, total: 9 });
                    b.app.cur.transport.export_cancel = Some(cancel.clone());
                }
            }
            if early {
                b.finish(&file);
                assert_eq!(b.app.cur.recording.deferred_audio_takes.len(), 1);
            }
            b.app.handle_event(AppEvent::Quit(QuitRequest::USER));
            if !early {
                b.finish(&file);
            }
            if render == Render::Video {
                // 書き手が閉じるのを、終了シーケンスと同じだけ待つ。
                let until = b.app.cur.recording.audio_takes[0].wait_until.unwrap();
                assert!(until > Instant::now() + super::TAKE_LIMIT);
                assert!(cancel.load(std::sync::atomic::Ordering::Relaxed) && !b.asks());
                let (project, result) = (b.app.pk(), Err("export cancelled".to_string()));
                b.app.handle_event(AppEvent::ExportFinished { project, result });
            }
            assert!(b.asks() && !b.app.shutdown.is_shutting_down(), "{render:?} {early}: {}", b.status());
            b.assert_clip();
        }
    }
}

/// 書き出しの最中に画面側が落ちても、待たされていた録音をクリップにした控えを残す。
#[test]
fn losing_the_event_loop_during_an_export_keeps_the_held_take() {
    use crate::app_types::ExportStage;
    for stage in [ExportStage::AudioRender { done: 0, total: 9 }, ExportStage::VideoRender { done: 0, total: 9 }] {
        let mut b = Bench::new(true);
        let file = b.record();
        b.app.cur.recording.requested = false;
        b.app.cur.transport.export_stage = Some(stage);
        b.finish(&file);
        b.app.rescue_unsaved_docs(|_| None);
        b.restart();
        b.reopen_and_restore();
        b.assert_clip();
    }
}

/// 待つ上限が別のタブ宛ての event の処理中に来ても、「保存しますか」は、聞いている曲のタブの上に出る。
#[test]
fn the_question_after_the_limit_is_shown_over_its_own_tab() {
    let mut b = Bench::new(true);
    b.record();
    let waiting = b.app.pk();
    b.app.handle_event(AppEvent::Tab(TabEvent::New));
    let other = b.app.pk();
    b.app.cur.song_doc.file_path = Some(b.daw("b"));
    b.app.edit_song(|song| song.bpm = 99.0);
    b.app.switch_tab(waiting);
    b.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    assert!(!b.asks() && b.app.pk() == waiting);
    b.expire();
    // event を通らずに訪ねたタブの中では、まだ聞かない (押していた鍵盤などの後始末、`AppData::release`)。
    b.app.release(crate::state::HeldPress::note(other, 60, false));
    assert!(!b.asks() && b.app.pk() == waiting, "{}", b.status());
    let result = Err("x".to_string());
    b.app.handle_event(AppEvent::ExportFinished { project: other, result });
    assert!(b.asks(), "{}", b.status());
    assert!(b.app.pk() == other, "聞いているのは変更のある曲");
}

/// ループの折り返しが届かないうちに engine が居なくなっても、クリップはループの終わりを越えず、次のクリップを削らない。
#[test]
fn a_wrap_lost_with_the_engine_does_not_run_past_the_loop_end() {
    // 120 BPM / 48 kHz: 1 拍 = 24000 フレーム。録り始めは 8 拍、書けたのは 7200 フレーム = 0.3 拍。
    let spans = |b: &Bench| -> Vec<(f64, f64)> {
        let mut out: Vec<_> =
            b.app.cur.song_doc.song().tracks[0].clips.iter().map(|c| (c.start_beat, c.start_beat + c.length_beats)).collect();
        out.sort_by(|a, b| a.partial_cmp(b).unwrap());
        out
    };
    let near = |got: &[(f64, f64)], want: &[(f64, f64)]| {
        assert_eq!(got.len(), want.len(), "{got:?}");
        assert!(got.iter().zip(want).all(|(g, w)| (g.0 - w.0).abs() < 1e-3 && (g.1 - w.1).abs() < 1e-3), "{got:?}");
    };
    // `heard` = 便ごとの、(トラック, 山の数)。
    let salvage = |heard: &[&[(u32, usize)]]| {
        let mut b = Bench::new(true);
        b.app.edit_song(|song| song.bpm = 120.0);
        b.record();
        let next = b.app.edit_song(|song| {
            let content = song.alloc_content(common::model::ClipContent::default(), "next".into());
            song.place_clip(1, common::model::Clip { start_beat: 8.2, length_beats: 1.0, content_id: content, ..Default::default() });
        });
        assert!(next.is_some());
        b.app.cur.transport.loop_region = common::model::LoopRegion { enabled: true, start_beat: 6.0, end_beat: 8.2 };
        let other = b.app.cur.recording.audio_takes[0].tracks[0].clone();
        let other = PendingTakeTrack { track_id: 2, file: other.file.with_file_name("none.unfinished.wav"), ..other };
        b.app.cur.recording.audio_takes[0].tracks.push(other);
        let (project, take_id) = (b.app.pk(), b.app.cur.recording.next_audio_take_id - 1);
        for sent in heard {
            let tracks = sent.iter().map(|&(track_id, n)| AudioTakePeaks { track_id, peaks: vec![0; n] }).collect();
            let progress = AudioTakeProgress { take_id, sample_rate: 48_000, new_segments: vec![], tracks, failures: vec![] };
            b.app.handle_event(AppEvent::Audio(AudioEvent::AudioTakeProgress { project, progress: Box::new(progress) }));
        }
        b.app.handle_event(AppEvent::Audio(AudioEvent::ChildDisconnected));
        spans(&b)
    };
    let wrapped = [(6.0, 6.1), (8.0, 8.2), (8.2, 9.2)];
    near(&salvage(&[]), &wrapped);
    // 2 本のトラックが交互に先へ進んで届いても、届いたのは 9 山 (4608 フレーム) まで。
    near(&salvage(&[&[(1, 3), (2, 6)], &[(1, 6), (2, 3)]]), &wrapped);
    // 終わりより先まで「折り返していない」と届いていれば (録っている間にループを付けた)、折り返しは無かった。
    near(&salvage(&[&[(1, 12), (2, 12)]]), &[(8.0, 8.3), (8.3, 9.2)]);
}

/// 控えを書けた後、残しておいた名前を消す前に落ちたら、開いたときに片付ける。知らせない。普通の名前の実体が無ければ消さない。
#[test]
fn a_kept_name_left_after_its_song_was_written_is_cleaned_up_on_open() {
    for twin_exists in [true, false] {
        let mut b = Bench::new(true);
        let file = b.record();
        b.finish(&file);
        b.save("a");
        settle_autosaves();
        let twin = common::audio_take::finished_take_name(&file).unwrap();
        std::fs::hard_link(&twin, &file).unwrap();
        if !twin_exists {
            std::fs::remove_file(&twin).unwrap();
        }
        b.restart();
        b.app.open_path_in_tab(b.daw("a"));
        assert_eq!(file.exists(), !twin_exists);
        assert_eq!(b.status().contains(file.to_str().unwrap()), !twin_exists, "{}", b.status());
    }
}

/// クリップを取り消した曲の控えは、録音の名前を消さない。やり直した後の控えは消す。
#[test]
fn an_undone_clip_keeps_the_recording_until_it_is_written() {
    let mut b = Bench::new(true);
    let file = b.finish_without_autosave();
    b.unblock();
    b.app.handle_event(AppEvent::Undo);
    b.app.write_autosave();
    settle_autosaves();
    assert!(b.app.cur.song_doc.song().media.audio_sources.is_empty() && file.exists());
    b.app.handle_event(AppEvent::Redo);
    b.app.write_autosave();
    settle_autosaves();
    b.assert_clip();
    assert!(!file.exists());
}

/// 別のフォルダへの Save As で録音を運べなかったら、録ったときの名前を消さない。
#[test]
fn a_save_as_that_cannot_carry_the_recording_keeps_it() {
    let mut b = Bench::new(true);
    let file = b.finish_without_autosave();
    let daw = b.daw("b");
    std::fs::create_dir_all(daw.parent().unwrap()).unwrap();
    std::fs::write(daw.with_file_name("samples"), b"").unwrap();
    let (epoch, snapshot) = (b.app.cur.song_doc.edit_epoch(), Box::new(b.app.cur.song_doc.song().clone()));
    b.app.finish_save(snapshot, daw, epoch, None);
    settle_autosaves();
    assert!(file.exists(), "{}", b.status());
}

/// 録っている途中で書けなくなったら、その場で知らせて録音は続ける。録り終えたときは同じ理由を繰り返さず、録っている間に
/// 知らせていない理由は出す。
#[test]
fn a_take_that_cannot_be_written_is_reported_once_while_recording() {
    let mut b = Bench::new(true);
    let file = b.record();
    let progress = AudioTakeProgress {
        take_id: b.app.cur.recording.next_audio_take_id - 1,
        sample_rate: 48_000,
        new_segments: vec![],
        tracks: vec![],
        failures: vec![AudioTakeFailure { track_id: 1, error: "disk full".into() }],
    };
    let project = b.app.pk();
    b.app.handle_event(AppEvent::Audio(AudioEvent::AudioTakeProgress { project, progress: Box::new(progress) }));
    assert_eq!(b.status(), "「Vox」はこの先を録れていません: disk full");
    assert!(b.app.cur.recording.requested && b.app.cur.recording.audio_rec_region.is_some(), "録音は続く");

    b.app.ui_ephemeral.status_message.clear();
    let event = b.finished(&file, Some("disk full"));
    b.app.handle_event(event);
    assert_eq!(b.app.cur.song_doc.song().tracks[0].clips.len(), 1, "録れた所まではクリップになる");
    assert!(!b.status().contains("disk full"), "{}", b.status());

    let mut b = Bench::new(true);
    let file = b.record();
    let event = b.finished(&file, Some("disk full"));
    b.app.handle_event(event);
    assert!(b.status().contains("disk full"), "{}", b.status());
}
