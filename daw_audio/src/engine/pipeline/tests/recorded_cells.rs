//! 録音しながら鳴らすセル (`docs/plan_session_cell_recording.md` §4.4) を、本番と同じ便と書き出しで鳴らす。録音のファイルは
//! どこにも無いので、読みに行けば音が消える。

use super::*;
use crate::audio_source::TakeMemory;
use crate::export::tests::render_mix_in;
use crate::recording_sources::RecordingSources;
use common::model::{
    AudioContent, AudioEvent, AudioSource, AudioSourceId, AudioSourcePath, Clip, ClipContent, ClipKey, SessionClip, StretchMode, Track,
};

const CELL: ClipKey = ClipKey { track_id: 1, clip_id: 7 };
const SOURCE: AudioSourceId = 3;
/// 120 BPM の 1 小節。
const BAR: usize = 2 * SR as usize;
/// 再生の始めは音を立ち上げる。
const FADE: usize = 4 * N;

fn recorded(i: usize) -> f32 {
    0.1 + 0.8 * i as f32 / BAR as f32
}

/// 120 BPM の曲の 1 トラックで、`beats` 拍のセルが録音 `file` を鳴らす。`scene_id` = 0 は録音中の仮のセル。
fn song(scene_id: u32, beats: f64, file: &str) -> Song {
    let mut song = Song { bpm: 120.0, project_id: 1, global_launch_quantize: common::model::LaunchQuantize::Off, ..Song::default() };
    let frames = (beats * f64::from(SR) / 2.0) as u64 + 2;
    let path = AudioSourcePath::ProjectRelative(file.into());
    song.media.audio_sources.insert(SOURCE, AudioSource { path, sample_rate: SR, channels: 1, frames, original_bpm: None, root_key: None });
    let event = AudioEvent {
        id: 1,
        source_id: SOURCE,
        source_end_frames: frames,
        event_length_beats: frames as f64 * 2.0 / f64::from(SR),
        stretch_mode: StretchMode::Stretch,
        ..AudioEvent::default()
    };
    let content_id = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), String::new());
    let clip = Clip { id: CELL.clip_id, length_beats: beats, content_id, ..Clip::default() };
    let session_clips = vec![SessionClip { scene_id, clip, launch: LaunchSettings::default() }];
    song.tracks = vec![Track { id: CELL.track_id, session_clips, launcher: RowPlayback::Launcher { clip_id: CELL.clip_id }, ..Track::default() }];
    song
}

fn load(song: &Song) -> AudioCommand {
    AudioCommand::LoadSong { project: KEY, song: song.clone() }
}

/// 録音が表にある。
fn is_recording(p: &Player) -> bool {
    p.shared.recording_sources.load().get(SOURCE).is_some() // arch-lint: allow-arcswap-load (test)
}

/// 描画が素材を持っている。
fn has_source(p: &Player) -> bool {
    p.shared.audio_clip_renderer.load().sources.contains_key(&SOURCE) // arch-lint: allow-arcswap-load (test)
}

fn assert_same(what: &str, heard: &[f32], want: &[f32]) {
    let off = heard.iter().zip(want).position(|(a, b)| (a - b).abs() > 1e-6);
    assert_eq!(off.map(|i| (i, heard[i], want[i])), None, "{what}: 違う音の位置");
}

/// 頭から 2 小節半を鳴らす。`edits` は、鳴らした小節の数 → 送る物。
fn play(p: &mut Player, edits: &[(f64, Vec<AudioCommand>)]) -> Vec<f32> {
    let mut heard: Vec<f32> = p.record(1)[..N].to_vec();
    let mut edits = edits.iter().peekable();
    while heard.len() < BAR * 5 / 2 {
        if let Some((_, commands)) = edits.next_if(|(at, _)| heard.len() as f64 >= at * BAR as f64) {
            commands.iter().for_each(|c| (p.send)(c.clone()));
        }
        p.next_heard(heard.len() as u64);
        heard.extend_from_slice(&p.dev.master_l[..N]);
    }
    assert!(edits.next().is_none());
    heard
}

