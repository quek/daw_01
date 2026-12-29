//! オーディオのセルへの録音: 出来るセルの中身と、録った音のファイルの行き先。

use std::path::{Path, PathBuf};

use common::audio_device::{AudioChannelInfo, AudioDeviceInfo, ChannelRange};
use common::audio_take::{AudioTakeResult, is_unfinished_take};
use common::cell_take::CellTakeAudio;
use common::model::{
    AudioEvent, AudioSource, AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint, AutomationTarget, ClipContent,
    StretchMode, TrackInput,
};
use common::protocol::AudioEvent as AudioEvt;

use super::*;
use crate::handler::audio_rec::tests::{WRITTEN, write_partial};

const INPUT: TrackInput = TrackInput::AudioMono { channel: 0 };
/// 120 BPM の 1 小節。
const BAR: u64 = 96_000;

/// オーディオ入力のトラック 1・2 と、列 1 つ。
fn audio_bench() -> (Bench, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = bench_of(crate::test_support::headless_app_with_data_root(tmp.path()), 1);
    b.app.audio_device.info = Some(AudioDeviceInfo {
        sample_rate: 48_000,
        input_channels: vec![AudioChannelInfo { index: 0, name: String::new() }],
        active_inputs: ChannelRange { first: 0, count: 1 },
        ..Default::default()
    });
    b.app.edit_song(|song| song.tracks.iter_mut().for_each(|t| t.input = INPUT));
    b.play();
    b.sent();
    (b, tmp)
}

/// 録り終えた WAV。
fn write_wav(path: &Path, frames: u64) {
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    (0..frames).for_each(|_| w.write_sample(0.5_f32).unwrap());
    w.finalize().unwrap();
}

impl Bench {
    /// 録り始め、engine へ頼んだ録り方と、鳴らす曲に載った仮のセルを返す。
    fn start_audio(&mut self, track: u32) -> (u64, CellTakeAudio, (AudioEvent, AudioSource)) {
        self.press(track, 0);
        let sent = self.sent();
        let asked = sent.iter().find_map(|c| if let AudioCommand::StartCellTake { request, .. } = c { request.audio.clone() } else { None });
        let song = sent.iter().rev().find_map(|c| if let AudioCommand::LoadSong { song, .. } = c { Some(song) } else { None }).unwrap();
        (self.take(), asked.expect("オーディオの録音を頼む"), cell_audio(song, track).expect("仮のセル"))
    }

    /// `marks` の印で、`frames` フレーム (`error` = 書けなくなった理由) を録り終えた。
    fn finish_audio(&mut self, take_id: u64, end: CellTakeEnd, marks: Vec<CellTakeMark>, frames: u64, error: Option<&str>) {
        let path = self.app.cur.recording.cell_takes.get(take_id).unwrap().audio.as_ref().unwrap().file.clone();
        let wav = Some(AudioTakeResult { track_id: 1, path, frames, dropped_frames: 0, error: error.map(str::to_string) });
        let result = Box::new(CellTakeFinished { take_id, end, marks, wav });
        self.app.handle_event(AppEvent::Audio(AudioEvt::CellTakeFinished { project: self.app.pk(), result }));
    }

    fn made(&self, track: u32) -> Option<(AudioEvent, AudioSource)> {
        cell_audio(self.app.cur.song_doc.song(), track)
    }

    fn status(&self) -> &str {
        &self.app.ui_ephemeral.status_message
    }

    fn file_of(&self, source: &AudioSource) -> PathBuf {
        source.path.resolve(self.app.project_dir().as_deref()).unwrap()
    }
}

/// トラック `track` の最初のセルの音と素材。
fn cell_audio(song: &common::model::Song, track: u32) -> Option<(AudioEvent, AudioSource)> {
    let cell = song.track_by_id(track)?.session_clips.first()?;
    let ClipContent::Audio(content) = &song.clip_contents[&cell.clip.content_id] else { return None };
    let event = content.events.first()?.clone();
    let source = song.media.audio_sources[&event.source_id].clone();
    Some((event, source))
}

