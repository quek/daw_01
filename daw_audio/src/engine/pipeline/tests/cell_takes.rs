//! セルへの録音の始まり・終わりと、聞こえた音に合わせた印。

use super::*;
use crate::audio_rec::cell::{CellTakeCtl, HeardMark};
use crate::device::clock::DeviceClock;
use crate::device::input::DeviceIo;
use crate::launcher::RowPhase;
use common::cell_take::{CellTakeEnd, CellTakeRequest};
use common::model::{Clip, FollowAction, FollowActionKind, SessionClip};

mod audio;

const CLIP: u32 = 900;

/// 録音できる曲を開いたデバイス。出したフレームを数える。
struct Rec {
    p: Player,
    n: usize,
    out: u64,
    clock: DeviceClock,
    takes: Vec<Arc<CellTakeCtl>>,
    /// 録音の取り込み口と、入力のレイテンシ、出した音の全部。
    tap: Option<crate::audio_rec::RecorderTap>,
    input_late: u32,
    heard: Vec<f32>,
}

/// 印と終わり方。
struct Done {
    end: CellTakeEnd,
    marks: Vec<HeardMark>,
}

impl Rec {
    fn new(tag: &str, dir: &std::path::Path, song: &Song, n: usize, runners: Option<u32>) -> Self {
        Self::with_latencies(tag, dir, song, n, runners, &DeviceLatencies::new())
    }

    fn with_latencies(tag: &str, dir: &std::path::Path, song: &Song, n: usize, runners: Option<u32>, latencies: &DeviceLatencies) -> Self {
        let p = player(&format!("rec_{tag}"), dir, song, latencies, runners);
        let clock = DeviceClock { zero_ns: 0.0, epoch: 1 };
        let mut r = Self { p, n, out: 0, clock, takes: Vec::new(), tap: None, input_late: 0, heard: Vec::new() };
        r.turns(4);
        r
    }

    fn turn(&mut self) {
        let io = DeviceIo {
            out_frame: self.out,
            output_latency_frames: 100,
            input_latency_frames: self.input_late,
            clock: self.clock,
            ..DeviceIo::NONE
        };
        self.p.dev.process_buffer(&self.p.bridge, &self.p.scope, &self.p.device_scope, SR, self.n, io);
        self.heard.resize(self.out as usize, 0.0);
        self.heard.extend_from_slice(&self.p.dev.master_l[..self.n]);
        self.capture();
        self.out += self.n as u64;
        if self.p.project().pipe.pool().is_some() {
            std::thread::sleep(Duration::from_micros(500));
        }
    }

    /// この回の入力を録音の取り込み口へ渡す。
    fn capture(&mut self) {
        if let Some(tap) = &mut self.tap {
            let input: Vec<f32> = (self.out..self.out + self.n as u64).map(audio::input).collect();
            tap.capture_block(self.out, self.n, |ch| (ch == 0).then_some(&input[..]));
        }
    }

    /// 曲を描かずに、デバイスだけが `n` 回進む。
    fn idle(&mut self, n: usize) {
        for _ in 0..n {
            self.capture();
            self.out += self.n as u64;
        }
    }

