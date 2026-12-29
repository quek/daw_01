//! オーディオのセルへの録音: 録れた WAV が「出した音と同時に鳴っていた入力」で、終わりの直後から、それがそのまま鳴る。

use std::path::Path;

use super::*;
use crate::audio_rec::RecHub;
use crate::audio_rec::tests::TempWav;
use common::cell_take::{CellTakeAudio, CellTakeFinished};
use common::model::{AudioContent, AudioEvent, AudioSource, AudioSourcePath, ClipContent, ClipKey, StretchMode, Track, TrackInput};
use common::protocol::AudioEvent as Told;

/// デバイスのフレーム `frame` の入力。隣とは似ていない値なので、1 フレームのずれも分かる。
pub(super) fn input(frame: u64) -> f32 {
    (frame.wrapping_mul(0x9E37_79B9) >> 7 & 0xFFFF) as f32 / 65_536.0 - 0.5
}

/// セルへ録れるトラックと、遅れを申告するプラグイン (9004) だけの黙ったトラック。`cells` = 仮のセルの (clip, 素材)。
fn song(dir: &Path, bpm: f32, cells: &[(u32, u32)]) -> Song {
    let (busy, _) = busy_song(dir);
    let late = common::model::plugins(&busy.tracks[1].devices).next().expect("遅れる plugin").clone();
    let mut song = Song { bpm, ..Song::default() };
    let mut track = Track { id: 1, ..Track::default() };
    for &(clip_id, source_id) in cells {
        let frames = u64::from(SR) * 1_800;
        let path = AudioSourcePath::Absolute("/take.unfinished.wav".into());
        song.media.audio_sources.insert(source_id, AudioSource { path, sample_rate: SR, channels: 1, frames, original_bpm: None, root_key: None });
        let beats = frames as f64 * f64::from(bpm) / 60.0 / f64::from(SR);
        let event = AudioEvent {
            id: 1,
            source_id,
            source_end_frames: frames,
            event_length_beats: beats,
            stretch_mode: StretchMode::Stretch,
            ..AudioEvent::default()
        };
        let content_id = song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), String::new());
        let clip = Clip { id: clip_id, length_beats: beats, content_id, ..Clip::default() };
        track.session_clips.push(SessionClip { scene_id: 0, clip, launch: LaunchSettings::default() });
    }
    song.tracks = vec![track, Track { id: 2, devices: vec![common::model::Device::Plugin(late)], ..Track::default() }];
    song
}

struct Bench {
    r: Rec,
    hub: RecHub,
    told: tokio::sync::mpsc::UnboundedReceiver<Told>,
    out_tx: tokio::sync::mpsc::UnboundedSender<Told>,
    song: Song,
    pdc: u32,
}

impl Bench {
    fn new(tag: &str, dir: &Path, song: Song, n: usize, runners: Option<u32>, pdc: u32) -> Self {
        let empty = Song { tracks: vec![Track { id: 1, ..Track::default() }, song.tracks[1].clone()], ..song.clone() };
        let mut r = Rec::with_latencies(&format!("audio_{tag}"), dir, &empty, n, runners, &[(9004, pdc)].into_iter().collect());
        let (mut hub, tap) = crate::audio_rec::channel();
        hub.cell_secs = 20;
        r.tap = Some(tap);
        r.input_late = 330;
        let (out_tx, told) = tokio::sync::mpsc::unbounded_channel();
        Self { r, hub, told, out_tx, song, pdc }
    }

    /// 本番と同じ順: 録音の実体・素材の表・仮のセルの載った曲。
    fn start(&mut self, take_id: u64, (clip_id, source_id): (u32, u32), path: &Path) {
        let audio = Some(CellTakeAudio { source_id, input: TrackInput::AudioMono { channel: 0 }, path: path.to_path_buf() });
        let request = CellTakeRequest { take_id, track_id: 1, clip_id, audio };
        let started = self.hub.start_cell(KEY, &request, SR, self.out_tx.clone()).expect("始まる");
        let table = self.r.p.shared.recording_sources.load(); // arch-lint: allow-arcswap-load (test)
        let table = table.with(source_id, ClipKey { track_id: 1, clip_id }, started.memory.expect("メモリ"));
        self.r.p.shared.recording_sources.store(Arc::new(table));
        self.r.takes.push(Arc::clone(&started.ctl));
        self.r.p.project().launcher.install_take(started.ctl);
        (self.r.p.send)(AudioCommand::LoadSong { project: KEY, song: self.song.clone() });
    }

