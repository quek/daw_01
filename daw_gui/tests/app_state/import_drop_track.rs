//! r.md #31: ファイルを「トラック一覧の下の空きスペース」にドロップしたときは、
//! 一番上ではなく **一番下** に新規トラックを作ってクリップを貼る
//! (`ImportTrackTarget::NEW_TRACK_BOTTOM`)。
//!
//! headless: 実 D&D の OS イベント (winit `DroppedFile`) は駆動できないので、
//! arrangement view が drop 位置から解決する `ImportTrackTarget` を直接
//! `AppData::handle_event` に流し、下流 (track 生成 + clip 配置) を検証する。
//! import は同期 decode なので assert は dispatch 直後に確定する。
//! import_cache のグローバル汚染を避けるため file_path を temp project に向ける。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::protocol::{AudioCommand, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use common::model::TrackSlot;
use daw_gui::app::{AppData, AppEvent, ImportTrackTarget};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};

use hound::{SampleFormat, WavSpec, WavWriter};
use image::{ImageBuffer, Rgba};
use tempfile::TempDir;

/// headless な `AppData` + import 先の temp project。 TempDir は返して生かして
/// おく (drop すると samples/ の書き込み先が消える)。 既定 Song は未命名のトラックを
/// 1 本 (clip 0 個) 持つ。
fn build_app() -> (
    AppData,
    TempDir,
    UnboundedReceiver<AudioCommand>,
    UnboundedReceiver<PluginCommand>,
) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let event_dispatcher_dyn: Arc<dyn BackgroundDispatcher> = event_dispatcher;
    let mut app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None,
        event_dispatcher_dyn,
        job_dispatcher,
        None,
        None,
        48_000,
    );
    let proj = TempDir::new().unwrap();
    // project_dir = file_path.parent() を temp にして import 物を temp/samples へ。
    app.cur.song_doc.file_path = Some(proj.path().join("proj.daw"));
    (app, proj, audio_rx, plugin_rx)
}

fn write_wav(dir: &Path, name: &str, frames: usize) -> PathBuf {
    let path = dir.join(name);
    let spec = WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut w = WavWriter::create(&path, spec).unwrap();
    for i in 0..frames {
        w.write_sample((i % 100) as i16).unwrap();
    }
    w.finalize().unwrap();
    path
}

fn write_png(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_fn(8, 8, |x, y| Rgba([(x * 32) as u8, (y * 32) as u8, 128, 255]));
    img.save(&path).unwrap();
    path
}

/// 複数ファイルの空きスペース drop (audio) → **1 ファイル 1 本**の新規 track を一番下に
/// 縦に並べ、どれも同じ拍 (drop 位置) に置く。
#[test]
fn audio_multi_drop_creates_one_track_per_file_at_same_beat() {
    let (mut app, src, _a, _p) = build_app();
    let w1 = write_wav(src.path(), "a.wav", 4800);
    let w2 = write_wav(src.path(), "b.wav", 2400);
    let before = app.cur.song_doc.song().tracks.len();

    app.handle_event(AppEvent::ImportAudio {
        paths: vec![w1, w2],
        target: ImportTrackTarget::NEW_TRACK_BOTTOM,
        target_beat: Some(2.0),
    });

    let tracks = &app.cur.song_doc.song().tracks;
    assert_eq!(tracks.len(), before + 2, "ファイルごとに新規 track");
    let new: Vec<_> = tracks[before..].iter().map(|t| (t.name.as_str(), t.clips.len())).collect();
    assert_eq!(new, [("a", 1), ("b", 1)], "ファイル順に縦に並ぶ");
    for t in &tracks[before..] {
        assert_eq!(t.clips[0].start_beat, 2.0, "どれも drop 位置から始まる");
    }
}