    fn turns(&mut self, n: usize) {
        (0..n).for_each(|_| self.turn());
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let until = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(Instant::now() < until, "{what}: 来ない");
            self.turn();
        }
    }

    /// 聞こえている拍。
    fn beat(&self) -> f64 {
        self.p.bridge.find_project(KEY).unwrap().playhead_beat()
    }

    fn until_beat(&mut self, beat: f64) {
        self.until("拍", |r| r.beat() >= beat);
    }

    /// セル `clip_id` への録音 `take_id` を届ける。
    fn arrive(&mut self, take_id: u64, clip_id: u32) {
        let track_id = self.p.project().cached_song.as_ref().unwrap().tracks[0].id;
        let ctl = Arc::new(CellTakeCtl::new(KEY, &CellTakeRequest { take_id, track_id, clip_id, audio: None }));
        self.takes.push(Arc::clone(&ctl));
        self.p.project().launcher.install_take(ctl);
    }

    fn press(&mut self, take_id: u64) {
        (self.p.send)(AudioCommand::RecordCell { project: KEY, take_id });
    }

    fn play_from(&mut self, beat: f64, preroll_samples: u64, take_id: Option<u64>) {
        let samples = self.p.project().tempo_map.beat_to_samples(beat, SR);
        (self.p.send)(AudioCommand::BeginAtomic { project: KEY });
        (self.p.send)(AudioCommand::SeekTo { project: KEY, samples });
        (self.p.send)(AudioCommand::Play { project: KEY, preroll_samples });
        if let Some(take_id) = take_id {
            self.press(take_id);
        }
        (self.p.send)(AudioCommand::EndAtomic { project: KEY });
    }

    fn seek(&mut self, beat: f64) {
        let samples = self.p.project().tempo_map.beat_to_samples(beat, SR);
        (self.p.send)(AudioCommand::SeekTo { project: KEY, samples });
    }

    fn stop(&mut self) {
        (self.p.send)(AudioCommand::Stop { project: KEY });
    }

    fn phase(&mut self) -> RowPhase {
        self.p.project().launcher.rows().track_row(0).tail
    }

    fn heard_start(&self, take: usize) -> bool {
        self.takes[take].marks_written() > 0
    }

    fn done(&mut self, take: usize) -> Done {
        self.until("終わりの知らせ", |r| r.takes[take].end().is_some());
        let mut marks = Vec::new();
        self.takes[take].drain_marks(&mut marks);
        assert!(marks.is_sorted_by(|a, b| a.beat <= b.beat && a.frame <= b.frame && a.heard_frame <= b.heard_frame), "{marks:?}");
        Done { end: self.takes[take].end().unwrap(), marks }
    }
}

impl Done {
    fn length(&self) -> f64 {
        match self.end {
            CellTakeEnd::Looped { length_beats } | CellTakeEnd::Closed { length_beats } => length_beats,
            _ => panic!("録れていない: {:?}", self.end),
        }
    }

    /// 印の両端が、始まりと長さに合っている。
    fn check(&self, what: &str, beats_per_frame: f64) {
        let (first, last) = (self.marks[0], self.marks[self.marks.len() - 1]);
        assert!(first.beat.abs() <= beats_per_frame && first.frame == 0, "{what}: {first:?}");
        assert!((last.beat - self.length()).abs() <= 2.0 * beats_per_frame, "{what}: {last:?} / {}", self.length());
        assert!((last.frame as f64 * beats_per_frame - self.length()).abs() <= 2.0 * beats_per_frame, "{what}: {last:?}");
    }
}

/// 仮のセル (scene id 0、長さは上限) の載った 4/4 の曲。
fn song(dir: &std::path::Path, bpm: f32, tempo: &[(f64, f64)]) -> Song {
    let mut song = bar_song(dir, bpm, tempo, true);
    let mut clip = song.tracks[0].session_clips[0].clone();
    (clip.scene_id, clip.clip.id, clip.clip.length_beats) = (0, CLIP, 3_600.0);
    song.tracks[0].put_session_clip(clip);
    song
}

const BPF: f64 = 1.0 / 24_000.0;