/// 録った音が、録っている間に鳴っていたのと同じ読み方で、テンポに付いてくるセルになる。ファイルは普通の名前になる。
#[test]
fn an_audio_take_becomes_a_cell_that_follows_the_tempo() {
    let (mut b, _tmp) = audio_bench();
    let (id, asked, (heard, source)) = b.start_audio(1);
    assert_eq!((asked.input, asked.source_id), (INPUT, heard.source_id));
    assert!(is_unfinished_take(&asked.path) && asked.path.is_file());
    assert!(b.app.cur.song_doc.song().media.audio_sources.is_empty(), "録っている間は曲に無い");
    // 弾いた音は、オーディオの録音には入らない。
    b.heard(id, 4);
    b.note(60, 1.0, 2.0);
    assert!(!b.app.cur.recording.cell_takes.get(id).unwrap().has_notes());

    write_wav(&asked.path, BAR + 2);
    b.finish_audio(id, CellTakeEnd::Looped { length_beats: 4.0 }, marks(4), BAR + 2, None);
    let (event, made) = b.made(1).unwrap_or_else(|| panic!("{}", b.status()));
    assert_eq!(b.track(1).session_clips[0].clip.length_beats, 4.0);
    assert_eq!(event.stretch_mode, StretchMode::Stretch);
    #[allow(clippy::cast_precision_loss)]
    let rate = |e: &AudioEvent| e.source_end_frames as f64 / e.event_length_beats;
    assert_eq!((rate(&heard), rate(&event)), (24_000.0, 24_000.0), "読む位置は替わる瞬間に跳ばない");
    assert_eq!((made.frames, made.channels, made.sample_rate, made.original_bpm), (BAR + 2, 1, 48_000, Some(120.0)));
    assert_eq!(source.path, made.path);
    let file = b.file_of(&made);
    assert!(!is_unfinished_take(&file) && file.is_file());
    let content = b.track(1).session_clips[0].clip.content_id;
    assert_eq!(b.app.cur.song_doc.song().content_name(content), "T1 録音");
    b.undo();
    assert!(b.made(1).is_none());
}

/// 録っている間に違うテンポで鳴ったら、録れた長さがそのまま小節の数になる。
#[test]
fn a_take_recorded_at_another_speed_still_fits_its_bars() {
    let (mut b, _tmp) = audio_bench();
    let (id, asked, _) = b.start_audio(1);
    write_wav(&asked.path, 80_000);
    let mark = |beats: u32| CellTakeMark { beat: f64::from(beats), frame: u64::from(beats) * 20_000, heard_ns: START };
    let progress = Box::new(CellTakeProgress { take_id: id, from: 0, marks: vec![mark(0), mark(1)], peaks: vec![] });
    b.app.handle_event(AppEvent::Audio(AudioEvt::CellTakeProgress { project: b.app.pk(), progress }));
    b.app.flush_song_sync();
    let sent = b.sent();
    let song = sent.iter().rev().find_map(|c| if let AudioCommand::LoadSong { song, .. } = c { Some(song) } else { None }).unwrap();
    let (heard, _) = cell_audio(song, 1).unwrap();
    #[allow(clippy::cast_precision_loss)]
    let rate = heard.source_end_frames as f64 / heard.event_length_beats;
    assert!((rate - 20_000.0).abs() < 1e-6, "ループの前に、出来上がりと同じ読み方になる: {rate}");
    b.finish_audio(id, CellTakeEnd::Looped { length_beats: 4.0 }, vec![mark(0), mark(4)], 80_000, None);
    let (event, source) = b.made(1).unwrap();
    assert!((event.event_length_beats - 4.0).abs() < 1e-9, "{}", event.event_length_beats);
    assert_eq!(source.original_bpm, Some(144.0));
}

/// 移調している曲で録っても、聞こえたとおりの高さで鳴る。移調に付いてこないトラックは、そのまま。
#[test]
fn a_take_undoes_the_transpose_it_was_recorded_under() {
    let (mut b, _tmp) = audio_bench();
    b.app.edit_song(|song| {
        song.transpose = 2;
        song.track_by_id_mut(2).unwrap().follow_transpose = false;
    });
    let pitch = |b: &mut Bench, track| b.start_audio(track).2.0.pitch_semitones;
    let got = [pitch(&mut b, 1), pitch(&mut b, 2)];
    assert_eq!(got, [-2.0, 0.0]);
    assert!(got[1].is_sign_positive(), "画面に -0.0 と出ない");
}