/// 行の境目 (`Before(子)`) への drop → その位置・その階層 (グループの中) に新規 track。
#[test]
fn audio_drop_on_row_gap_inserts_in_the_group() {
    let (mut app, src, _a, _p) = build_app();
    let wav = write_wav(src.path(), "a.wav", 4800);
    app.edit_song(|song| {
        let first = song.tracks[0].id;
        let child = song.alloc_track_id();
        song.tracks.push(common::model::Track {
            id: child,
            parent_group_id: Some(first),
            ..common::model::Track::default()
        });
    });
    let (group, child) = {
        let t = &app.cur.song_doc.song().tracks;
        (t[0].id, t[1].id)
    };

    app.handle_event(AppEvent::ImportAudio {
        paths: vec![wav],
        target: ImportTrackTarget::NewTrack { slot: TrackSlot::Before(child), scene_index: None },
        target_beat: Some(0.0),
    });

    let tracks = &app.cur.song_doc.song().tracks;
    assert_eq!(tracks.len(), 3);
    assert_eq!(tracks[1].name, "a", "グループとその子の間に入る");
    assert_eq!(tracks[1].parent_group_id, Some(group), "グループの中");
    assert_eq!(tracks[2].id, child);
}

/// ランチャーの余白へ複数ファイル → ファイルごとに新規 track、全部 **同じシーン** のセル。
#[test]
fn launcher_multi_drop_puts_every_file_in_the_same_scene() {
    let (mut app, src, _a, _p) = build_app();
    let w1 = write_wav(src.path(), "a.wav", 4800);
    let w2 = write_wav(src.path(), "b.wav", 2400);
    let before = app.cur.song_doc.song().tracks.len();

    app.handle_event(AppEvent::ImportAudio {
        paths: vec![w1, w2],
        target: ImportTrackTarget::NewTrack { slot: TrackSlot::Bottom, scene_index: Some(1) },
        target_beat: None,
    });

    let song = app.cur.song_doc.song();
    assert_eq!(song.tracks.len(), before + 2);
    let scenes: Vec<Vec<u32>> = song.tracks[before..]
        .iter()
        .map(|t| t.session_clips.iter().map(|c| c.scene_id).collect())
        .collect();
    assert_eq!(scenes[0].len(), 1);
    assert_eq!(scenes[0], scenes[1], "2 ファイルとも同じシーン");
}

/// 1 小節以上の音はテンポに付いて来る形で、短い音は元の速さのまま置く。元のテンポでは長さも音も変えない。セルは小節の長さに
/// なり、短い音は伸ばさない。
#[test]
fn 取り込んだ音の既定は長さで決まる() {
    use common::model::StretchMode::{Raw, Stretch};
    let (mut app, src, _a, _p) = build_app();
    // 120 BPM で 0.5 拍 / 4 拍 / 5 拍。
    let paths = [("hit", 12_000), ("loop", 96_000), ("take", 120_000)].map(|(name, frames)| write_wav(src.path(), &format!("{name}.wav"), frames));
    let before = app.cur.song_doc.song().tracks.len();
    let mut drop = |scene_index| {
        let first = app.cur.song_doc.song().tracks.len();
        app.handle_event(AppEvent::ImportAudio {
            paths: paths.to_vec(),
            target: ImportTrackTarget::NewTrack { slot: TrackSlot::Bottom, scene_index },
            target_beat: Some(8.0),
        });
        let song = app.cur.song_doc.song();
        let shape = |t: &common::model::Track| {
            let clip = t.all_clips().next().expect("クリップ");
            let e = &song.clip_contents[&clip.content_id].audio_events().expect("audio")[0];
            (e.stretch_mode, e.event_length_beats, clip.length_beats)
        };
        song.tracks[first..].iter().map(shape).collect::<Vec<_>>()
    };
    assert_eq!(drop(None), [(Raw, 0.5, 0.5), (Stretch, 4.0, 4.0), (Stretch, 5.0, 5.0)]);
    assert_eq!(drop(Some(0)), [(Raw, 0.5, 4.0), (Stretch, 4.0, 4.0), (Stretch, 4.0, 4.0)]);
    assert_eq!(app.cur.song_doc.song().tracks.len(), before + 6);
    // 曲の BPM を変えても、セルのループは小節の長さのまま。短い音は同じ秒だけ鳴る。
    app.handle_event(AppEvent::SetSongBpmFromScrub(180.0));
    let song = app.cur.song_doc.song();
    let cells = song.tracks.iter().flat_map(|t| &t.session_clips).map(|c| &c.clip);
    let shape = |c: &common::model::Clip| (song.clip_contents[&c.content_id].audio_events().expect("audio")[0].event_length_beats, c.length_beats);
    assert_eq!(cells.map(shape).collect::<Vec<_>>(), [(0.75, 4.0), (4.0, 4.0), (4.0, 4.0)]);
}