/// 押した次の小節の頭から録り、もう一度押した次の区切りでループに移る。始まりも終わりも、ブロックの大きさと先読みによらず小節の頭が
/// 聞こえるフレーム。
#[test]
fn 小節の頭から録って小節の区切りでループに移る() {
    let dir = bounce_temp_dir("rec_basic");
    for bpm in [120.0_f32, 123.0] {
        let song = song(&dir, bpm, &[]);
        for (n, runners) in [(64, None), (256, None), (1024, None), (256, Some(2))] {
            let what = format!("{bpm} BPM、{n} フレーム、{runners:?}");
            let mut r = Rec::new(&format!("basic_{bpm}_{n}_{}", runners.is_some()), &dir, &song, n, runners);
            r.play_from(0.0, 0, None);
            r.until_beat(1.0);
            // 続けて鳴っているので、聞こえるフレームは拍から決まる。
            let at = r.p.bridge.find_project(KEY).unwrap().playhead_samples();
            let zero = r.out - at;
            r.arrive(1, CLIP);
            r.press(1);
            r.until_beat(6.0);
            assert_eq!(r.phase(), RowPhase::Recording { clip_id: CLIP }, "{what}");
            r.press(1);
            let done = r.done(0);
            assert_eq!(done.end, CellTakeEnd::Looped { length_beats: 4.0 }, "{what}");
            done.check(&what, f64::from(bpm) / 60.0 / f64::from(SR));
            let heard = |beat: f64| zero as f64 + beat * 60.0 / f64::from(bpm) * f64::from(SR) + 100.0;
            for (mark, beat) in [(done.marks[0], 4.0), (*done.marks.last().unwrap(), 8.0)] {
                assert!((mark.heard_frame as f64 - heard(beat)).abs() <= 1.5, "{what}: {mark:?} (拍 {beat} は {})", heard(beat));
            }
            assert_eq!(done.marks.len(), 5, "{what}: 途切れていない {:?}", done.marks);
            assert!(matches!(r.phase(), RowPhase::Cell { clip_id: CLIP, launch_beat, loop_len, looping: true, .. } if launch_beat == 8.0 && loop_len == 4.0), "{what}: {:?}", r.phase());
            // 上限の長さの仮のセルに合わせ直さない。
            r.until_beat(13.0);
            assert!(matches!(r.phase(), RowPhase::Cell { loop_len, .. } if loop_len == 4.0), "{what}");
            assert!(r.p.project().launcher.takes_idle(), "{what}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 止まっている所から、再生と一緒に押せば、ホームの拍から録る。カウントインの間は待つ。
#[test]
fn 停止とカウントインから録ると_ホームの拍から始まる() {
    let dir = bounce_temp_dir("rec_start");
    let song = song(&dir, 120.0, &[]);
    for runners in [None, Some(2)] {
        for preroll in [0, 96_000] {
            let what = format!("{runners:?} {preroll}");
            let mut r = Rec::new(&format!("start_{preroll}_{}", runners.is_some()), &dir, &song, N, runners);
            r.arrive(1, CLIP);
            r.play_from(4.0, preroll, Some(1));
            if preroll > 0 {
                r.until("カウントイン", |r| r.p.bridge.find_project(KEY).unwrap().preroll_remaining() < 40_000);
                assert!(r.takes[0].end().is_none() && !r.heard_start(0), "{what}");
            }
            r.until_beat(5.0);
            r.press(1);
            let done = r.done(0);
            assert_eq!(done.end, CellTakeEnd::Looped { length_beats: 4.0 }, "{what}");
            done.check(&what, BPF);
            assert!(r.beat() < 8.2, "{what}: 4 拍から録った ({})", r.beat());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 小節の頭がサンプルの間に落ちるテンポでは、そこへ跳ぶと小節の頭より僅かに後ろに居る。それでも 1 小節逃げずに、そこから録って
/// 1 小節で終わる。曲の頭でない 1 小節のループの中でも同じ。
#[test]
fn サンプルに丸めた小節の頭からも録れる() {
    let dir = bounce_temp_dir("rec_rounded");
    let mut late = 0;
    for bpm in [120.0_f32, 123.0, 130.0, 140.0] {
        let song = song(&dir, bpm, &[]);
        for from in [4.0, 8.0, 12.0] {
            for (runners, looping) in [(None, false), (None, true), (Some(2), true)] {
                let what = format!("{bpm} BPM、{from} 拍、{runners:?}、ループ {looping}");
                let mut r = Rec::new(&format!("rounded_{bpm}_{from}_{looping}_{}", runners.is_some()), &dir, &song, N, runners);
                let map = r.p.project().tempo_map.clone();
                late += usize::from(map.samples_to_beat(map.beat_to_samples(from, SR), SR) > from + 1e-6);
                if looping {
                    r.p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: from, end_beat: from + 4.0 };
                }
                r.arrive(1, CLIP);
                r.play_from(from, 0, Some(1));
                r.until("始まり", |r| r.heard_start(0));
                assert!(r.beat() < from + 0.1, "{what}: {} 拍から録った", r.beat());
                // ループの中では、2 周目の終わりで終える。
                if looping {
                    r.until("2 周目", |r| r.takes[0].marks_written() > 4);
                }
                r.press(1);
                let done = r.done(0);
                assert_eq!(done.end, CellTakeEnd::Looped { length_beats: if looping { 8.0 } else { 4.0 } }, "{what}");
                done.check(&what, f64::from(bpm) / 60.0 / f64::from(SR));
            }
        }
        // ループの途中で押しても、次の周の頭から録れる。
        let mut r = Rec::new(&format!("rounded_wait_{bpm}"), &dir, &song, N, None);
        r.p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 4.0, end_beat: 8.0 };
        r.arrive(1, CLIP);
        r.play_from(5.0, 0, Some(1));
        let lap = (4.0 * 60.0 / f64::from(bpm) * f64::from(SR) / N as f64) as usize;
        for _ in 0..lap {
            r.turn();
        }
        assert!(r.heard_start(0), "{bpm} BPM: 1 周待っても始まらない");
    }
    assert!(late > 0, "前提: 丸めで小節の頭より後ろに居る所がある");
    let _ = std::fs::remove_dir_all(&dir);
}

/// カウントインの間に取り消したら始まらない。押し直しただけなら始まる。
#[test]
fn カウントインの間に取り消すと録らない() {
    let dir = bounce_temp_dir("rec_count_in");
    let song = song(&dir, 120.0, &[]);
    let project = KEY;
    type Cmd = (&'static str, AudioCommand, bool);
    let cases: [Cmd; 2] = [
        ("取り消し", AudioCommand::CancelCellTake { project, take_id: 1 }, false),
        ("押し直し", AudioCommand::RecordCell { project, take_id: 1 }, true),
    ];
    for (k, (what, cmd, starts)) in cases.into_iter().enumerate() {
        let mut r = Rec::new(&format!("count_in_{k}"), &dir, &song, N, None);
        r.arrive(1, CLIP);
        r.play_from(0.0, 96_000, Some(1));
        r.turns(20);
        (r.p.send)(cmd);
        r.until_beat(1.0);
        assert_eq!(r.heard_start(0), starts, "{what}");
        assert_eq!(r.takes[0].end(), (!starts).then_some(CellTakeEnd::Withdrawn), "{what}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 始まりと終わりの前後のどのブロックで止めても、知らせは 1 回来て、長さは聞こえた所まで。続きから鳴らしても録音に戻らない。
#[test]
fn どこで止めても聞こえた所までで閉じる() {
    let dir = bounce_temp_dir("rec_stop");
    let song = song(&dir, 120.0, &[]);
    let (mut withdrawn, mut closed, mut looped) = (0, 0, 0);
    for edge in [4.0, 8.0] {
        for k in 0..12_u32 {
            let what = format!("{edge} 拍の前後 {k}");
            let mut r = Rec::new(&format!("stop_{edge}_{k}"), &dir, &song, N, Some(2));
            r.arrive(1, CLIP);
            r.play_from(edge - 1.0, 0, None);
            if edge == 8.0 {
                // 4 拍から録っている所へ持っていく。
                r.play_from(3.9, 0, None);
            }
            r.press(1);
            if edge == 8.0 {
                r.until("始まり", |r| r.heard_start(0));
                r.press(1);
            }
            r.until_beat(edge - 8.0 * 256.0 * BPF + f64::from(k) * 256.0 * BPF);
            r.stop();
            r.turns(8);
            let done = r.done(0);
            match done.end {
                CellTakeEnd::Withdrawn => {
                    assert!(done.marks.is_empty(), "{what}");
                    withdrawn += 1;
                }
                CellTakeEnd::Looped { length_beats } => {
                    assert_eq!(length_beats, 4.0, "{what}");
                    looped += 1;
                }
                CellTakeEnd::Closed { length_beats } => {
                    assert!(length_beats > 0.0 && length_beats <= 4.0, "{what}: {length_beats}");
                    done.check(&what, BPF);
                    closed += 1;
                }
                CellTakeEnd::Refused => panic!("{what}"),
            }
            assert!(!matches!(r.phase(), RowPhase::Recording { .. }), "{what}");
            (r.p.send)(AudioCommand::PlayContinue { project: KEY });
            r.turns(20);
            assert!(!matches!(r.phase(), RowPhase::Recording { .. }), "{what}: 続きから鳴らした");
        }
    }
    assert!(withdrawn > 0 && closed > 0 && looped > 0, "前提: 全部の終わり方が出る ({withdrawn}, {closed}, {looped})");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 録っている間に跳んでも・曲のループが折り返しても、続きから数えて小節の倍数で終わる。印の前後で、出したフレームは途切れない。
#[test]
fn 跳んでも折り返しても小節の倍数で終わる() {
    let dir = bounce_temp_dir("rec_jump");
    let song = song(&dir, 120.0, &[]);
    for runners in [None, Some(2)] {
        for (tag, looping) in [("seek", false), ("wrap", true)] {
            let what = format!("{tag} {runners:?}");
            let mut r = Rec::new(&format!("jump_{tag}_{}", runners.is_some()), &dir, &song, N, runners);
            r.arrive(1, CLIP);
            if looping {
                // 小節の倍数でないループ。
                r.p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 3.0, end_beat: 6.0 };
            }
            r.play_from(3.0, 0, Some(1));
            r.until("始まり", |r| r.heard_start(0));
            r.turns(40);
            if !looping {
                r.seek(9.3);
                r.turns(40);
                r.press(1);
                r.turns(3);
                r.seek(1.7);
            } else {
                r.press(1);
            }
            let done = r.done(0);
            assert_eq!(done.end, CellTakeEnd::Looped { length_beats: 4.0 }, "{what}");
            done.check(&what, BPF);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 計画した後・聞こえる前の始まりと終わりの所で跳んでも、押しは消えない。
#[test]
fn 聞こえる前に跳んでも押しは消えない() {
    let dir = bounce_temp_dir("rec_undo");
    let song = song(&dir, 120.0, &[]);
    let mut undone = [0, 0];
    for k in 0..10 {
        let mut r = Rec::new(&format!("undo_{k}"), &dir, &song, N, Some(2));
        r.arrive(1, CLIP);
        r.play_from(3.8, 0, Some(1));
        r.until_beat(4.0 - 6.0 * 256.0 * BPF + f64::from(k) * 256.0 * BPF);
        undone[0] += usize::from(!r.heard_start(0) && matches!(r.phase(), RowPhase::Recording { .. }));
        r.seek(3.5);
        r.until("始まり", |r| r.heard_start(0));
        r.press(1);
        r.until("終わりの前", |r| r.beat() >= 7.95 || r.takes[0].end().is_some());
        r.turns(k as usize);
        let planned = matches!(r.phase(), RowPhase::Cell { .. }) && r.takes[0].end().is_none();
        undone[1] += usize::from(planned);
        r.seek(2.2);
        let done = r.done(0);
        assert_eq!(done.end, CellTakeEnd::Looped { length_beats: done.length() });
        assert!((done.length() / 4.0).fract() == 0.0, "{k}: {}", done.length());
        done.check(&format!("{k}"), BPF);
        r.turns(4);
        assert!(matches!(r.phase(), RowPhase::Cell { clip_id: CLIP, loop_len, .. } if loop_len == done.length()), "{k}: {:?}", r.phase());
    }
    assert!(undone[0] > 0 && undone[1] > 0, "前提: 計画だけ済んだ始まりと終わりを捨てている {undone:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 別の操作が行を動かしたら、その操作の効いた所で閉じる。待っている録音なら始まらない。
#[test]
fn ほかの操作が行を動かすと閉じる() {
    let dir = bounce_temp_dir("rec_interrupt");
    let song = song(&dir, 120.0, &[]);
    let id = song.tracks[0].id;
    let project = KEY;
    let launch = AudioCommand::LaunchCell { project, track_id: id, lane_id: 0, clip_id: 77, press: CellPress::Fire, immediate: false };
    let ops = [
        ("■", AudioCommand::StopRow { project, track_id: id, lane_id: 0, immediate: false }),
        ("全部 ■", AudioCommand::StopAllRows { project, immediate: false }),
        ("アレンジ", AudioCommand::SwitchAllToArranger { project }),
        ("別のセル", launch),
    ];
    for (k, (what, op)) in ops.into_iter().enumerate() {
        for recording in [false, true] {
            let mut r = Rec::new(&format!("interrupt_{k}_{recording}"), &dir, &song, N, None);
            r.arrive(1, CLIP);
            r.play_from(if recording { 3.9 } else { 1.0 }, 0, Some(1));
            if recording {
                r.until("始まり", |r| r.heard_start(0));
            }
            r.turns(10);
            (r.p.send)(op.clone());
            let done = r.done(0);
            if recording {
                assert_eq!(done.end, CellTakeEnd::Closed { length_beats: 4.0 }, "{what}");
                done.check(what, BPF);
            } else {
                assert_eq!(done.end, CellTakeEnd::Withdrawn, "{what}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 録っている行・待っている行は、行のフォローアクションでも列のフォローアクションでも、曲の主導権が変わっても動かない。
#[test]
fn フォローアクションと曲の値では録音は動かない() {
    let dir = bounce_temp_dir("rec_follow");
    let mut song = song(&dir, 120.0, &[]);
    let follow = FollowAction { enabled: true, a: FollowActionKind::Next, ..FollowAction::default() };
    // 1 拍ごとに次の列へ移る 2 つの列。
    let next = song.push_scene();
    let mut cell = song.tracks[0].session_clips.iter().find(|c| c.clip.id == 77).unwrap().clone();
    (cell.clip.length_beats, cell.launch.follow) = (1.0, follow.clone());
    cell.launch.quantize = common::model::LaunchQuantize::Off;
    let first = cell.scene_id;
    let other = SessionClip { scene_id: next, clip: Clip { id: 78, ..cell.clip.clone() }, ..cell.clone() };
    song.tracks[0].put_session_clip(cell);
    song.tracks[0].put_session_clip(other);
    song.scenes.iter_mut().for_each(|s| s.follow = follow.clone());
    let mut r = Rec::new("follow", &dir, &song, N, None);
    r.play_from(0.0, 0, None);
    (r.p.send)(AudioCommand::LaunchScene { project: KEY, scene_id: first, pressed: true, immediate: false });
    r.until_beat(1.5);
    r.arrive(1, CLIP);
    r.press(1);
    r.until("始まり", |r| r.heard_start(0));
    assert!((r.beat() - 4.0).abs() < 0.1, "{}", r.beat());
    // 前に鳴らしていたセルを消し、主導権も変える。
    let mut edited = song.clone();
    edited.tracks[0].session_clips.retain(|c| c.clip.id != 77);
    edited.tracks[0].launcher = RowPlayback::Arranger;
    (r.p.send)(AudioCommand::LoadSong { project: KEY, song: edited });
    r.until_beat(9.0);
    assert_eq!(r.phase(), RowPhase::Recording { clip_id: CLIP });
    r.press(1);
    assert_eq!(r.done(0).end, CellTakeEnd::Looped { length_beats: 8.0 });
    let _ = std::fs::remove_dir_all(&dir);
}

/// 同じトラックの次の空セルを押すと、小節の頭で前の録音を閉じて次を録る。
#[test]
fn 録っている間に次のセルを押すと小節の頭で入れ替わる() {
    let dir = bounce_temp_dir("rec_next");
    let mut r = Rec::new("next", &dir, &song(&dir, 120.0, &[]), N, Some(2));
    r.arrive(1, CLIP);
    r.play_from(3.5, 0, Some(1));
    r.until_beat(5.0);
    r.arrive(2, CLIP + 1);
    r.press(2);
    let first = r.done(0);
    assert_eq!(first.end, CellTakeEnd::Closed { length_beats: 4.0 });
    r.until("次の始まり", |r| r.heard_start(1));
    r.until_beat(9.0);
    r.press(2);
    let second = r.done(1);
    assert_eq!(second.end, CellTakeEnd::Looped { length_beats: 4.0 });
    assert_eq!(first.marks.last().unwrap().heard_frame, second.marks[0].heard_frame, "継ぎ目に隙間が無い");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 閉じる頼み・トラックを消した・無効にした・書き出しで、必ず閉じる。
#[test]
fn 行や曲がなくなれば閉じる() {
    let dir = bounce_temp_dir("rec_close");
    let song = song(&dir, 120.0, &[]);
    let mut deleted = song.clone();
    deleted.tracks.clear();
    let mut disabled = song.clone();
    disabled.tracks[0].enabled = false;
    type Act = Box<dyn FnOnce(&mut Rec)>;
    let acts: [(&str, Act); 5] = [
        ("今すぐ", Box::new(|r| r.takes[0].cut())),
        ("トラックの削除", Box::new(move |r| (r.p.send)(AudioCommand::LoadSong { project: KEY, song: deleted }))),
        ("トラックの無効化", Box::new(move |r| (r.p.send)(AudioCommand::LoadSong { project: KEY, song: disabled }))),
        ("書き出し", Box::new(|r| {
            let rt = &mut r.p.dev.projects[0];
            rt.idle_for_export(r.p.bridge.project(rt.telemetry_slot), DeviceIo::NONE, N);
        })),
        ("project を閉じる", Box::new(|r| {
            r.p.project().cancel_all();
            r.p.project().launcher.close_takes();
        })),
    ];
    for (k, (what, act)) in acts.into_iter().enumerate() {
        let mut r = Rec::new(&format!("close_{k}"), &dir, &song, N, None);
        r.arrive(1, CLIP);
        r.play_from(3.9, 0, Some(1));
        r.until("始まり", |r| r.heard_start(0));
        r.turns(20);
        act(&mut r);
        let done = r.done(0);
        assert!(matches!(done.end, CellTakeEnd::Closed { length_beats } if (0.1..1.0).contains(&length_beats)), "{what}: {:?}", done.end);
        done.check(what, BPF);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// テンポの坂では、印の間を直線でつないでも 0.5 ms とずれない。曲が止まっていた時間は、印の前後に分かれる。
#[test]
fn 印はテンポの坂と途切れを写す() {
    let dir = bounce_temp_dir("rec_marks");
    let song = song(&dir, 120.0, &[(0.0, 100.0), (16.0, 180.0)]);
    let mut r = Rec::new("marks", &dir, &song, N, None);
    r.arrive(1, CLIP);
    r.play_from(3.9, 0, Some(1));
    r.until("始まり", |r| r.heard_start(0));
    r.turns(50);
    // デバイスだけが進み、時計も当て直された。
    r.out += 48_000;
    r.clock.epoch += 1;
    r.turns(50);
    r.press(1);
    let done = r.done(0);
    assert_eq!(done.end, CellTakeEnd::Looped { length_beats: 4.0 });
    let gaps: Vec<_> = done.marks.windows(2).filter(|w| w[0].clock.epoch != w[1].clock.epoch).collect();
    assert_eq!(gaps.len(), 1);
    assert_eq!((gaps[0][0].frame, gaps[0][0].heard_frame + 48_000), (gaps[0][1].frame, gaps[0][1].heard_frame), "{:?}", gaps[0]);
    let map = r.p.project().tempo_map.clone();
    let start = map.beat_to_samples(4.0, SR) as f64;
    for w in done.marks.windows(2) {
        let mid = f64::midpoint(w[0].beat, w[1].beat);
        let line = f64::midpoint(w[0].frame as f64, w[1].frame as f64);
        let want = map.beat_to_samples(4.0 + mid, SR) as f64 - start;
        assert!((line - want).abs() < 24.0, "{mid} 拍: {line} (本当は {want})");
    }
    assert!((4..200).contains(&done.marks.len()), "{}", done.marks.len());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 上限を越える前の区切りで、押さなくてもループに移る。
#[test]
fn 上限の手前の区切りで終わる() {
    let dir = bounce_temp_dir("rec_limit");
    let mut r = Rec::new("limit", &dir, &song(&dir, 120.0, &[]), N, None);
    r.p.project().launcher.set_take_limit(5.0);
    r.arrive(1, CLIP);
    r.play_from(3.9, 0, Some(1));
    // 1 小節 2 秒。
    assert_eq!(r.done(0).end, CellTakeEnd::Looped { length_beats: 8.0 });
    let _ = std::fs::remove_dir_all(&dir);
}

/// 跳んだ後に次のセルを押しても、次の録音は小節の頭から始まる (前の録音の区切りは、跳んだ分だけ小節の頭とずれている)。
#[test]
fn 跳んだ後に次のセルを押しても小節の頭から始まる() {
    let dir = bounce_temp_dir("rec_next_jump");
    let mut r = Rec::new("next_jump", &dir, &song(&dir, 120.0, &[]), N, None);
    r.arrive(2, CLIP + 1);
    r.arrive(1, CLIP);
    r.play_from(3.5, 0, Some(1));
    r.until_beat(5.0);
    r.seek(6.0);
    r.turns(4);
    r.press(2);
    r.until("次の始まり", |r| r.heard_start(0));
    assert!((r.beat() - 8.0).abs() < 0.05, "{}", r.beat());
    let first = r.done(1);
    assert!(matches!(first.end, CellTakeEnd::Closed { length_beats } if (length_beats - 3.0).abs() < 0.1), "{:?}", first.end);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 始まりを計画しただけの間に押した ■ は、その計画を捨てても効く。
#[test]
fn 計画を捨てても後から押した停止は残る() {
    let dir = bounce_temp_dir("rec_undo_stop");
    let song = song(&dir, 120.0, &[]);
    let mut r = Rec::new("undo_stop", &dir, &song, N, Some(2));
    r.arrive(1, CLIP);
    r.play_from(3.8, 0, Some(1));
    r.until("始まりの計画", |r| matches!(r.phase(), RowPhase::Recording { .. }));
    assert!(!r.heard_start(0), "前提: まだ聞こえていない");
    (r.p.send)(AudioCommand::StopRow { project: KEY, track_id: song.tracks[0].id, lane_id: 0, immediate: false });
    // 停止を読んだブロックも、一緒に捨てる。
    r.turn();
    assert!(!r.heard_start(0), "前提: まだ聞こえていない");
    r.seek(3.5);
    let done = r.done(0);
    assert_eq!((done.end, done.marks.len()), (CellTakeEnd::Withdrawn, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 止まっている間は、小節の頭に居ても始まらない。
#[test]
fn 止まっている間は始まらない() {
    let dir = bounce_temp_dir("rec_idle");
    let mut r = Rec::new("idle", &dir, &song(&dir, 120.0, &[]), N, None);
    r.arrive(1, CLIP);
    r.press(1);
    assert_eq!(r.done(0).end, CellTakeEnd::Withdrawn);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 録っている間に止めたら、録ったセルが行に載ったまま止まる。曲にそのセルが入って届いても、撃つのを待つ形にならない。
#[test]
fn 止めた録音のセルは撃つのを待たない() {
    let dir = bounce_temp_dir("rec_stopped");
    let mut song = song(&dir, 120.0, &[]);
    let mut r = Rec::new("stopped", &dir, &song, N, Some(2));
    r.arrive(1, CLIP);
    r.play_from(3.9, 0, Some(1));
    r.until_beat(9.0);
    r.stop();
    r.turns(8);
    assert!(matches!(r.done(0).end, CellTakeEnd::Closed { length_beats } if length_beats > 4.0));
    let scene_id = song.push_scene();
    let mut cell = song.tracks[0].session_clips.iter().find(|c| c.clip.id == CLIP).unwrap().clone();
    song.tracks[0].session_clips.retain(|c| c.clip.id != CLIP);
    (cell.scene_id, cell.clip.length_beats) = (scene_id, 8.0);
    song.tracks[0].put_session_clip(cell);
    song.tracks[0].launcher = RowPlayback::Launcher { clip_id: CLIP };
    (r.p.send)(AudioCommand::LoadSong { project: KEY, song });
    r.turns(50);
    assert!(matches!(r.phase(), RowPhase::Cell { clip_id: CLIP, loop_len, .. } if loop_len == 8.0), "{:?}", r.phase());
    let _ = std::fs::remove_dir_all(&dir);
}