/// 録音と同じ音のファイルを `dir` に置いて、`real` を始めから普通のセルとして鳴らした音。
fn play_file(tag: &str, dir: &std::path::Path, real: &Song) -> Vec<f32> {
    std::fs::create_dir_all(dir.join("samples")).unwrap();
    let spec = hound::WavSpec { channels: 1, sample_rate: SR, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut wav = hound::WavWriter::create(dir.join("samples/take.wav"), spec).unwrap();
    (0..BAR + 2).for_each(|i| wav.write_sample(recorded(i)).unwrap());
    wav.finalize().unwrap();
    play(&mut player(tag, dir, real, &DeviceLatencies::new(), None), &[])
}

/// 仮のセルを鳴らしている途中で本物のセルの曲が届いても (その後で編集しても)、始めから普通のファイルのセルとして鳴らした
/// 音と同じ。decode は 1 度も頼まれない。書き出しも、録音中・本物になった後のどちらでも、再生と同じ音になる。
#[test]
fn 録ったセルは本物に替わっても書き出しても同じ音で鳴る() {
    let (dir, file_dir) = (bounce_temp_dir("pipeline_recorded"), bounce_temp_dir("pipeline_recorded_file"));
    let temp = song(0, 3_600.0, "samples/take.unfinished.wav");
    let real = song(5, 4.0, "samples/take.wav");

    let want = play_file("recorded_file", &file_dir, &real);
    assert_same("前提: 1 周目は録ったとおり", &want[FADE..BAR], &(FADE..BAR).map(recorded).collect::<Vec<_>>());

    let before = Song { tracks: vec![Track { id: 1, ..Track::default() }], project_id: 1, ..Song::default() };
    let mut p = player("recorded", &dir, &before, &DeviceLatencies::new(), None);
    let (memory, mut writer) = TakeMemory::allocate(SR, 1, BAR as u64 + 2).unwrap();
    writer.append((0..BAR + 2).map(recorded));
    p.shared.recording_sources.store(Arc::new(RecordingSources::default().with(SOURCE, CELL, memory)));
    (p.send)(load(&temp));
    let written = render_mix_in(&EngineShared::new(), &p.shared, &temp, 0.0, 3.9);
    assert_same("録音中の書き出し", &written.l[FADE..], &want[FADE..]);

    let heard = play(&mut p, &[(0.5, vec![load(&real)]), (1.5, vec![load(&real)])]);
    assert_same("再生", &heard, &want);
    assert!(!is_recording(&p), "本物になったら表から外す");
    let written = render_mix_in(&EngineShared::new(), &p.shared, &real, 0.0, 9.9);
    assert_same("書き出し", &written.l[FADE..], &want[FADE..]);
    assert!(p.decodes.try_recv().is_err(), "録ったファイルを decode しに行く");
    for dir in [dir, file_dir] {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 2 つのトラックで同時に録り (セルの番号は同じ)、途中で別の場所へ保存し、隣の録音が先に本物のセルになっても、鳴っている録音は
/// 途切れず、書きかけのファイルを読みに行かない。
#[test]
fn 二つのトラックで録って途中で保存先を変えても途切れない() {
    let dirs = ["pipeline_two_takes", "pipeline_two_takes_moved", "pipeline_two_takes_file"].map(bounce_temp_dir);
    let [dir, moved, file_dir] = &dirs;
    let want = play_file("two_takes_file", file_dir, &song(5, 4.0, "samples/take.wav"));

    let temp = song(0, 3_600.0, "samples/take.unfinished.wav");
    // 隣のトラックの、鳴らさないセル。
    let beside = |mut left: Song, scene_id: u32, file: &str| {
        let right = song(scene_id, 4.0, file);
        let source = right.media.audio_sources[&SOURCE].clone();
        left.media.audio_sources.insert(SOURCE + 1, source);
        let ClipContent::Audio(mut audio) = right.clip_contents[&right.tracks[0].session_clips[0].clip.content_id].clone() else {
            unreachable!()
        };
        audio.events[0].source_id = SOURCE + 1;
        let content_id = left.alloc_content(ClipContent::Audio(audio), String::new());
        let mut track = Track { id: CELL.track_id + 1, launcher: RowPlayback::Arranger, ..right.tracks[0].clone() };
        track.session_clips[0].clip.content_id = content_id;
        left.tracks.push(track);
        left
    };
    let both = beside(temp.clone(), 0, "samples/other.unfinished.wav");
    let one = beside(temp, 5, "samples/other.wav");
    let none = beside(song(5, 4.0, "samples/take.wav"), 5, "samples/other.wav");

    let mut p = player("two_takes", dir, &Song { project_id: 1, ..Song::default() }, &DeviceLatencies::new(), None);
    let mut table = RecordingSources::default();
    let mut writers = Vec::new();
    for (id, track_id) in [(SOURCE, CELL.track_id), (SOURCE + 1, CELL.track_id + 1)] {
        let (memory, mut writer) = TakeMemory::allocate(SR, 1, BAR as u64 + 2).unwrap();
        writer.append((0..BAR + 2).map(recorded));
        writers.push(writer);
        table = table.with(id, ClipKey { track_id, ..CELL }, memory);
    }
    p.shared.recording_sources.store(Arc::new(table));
    (p.send)(load(&both));
    let save_as = AudioCommand::SetProjectDir { project: KEY, dir: Some(moved.clone()) };
    let heard = play(&mut p, &[(0.2, vec![save_as, load(&both)]), (0.4, vec![load(&one)]), (0.7, vec![load(&none)])]);
    assert_same("再生", &heard, &want);
    assert!(!is_recording(&p), "本物になったら表から外す");
    assert!(p.decodes.try_recv().is_err(), "録ったファイルを decode しに行く");
    for dir in &dirs {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// ほかの素材を読む worker と、録音中に保存先を変えた後の書き出しは、描画を組み直す。そのときも録音中のメモリを使い、
/// 書きかけのファイルを読みに行かない。
#[test]
fn 組み直しても録音中のメモリから鳴る() {
    let (dir, moved) = (bounce_temp_dir("pipeline_recorded_again"), bounce_temp_dir("pipeline_recorded_moved"));
    let mut temp = song(0, 3_600.0, "samples/take.unfinished.wav");
    // いつまでも読めない素材。
    let other = song(5, 4.0, "samples/missing.wav").media.audio_sources.remove(&SOURCE).unwrap();
    temp.media.audio_sources.insert(SOURCE + 1, other);
    let mut p = player("recorded_again", &dir, &Song { project_id: 1, ..Song::default() }, &DeviceLatencies::new(), None);
    let (memory, mut writer) = TakeMemory::allocate(SR, 1, BAR as u64 + 2).unwrap();
    writer.append((0..BAR + 2).map(recorded));
    p.shared.recording_sources.store(Arc::new(RecordingSources::default().with(SOURCE, CELL, memory)));
    (p.send)(load(&temp));

    // 引き継げる描画が無くても、worker は表から引く。
    p.shared.audio_clip_renderer.store(Arc::default());
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(p.decodes.try_recv().expect("読めない素材の分")).ok().unwrap();
    drop(tx);
    crate::project_ctl::decode_worker_loop(rx, SR);
    assert!(has_source(&p), "decode の worker");

    (p.send)(AudioCommand::SetProjectDir { project: KEY, dir: Some(moved.clone()) });
    let written = render_mix_in(&EngineShared::new(), &p.shared, &temp, 0.0, 3.9);
    assert_same("書き出し", &written.l[FADE..], &(FADE..BAR).map(recorded).collect::<Vec<_>>());
    for dir in [dir, moved] {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 同じ口に別のファイルを開いたら、前の曲で録っていたメモリは、同じ id の素材になりすまさない。
#[test]
fn 別の曲を開いたら前の曲の録音は鳴らない() {
    let dir = bounce_temp_dir("pipeline_recorded_other");
    let temp = song(0, 3_600.0, "samples/take.unfinished.wav");
    let mut p = player("recorded_other", &dir, &Song { project_id: 1, ..Song::default() }, &DeviceLatencies::new(), None);
    let (memory, _writer) = TakeMemory::allocate(SR, 1, 64).unwrap();
    p.shared.recording_sources.store(Arc::new(RecordingSources::default().with(SOURCE, CELL, memory)));
    (p.send)(load(&temp));
    assert!(has_source(&p));
    (p.send)(load(&Song { project_id: 2, ..song(5, 4.0, "samples/other.wav") }));
    assert!(!has_source(&p));
    assert!(!is_recording(&p));
    assert_eq!(p.decodes.try_iter().count(), 1, "新しい曲の素材はファイルから読む");
    let _ = std::fs::remove_dir_all(&dir);
}