/// 止まっているときに押すと、止まっている位置ではなく、録り始めるホームの移調を打ち消す。
#[test]
fn a_take_started_from_rest_undoes_the_transpose_at_home() {
    let (mut b, _tmp) = audio_bench();
    b.app.edit_song(|song| {
        // 0 拍から移調 0、80 拍から +2。
        let point = |(id, time_beat, value)| AutomationPoint { id, time_beat, value, curve: AutomationCurve::Hold };
        let points = [(1, 0.0, 0.0), (2, 80.0, 2.0)].map(point).to_vec();
        let content_id = song.alloc_content(ClipContent::Automation(AutomationContent { points, next_point_id: 3 }), String::new());
        let clips = vec![AutomationClip { id: 1, length_beats: 160.0, content_id, ..AutomationClip::default() }];
        song.song_lanes.push(AutomationLane { id: 1, clips, ..AutomationLane::new(AutomationTarget::SongTranspose, 0.0) });
    });
    let mut pitch = |playhead, home, playing| {
        let transport = &mut b.app.cur.transport;
        (transport.playhead_beat, transport.home_beat, transport.is_playing) = (Some(playhead), Some(home), playing);
        b.app.recorded_pitch(1)
    };
    assert_eq!([pitch(84.0, 0.0, false), pitch(4.0, 80.0, false), pitch(84.0, 0.0, true)], [0.0, -2.0, -2.0]);
}

/// 始まる前にやめた録音とトラックを消した録音は、ファイルも残さず、知らせも出さない。
#[test]
fn a_take_that_is_thrown_away_leaves_no_file() {
    let (mut b, _tmp) = audio_bench();
    let (first, withdrawn, _) = b.start_audio(1);
    b.finish_audio(first, CellTakeEnd::Withdrawn, Vec::new(), 0, None);
    let (second, deleted, _) = b.start_audio(2);
    b.heard(second, 1);
    let before = b.status().to_string();
    b.app.handle_event(AppEvent::DeleteTracks(vec![2]));
    b.play();
    assert!(!withdrawn.path.exists() && !deleted.path.exists());
    assert!(b.app.cur.recording.cell_takes.iter().next().is_none());
    assert_eq!(b.status(), before);
}

/// 録れない理由は、押したときと、engine に断られたときに出る。
#[test]
fn a_refused_take_says_why() {
    let (mut b, _tmp) = audio_bench();
    let (id, asked, _) = b.start_audio(1);
    b.finish_audio(id, CellTakeEnd::Refused, Vec::new(), 0, Some("メモリを確保できません"));
    assert_eq!(b.status(), "セルへの録音を始められませんでした: メモリを確保できません");
    assert!(!asked.path.exists());
    b.app.edit_song(|song| song.tracks[0].input = TrackInput::AudioMono { channel: 7 });
    b.press(1, 0);
    assert!(b.status().starts_with("入力がデバイスに無いため録音しません: T1 ("), "{}", b.status());
    assert!(b.app.cur.recording.cell_takes.iter().next().is_none());
}

/// 途中で書けなくなっても、engine が居なくなっても、ファイルに入っている所まではセルになる。1 フレームも無ければ、セルは作らない。
#[test]
fn what_reached_the_file_is_never_lost() {
    for lost_engine in [false, true] {
        let (mut b, _tmp) = audio_bench();
        let (id, asked, _) = b.start_audio(1);
        b.heard(id, 5);
        write_partial(&asked.path);
        if lost_engine {
            let _ = b.app.salvage_recordings_of_lost_engine();
        } else {
            b.finish_audio(id, CellTakeEnd::Looped { length_beats: 8.0 }, marks(8), 0, Some("空きがありません"));
            assert_eq!(b.status(), "録音が途中で止まったので、録れた所までをセルにしました: 空きがありません");
        }
        let (event, source) = b.made(1).unwrap_or_else(|| panic!("{}", b.status()));
        assert_eq!((event.source_end_frames, source.frames), (u64::from(WRITTEN), u64::from(WRITTEN)));
        assert_eq!(b.track(1).session_clips[0].clip.length_beats, 8.0);
        assert_eq!(hound::WavReader::open(b.file_of(&source)).unwrap().duration(), WRITTEN);
    }
    let (mut b, _tmp) = audio_bench();
    let (id, asked, _) = b.start_audio(1);
    b.heard(id, 1);
    b.finish_audio(id, CellTakeEnd::Closed { length_beats: 1.0 }, marks(1), 0, Some("空きがありません"));
    assert!(b.made(1).is_none() && !asked.path.exists());
    assert_eq!(b.status(), "録音できませんでした: 空きがありません");
}
