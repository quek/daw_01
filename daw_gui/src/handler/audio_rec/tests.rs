//! 録った音が、クリップになる前に無くならないこと。

use std::path::{Path, PathBuf};

use common::app_dirs::AppDirs;
use common::audio_device::{AudioChannelInfo, AudioDeviceInfo, ChannelRange};
use common::audio_take::{
    AudioTakeProgress, AudioTakeResult, AudioTakeSegment, AudioTakesFinished, is_unfinished_take, recover_take,
};
use common::model::{Track, TrackInput};
use common::protocol::AudioEvent;

use crate::event::AppEvent;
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
        let progress = AudioTakeProgress { take_id, sample_rate: 48_000, new_segments: vec![SEGMENT], tracks: vec![] };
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

    fn status(&self) -> &str {
        &self.app.ui_ephemeral.status_message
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

/// クリップになった直後に本体が落ちても、録音は次の起動の控えに載っている。
#[test]
fn a_crash_right_after_the_clip_keeps_the_take() {
    for saved in [false, true] {
        let mut b = Bench::new(saved);
        let file = b.record();
        b.finish(&file);
        b.assert_clip();
        crate::autosave_writer::writer().wait_idle();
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