    fn finished(&mut self) -> CellTakeFinished {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            match self.told.try_recv() {
                Ok(Told::CellTakeFinished { result, .. }) => return *result,
                Ok(_) => {}
                Err(_) => {
                    assert!(Instant::now() < until, "終わりの知らせが来ない");
                    self.r.turn();
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
        }
    }

    /// WAV は、印の間ごとに「出した音と同時に鳴っていた入力」。戻り値 = WAV。
    fn check_wav(&self, what: &str, done: &CellTakeFinished, path: &Path) -> Vec<f32> {
        let wav = crate::audio_rec::tests::read_wav(path).1;
        let result = done.wav.as_ref().unwrap();
        assert_eq!((result.frames, result.dropped_frames, &result.error), (wav.len() as u64, 0, &None), "{what}");
        // この時計では、時刻がそのままデバイスのフレーム。
        let frame = |ns: u64| (ns as f64 * f64::from(SR) / 1e9).round() as u64;
        for pair in done.marks.windows(2) {
            let first = frame(pair[0].heard_ns) + u64::from(self.r.input_late);
            // 途切れの直後の 2 フレームは、前の区間の先を録ってある。
            let resumed = if done.marks.iter().any(|m| m.frame == pair[0].frame && m.heard_ns < pair[0].heard_ns) { 2 } else { 0 };
            for i in resumed..pair[1].frame - pair[0].frame {
                assert_eq!(wav[(pair[0].frame + i) as usize], input(first + i), "{what}: {} フレーム目 ({:?})", pair[0].frame + i, done.marks);
            }
        }
        wav
    }

    /// 終わりの直後から `laps` 周、WAV の頭から同じ音が鳴る。
    fn check_loop(&mut self, what: &str, done: &CellTakeFinished, wav: &[f32], laps: usize) {
        let last = done.marks.last().unwrap();
        let bar = last.frame as usize;
        // 出す音は、曲の位置より遅延補償の分だけ後ろにある。印はその分を足した「聞こえるフレーム」なので、出力のレイテンシだけ戻す。
        let from = (last.heard_ns as f64 * f64::from(SR) / 1e9).round() as usize - 100;
        while self.r.heard.len() < from + bar * laps {
            self.r.turn();
        }
        let heard = &self.r.heard[from..from + bar * laps];
        let off = heard.iter().enumerate().position(|(i, h)| (h - wav[i % bar]).abs() > 1e-6);
        assert_eq!(off.map(|i| (i, heard[i], wav[i % bar])), None, "{what}: 違う音の位置 (1 周 {bar})");
    }
}

/// ブロックの大きさ・先読み・遅延補償によらず、WAV の頭は小節の頭で、終わりの直後から継ぎ目なく WAV の頭が鳴る。録っている間に
/// 跳んでも、デバイスだけが進んでも、WAV は出した音だけを持つ。
#[test]
fn 録った音は区切りの直後からそのまま鳴る() {
    let dir = bounce_temp_dir("rec_audio");
    for (n, runners, pdc, disturb) in
        [(64, None, 0, false), (256, None, 700, false), (1024, None, 0, false), (256, Some(2), 700, false), (256, None, 700, true)]
    {
        let what = format!("{n} フレーム、{runners:?}、遅れ {pdc}、乱れ {disturb}");
        let wav = TempWav::new(&format!("cell_{n}_{}_{pdc}_{disturb}", runners.is_some()));
        let tag = format!("{n}_{}_{pdc}_{disturb}", runners.is_some());
        let mut b = Bench::new(&tag, &dir, song(&dir, 120.0, &[(CLIP, 3)]), n, runners, pdc);
        b.start(1, (CLIP, 3), &wav.0);
        b.r.play_from(3.0, 0, Some(1));
        b.r.until("始まり", |r| r.heard_start(0));
        b.r.turns(30);
        if disturb {
            b.r.seek(9.3);
            b.r.turns(30);
            b.r.idle(20);
            b.r.turns(30);
        }
        b.r.press(1);
        let done = b.finished();
        assert_eq!(done.end, CellTakeEnd::Looped { length_beats: 4.0 }, "{what}");
        let samples = b.check_wav(&what, &done, &wav.0);
        assert_eq!(samples.len(), 96_002, "{what}: 1 小節と余り");
        assert_eq!(b.r.p.project().pipe.slots[0].latency, b.pdc, "{what}: 前提: 遅延補償が効いている");
        b.check_loop(&what, &done, &samples, 2);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 小節が整数フレームにならないテンポでも、周の終わりに無音は混ざらない。
#[test]
fn 端数のある小節でも周の終わりまで音がある() {
    let dir = bounce_temp_dir("rec_audio_fraction");
    let wav = TempWav::new("cell_fraction");
    let mut b = Bench::new("fraction", &dir, song(&dir, 123.0, &[(CLIP, 3)]), 256, None, 0);
    b.start(1, (CLIP, 3), &wav.0);
    b.r.play_from(0.0, 0, Some(1));
    b.r.until("始まり", |r| r.heard_start(0));
    b.r.press(1);
    let done = b.finished();
    let samples = b.check_wav("123 BPM", &done, &wav.0);
    let bar = 4.0 * 60.0 / 123.0 * f64::from(SR);
    assert!((samples.len() as f64 - bar - 2.0).abs() <= 1.0, "{} / {bar}", samples.len());
    let from = (done.marks.last().unwrap().heard_ns as f64 * f64::from(SR) / 1e9).round() as usize - 100;
    while b.r.heard.len() < from + 5 * bar as usize {
        b.r.turn();
    }
    for lap in 1..=4 {
        let end = from + (bar * f64::from(lap)).round() as usize;
        assert!(b.r.heard[end - 8..end + 8].iter().all(|s| *s != 0.0), "{lap} 周目の終わり: {:?}", &b.r.heard[end - 8..end + 8]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 次の空セルを押したら、前の録音は小節の頭まで、次の録音は小節の頭から、どちらも欠けずに録れる。止めたら、そこまで。
#[test]
fn 続けて録っても前の終わりは欠けない() {
    let dir = bounce_temp_dir("rec_audio_next");
    let wavs = [TempWav::new("cell_next_1"), TempWav::new("cell_next_2")];
    let mut b = Bench::new("next", &dir, song(&dir, 120.0, &[(CLIP, 3), (CLIP + 1, 4)]), 256, Some(2), 700);
    b.start(1, (CLIP, 3), &wavs[0].0);
    b.r.play_from(0.0, 0, Some(1));
    b.r.until("始まり", |r| r.heard_start(0));
    b.start(2, (CLIP + 1, 4), &wavs[1].0);
    b.r.press(2);
    let first = b.finished();
    assert_eq!((first.take_id, first.end), (1, CellTakeEnd::Closed { length_beats: 4.0 }));
    assert_eq!(b.check_wav("前の録音", &first, &wavs[0].0).len(), 96_002);
    b.r.until("次の始まり", |r| r.heard_start(1));
    b.r.turns(100);
    b.r.stop();
    let second = b.finished();
    assert!(matches!(second.end, CellTakeEnd::Closed { length_beats } if (0.5..4.0).contains(&length_beats)), "{:?}", second.end);
    assert_eq!(first.marks.last().unwrap().heard_ns, second.marks[0].heard_ns, "継ぎ目に隙間が無い");
    let samples = b.check_wav("止めた録音", &second, &wavs[1].0);
    assert_eq!(samples.len() as u64, second.marks.last().unwrap().frame + 2, "止めた所まで");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 始まる前にやめた録音は、ファイルも残さない。
#[test]
fn 始まらなかった録音はファイルも残さない() {
    let dir = bounce_temp_dir("rec_audio_withdrawn");
    let wav = TempWav::new("cell_withdrawn");
    let mut b = Bench::new("withdrawn", &dir, song(&dir, 120.0, &[(CLIP, 3)]), 256, None, 0);
    b.start(1, (CLIP, 3), &wav.0);
    b.r.play_from(1.0, 0, Some(1));
    b.r.turns(10);
    (b.r.p.send)(AudioCommand::CancelCellTake { project: KEY, take_id: 1 });
    let done = b.finished();
    assert_eq!((done.end, done.wav.unwrap().frames), (CellTakeEnd::Withdrawn, 0));
    assert!(!wav.0.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 遅延補償の大きい曲では、終わりの後もしばらく音が届く。1 秒を超えても、届いている間は待つ。
#[test]
fn 終わりの後に長く遅れて届く音も欠けない() {
    let dir = bounce_temp_dir("rec_audio_late");
    let wav = TempWav::new("cell_late");
    let mut b = Bench::new("late", &dir, song(&dir, 120.0, &[(CLIP, 3)]), 1024, None, 6_000);
    b.start(1, (CLIP, 3), &wav.0);
    b.r.play_from(0.0, 0, Some(1));
    b.r.until("始まり", |r| r.heard_start(0));
    b.r.press(1);
    b.r.until("終わり", |r| r.takes[0].end().is_some());
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(200));
        b.r.turn();
    }
    let done = b.finished();
    assert_eq!(b.check_wav("遅れ 6000", &done, &wav.0).len(), 96_002);
    let _ = std::fs::remove_dir_all(&dir);
}