/// 既存 track への drop (audio) → その track に貼るだけ。新規 track は作らない。
#[test]
fn audio_drop_on_existing_track_adds_there() {
    let (mut app, src, _a, _p) = build_app();
    let wav = write_wav(src.path(), "kick.wav", 4800);
    let before = app.cur.song_doc.song().tracks.len();
    let track_id = app.cur.song_doc.song().tracks[0].id;

    app.handle_event(AppEvent::ImportAudio {
        paths: vec![wav],
        target: ImportTrackTarget::Track(track_id),
        target_beat: Some(2.0),
    });

    let tracks = &app.cur.song_doc.song().tracks;
    assert_eq!(tracks.len(), before, "既存 track drop は track を増やさない");
    assert_eq!(tracks[0].clips.len(), 1, "指定した既存 track に clip が付く");
}

/// 空きスペース drop (image) → 一番下 (末尾 push) に新規 track。#31 の核心:
/// 以前の `insert(0)` (一番上) ではなく末尾に入り、先頭 track は無変化。
#[test]
fn image_drop_in_empty_space_creates_track_at_bottom_not_top() {
    let (mut app, src, _a, _p) = build_app();
    let png = write_png(src.path(), "pic.png");
    let before = app.cur.song_doc.song().tracks.len();

    app.handle_event(AppEvent::ImportImage {
        paths: vec![png],
        target: ImportTrackTarget::NEW_TRACK_BOTTOM,
        target_beat: Some(1.0),
    });

    let tracks = &app.cur.song_doc.song().tracks;
    assert_eq!(tracks.len(), before + 1, "新規 image track が 1 本増える");
    assert_eq!(
        tracks.last().unwrap().clips.len(),
        1,
        "末尾 (= 一番下) track に image clip が入る"
    );
    assert!(
        tracks[0].clips.is_empty(),
        "先頭 track は無変化 (index 0 への top-insert をしていない)"
    );
}

/// 画像を音声と混ぜて落としても、1 つの並びとして 1 ファイルずつ次のシーンへ入る。
#[test]
fn image_and_audio_share_one_scene_sequence() {
    let (mut app, src, _a, _p) = build_app();
    let files = vec![write_wav(src.path(), "a.wav", 48_000), write_png(src.path(), "b.png"), write_wav(src.path(), "c.wav", 24_000)];
    let track_id = app.cur.song_doc.song().tracks[0].id;
    let target = ImportTrackTarget::LauncherCell { track_id, scene_index: 0 };
    app.handle_event(AppEvent::ImportFiles { paths: files, target, target_beat: None });
    let song = app.cur.song_doc.song();
    let mut cells: Vec<_> = song.tracks[0]
        .session_clips
        .iter()
        .map(|c| (song.scene_index(c.scene_id).unwrap(), song.clip_content_names[&c.clip.content_id].as_str()))
        .collect();
    cells.sort_unstable();
    assert_eq!(cells, [(0, "a"), (1, "b"), (2, "c")], "{}", app.ui_ephemeral.status_message);
}
