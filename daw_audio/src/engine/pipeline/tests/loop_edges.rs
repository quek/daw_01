//! 位置が跳ぶ所 (ループの端・count-in の終わり・停止・テンポの変更) の、セルの時計・モニターする入力・クリック。

use super::loop_turns::{play_to_split, set_loop};
use super::*;
use crate::device::input::{DeviceIo, InputBlock};
use common::audio_device::ChannelRange;
use common::model::{MonitorMode, TrackInput};

/// 音の出ない曲 (クリックだけを聞く)。
fn silent(dir: &std::path::Path, bpm: f32, tempo: &[(f64, f64)]) -> Song {
    let mut song = bar_song(dir, bpm, tempo, false);
    song.tracks[0].muted = true;
    song
}

/// `n` フレームのコールバック 1 回。
fn callback_of(p: &mut Player, n: usize, io: DeviceIo<'_>) {
    p.dev.process_buffer(&p.bridge, &p.scope, &p.device_scope, SR, n, io);
}

/// メトロノームを入れて `beat` 拍から鳴らす。
fn play_clicks(p: &mut Player, beat: f64) {
    p.run(4);
    p.shared.metronome_enabled.store(true, Ordering::Release);
    let at = p.project().tempo_map.beat_to_samples(beat, SR);
    p.shared.pending_seek.store(at, Ordering::Release);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
}

/// `more` の間鳴らして聞こえたクリックの位置。
fn clicks_while(p: &mut Player, mut more: impl FnMut(&mut Player) -> bool) -> Vec<usize> {
    let mut out = Vec::new();
    while more(p) {
        p.callback();
        out.extend(p.output().map(|(l, _)| l));
        std::thread::sleep(Duration::from_micros(200));
    }
    let clicks: Vec<usize> = onsets(&out).into_iter().map(|x| x.0).collect();
    // クリックは 40ms。始まったブロックだけで切れていない。
    for &at in clicks.iter().filter(|at| **at + 1_000 < out.len()) {
        assert!(out[at + 900..at + 1_000].iter().any(|x| *x != 0.0), "{at} のクリックが途中で切れた");
    }
    clicks
}

/// 1 回より短いループは割らずに端を越えて描く。セルの時計は、越えて描いた分も進む。
#[test]
fn 一回より短いループでもセルは自分の長さで回る() {
    let dir = bounce_temp_dir("edges_cell");
    for (name, tempo) in [("一定", &[][..]), ("坂", &[(0.0, 120.0), (16.0, 121.0)][..])] {
        let song = bar_song(&dir, 120.0, tempo, true);
        let mut p = player(&format!("edges_cell_{}", tempo.len()), &dir, &song, &DeviceLatencies::new(), None);
        p.run(4);
        // 1 周 200 サンプル (1 回は 256)。
        set_loop(&mut p, 5.0, 5.0 + 200.0 / 24_000.0);
        let start = p.project().tempo_map.beat_to_samples(5.0, SR);
        p.shared.pending_seek.store(start, Ordering::Release);
        let out: Vec<f32> = p.listen(900).into_iter().map(|x| x.0).collect();
        let hits = onsets(&out);
        assert!(hits.len() >= 2, "{name}: 前提: 2 度は鳴る {hits:?}");
        let gap = (hits[1].0 - hits[0].0) as f64;
        assert!((gap - 96_000.0).abs() < 1_500.0, "{name}: 4 拍のセルの 1 周が {gap} サンプル");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 入力をモニターするトラックの曲を、0.1〜0.13 拍のループで鳴らす。
fn monitoring(tag: &str, dir: &std::path::Path, runners: Option<u32>) -> Player {
    let mut song = bar_song(dir, 120.0, &[], false);
    let t = &mut song.tracks[0];
    t.input = TrackInput::AudioMono { channel: 0 };
    t.monitor = MonitorMode::On;
    let mut p = player(tag, dir, &song, &DeviceLatencies::new(), runners);
    // モニターするのは、前に出ている曲だけ。
    p.dev.shared.scope_project.store(KEY.0, Ordering::Release);
    p.run(4);
    set_loop(&mut p, 0.1, 0.13);
    p
}

/// 割れた回の途中まで出した所で閉じても、後ろの断片のモニターの手が留まったままにならない。
#[test]
fn 割れた回の途中で閉じても手は残らない() {
    let dir = bounce_temp_dir("edges_close");
    let mut p = monitoring("edges_close", &dir, Some(2));
    play_to_split(&mut p, 0);
    // 回の長さが揺れる環境。
    p.project().pipe.period.1 = 0;
    callback_of(&mut p, 8, DeviceIo::NONE);
    let pipe = &p.project().pipe;
    let held = (pipe.play + 1..pipe.next).any(|q| pipe.slot(q).rest > 0 && !pipe.slot(q).live.held.is_empty());
    assert!(pipe.offset > 0 && held, "前提: 前半の途中で、後半は入力を待っている");
    p.dev.cancel_all();
    let until = Instant::now() + Duration::from_secs(2);
    while p.project().in_flight() {
        assert!(Instant::now() < until, "手が留まったまま");
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// ループの端で割れた回でも、モニターの音は入力の同じ位置から出る。
#[test]
fn 直列でも割れた回のモニターは入力とそろう() {
    let dir = bounce_temp_dir("edges_monitor");
    for runners in [None, Some(2)] {
        let mut p = monitoring(&format!("edges_monitor_{}", runners.is_some()), &dir, runners);
        let mut gain = None;
        for turn in 0..60_usize {
            #[allow(clippy::cast_precision_loss)]
            let input: Vec<f32> = (0..N).map(|k| 0.1 + 0.000_01 * (turn * N + k) as f32).collect();
            let block = InputBlock::new(&input, N, N, ChannelRange { first: 0, count: 1 }, (turn * N) as u64);
            callback_of(&mut p, N, DeviceIo { input: block, ..DeviceIo::NONE });
            std::thread::sleep(Duration::from_millis(1));
            if turn < 20 {
                continue;
            }
            for (k, ((got, _), sent)) in p.output().zip(&input).enumerate() {
                let g = *gain.get_or_insert(got / sent);
                assert!(g > 0.1 && (got / sent - g).abs() < 1e-3, "{runners:?}: {turn} 回目の {k} が {got} (入力 {sent}、倍率 {g})");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// ループの終わりちょうどの拍は、折り返した先 (拍の外) で鳴らない。
#[test]
fn ループの終わりの拍のクリックは鳴らない() {
    let dir = bounce_temp_dir("edges_click_loop");
    for (bpm, tempo) in [(120.0, &[(0.0, 150.0), (4.0, 170.0), (8.0, 230.0), (16.0, 240.0)][..]), (62.5, &[][..]), (133.0, &[][..])] {
        let mut p = player(&format!("edges_click_loop_{bpm}"), &dir, &silent(&dir, bpm, tempo), &DeviceLatencies::new(), None);
        p.run(4);
        p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 2.5, end_beat: 8.0 };
        play_clicks(&mut p, 2.5);
        let (mut laps, mut last) = (0, 0);
        let clicks = clicks_while(&mut p, |p| {
            let at = p.shared.playhead.load(Ordering::Acquire);
            laps += usize::from(at < last);
            last = at;
            laps < 6 || p.project().playhead_beats < 2.9
        });
        assert_eq!(clicks.len(), 5 * 6, "{bpm}: 1 周に拍 3〜7 の 5 回 {clicks:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// count-in の長さが 1 サンプル未満だけ切り上がるテンポでも、曲の頭 (拍の外) に余計なクリックが入らない。
#[test]
fn count_in_の終わりの拍は曲の頭で鳴らない() {
    let dir = bounce_temp_dir("edges_click_countin");
    let mut p = player("edges_click_countin", &dir, &silent(&dir, 130.0, &[]), &DeviceLatencies::new(), None);
    let beats = (8.0 * 60.0 * f64::from(SR) / 130.0_f64).round() as u64;
    play_clicks(&mut p, 2.5);
    p.shared.pending_count_in.store(beats, Ordering::Release);
    let clicks = clicks_while(&mut p, |p| p.project().playhead_beats < 2.9);
    assert_eq!(clicks.len(), 8, "{clicks:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// クリックは拍子の分母の音符ごとに鳴り、小節の頭だけ高い。曲でも count-in でも同じ。
#[test]
fn クリックは分母の音符ごとに鳴り小節の頭が強い() {
    let dir = bounce_temp_dir("edges_click_meter");
    // (拍子, 1 小節の拍)。
    for (sig, bar) in [((4, 4), 4.0), ((3, 4), 3.0), ((5, 4), 5.0), ((6, 8), 3.0), ((7, 8), 3.5), ((2, 2), 4.0)] {
        let mut song = silent(&dir, 120.0, &[]);
        song.time_sig = sig;
        let mut p = player(&format!("edges_click_meter_{}_{}", sig.0, sig.1), &dir, &song, &DeviceLatencies::new(), None);
        play_clicks(&mut p, 0.0);
        let frames = (bar * 24_000.0) as usize;
        p.shared.pending_count_in.store(frames as u64, Ordering::Release);
        let mut out = Vec::new();
        while out.len() < 3 * frames + 4 * N {
            p.callback();
            out.extend(p.output().map(|(l, _)| l));
        }
        let clicks: Vec<usize> = onsets(&out).into_iter().map(|x| x.0).filter(|at| at + 1_000 < out.len()).collect();
        // 880 Hz と 440 Hz を、始まりから 20ms の間に 0 を跨ぐ回数で見分ける。
        let strong = |at: usize| out[at..at + 960].windows(2).filter(|w| w[0] * w[1] < 0.0).count() > 26;
        let per_bar = usize::from(sig.0);
        for (k, &at) in clicks.iter().enumerate().take(3 * per_bar) {
            assert_eq!(strong(at), k % per_bar == 0, "{sig:?}: {k} 個目 {clicks:?}");
            let want = clicks[0] + k * frames / per_bar;
            assert!(at.abs_diff(want) < 16, "{sig:?}: {k} 個目が {at} (期待 {want})");
        }
        assert!(clicks.len() >= 3 * per_bar, "{sig:?}: {clicks:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 再生中にテンポを変えても、描き溜めの間のクリックは抜けず、二度鳴りもしない。
#[test]
fn テンポを変えてもクリックは拍ごとに_1_度だけ鳴る() {
    let dir = bounce_temp_dir("edges_click_bpm");
    for bpms in [[100.0, 60.0, 90.0, 50.0, 80.0, 45.0], [150.0, 230.0, 160.0, 300.0, 200.0, 290.0]] {
        let mut p = player(&format!("edges_click_bpm_{}", bpms[0]), &dir, &silent(&dir, 120.0, &[]), &DeviceLatencies::new(), Some(2));
        play_clicks(&mut p, 0.0);
        let mut next = 0;
        let clicks = clicks_while(&mut p, |p| {
            let beat = p.project().playhead_beats;
            // 描き溜めが次の拍を跨いだ所で変える。
            if next < bpms.len() && beat > 1.02 + next as f64 {
                (p.send)(AudioCommand::LoadSong { project: KEY, song: silent(&dir, bpms[next], &[]) });
                next += 1;
            }
            p.bridge.find_project(KEY).unwrap().playhead_beat() < 7.9
        });
        assert_eq!((next, clicks.len()), (bpms.len(), 8), "{bpms:?}: 拍 0〜7 {clicks:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 鳴らし始めは、描き溜めができるまで無音で待ち、鳴り出したらもう待たない。止まっていた間のブロックが、捨てた後も描き終わらずに
/// 残っていても同じ (1 回だけ鳴って、また無音に戻らない)。
#[test]
fn 鳴り出した後に待ちへ戻らない() {
    let dir = bounce_temp_dir("edges_click_prime");
    let mut p = player("edges_click_prime", &dir, &silent(&dir, 120.0, &[]), &DeviceLatencies::new(), Some(2));
    play_clicks(&mut p, 0.0);
    // 残して出す 1 つは間に合い、捨てたブロックは、この回と次の回の頭ではまだ終わっていない。
    p.project().pipe.late.store(0b110, Ordering::Relaxed);
    p.callback();
    let pipe = &p.project().pipe;
    assert!(pipe.priming > 0 && pipe.slot(pipe.play).is_cancelled(), "前提: 捨てたブロックが残っている");
    let heard = (0..100).find(|_| { p.callback(); p.output().any(|x| x.0 != 0.0) });
    assert!(heard.is_some(), "前提: クリックが鳴る");
    assert_eq!(p.project().pipe.priming, 0, "鳴り出したのに、まだ待っている");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 再生したままシークしても、鳴りかけだったクリックの残りは行き先で鳴らない。
#[test]
fn 再生中にシークしたクリックの残りは行き先で鳴らない() {
    let dir = bounce_temp_dir("edges_click_seek");
    for runners in [None, Some(2)] {
        let mut p = player(&format!("edges_click_seek_{}", runners.is_some()), &dir, &silent(&dir, 120.0, &[]), &DeviceLatencies::new(), runners);
        play_clicks(&mut p, 0.0);
        let mut last = p.callback();
        while p.output().all(|x| x.0 == 0.0) {
            last = p.next_heard(last);
        }
        let to = p.project().tempo_map.beat_to_samples(4.5, SR);
        p.shared.pending_seek.store(to, Ordering::Release);
        // シークの回は、前の位置の音を fade-out する。
        p.callback();
        let (mut loudest, mut beat) = (0.0_f32, 0.0);
        while beat < 4.9 {
            p.run(1);
            beat = p.project().playhead_beats;
            if (4.5..4.9).contains(&beat) {
                loudest = p.output().map(|x| x.0.abs()).fold(loudest, f32::max);
            }
        }
        assert_eq!(loudest, 0.0, "{runners:?}: 前のクリックの続き");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 止めたときに鳴りかけだったクリックの残りは、次の再生で鳴らない。
#[test]
fn 止めたクリックの残りは次の再生で鳴らない() {
    let dir = bounce_temp_dir("edges_click_stop");
    for runners in [None, Some(2)] {
        let mut p = player(&format!("edges_click_stop_{}", runners.is_some()), &dir, &silent(&dir, 120.0, &[]), &DeviceLatencies::new(), runners);
        play_clicks(&mut p, 0.0);
        let mut last = p.callback();
        while p.output().all(|x| x.0 == 0.0) {
            last = p.next_heard(last);
        }
        p.shared.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
        p.run(10);
        play_clicks(&mut p, 0.5);
        let loudest = (0..30).flat_map(|_| { p.run(1); p.output().map(|x| x.0.abs()).collect::<Vec<_>>() }).fold(0.0, f32::max);
        assert_eq!(loudest, 0.0, "{runners:?}: 前のクリックの続き");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 曲のループがセルより短くても、折返しでセルのノートを切らず、鳴らし直さない。ノートから数える変調も、折返しをまたいで続く。
/// アレンジのノートは折返しで切れて、頭から鳴る。
#[test]
fn 曲の折返しでセルのノートは鳴り直さない() {
    use common::model::{
        AdsrConfig, Clip, ClipContent, Device, MidiContent, ModSource, ModSourceKind, Note, PluginInstance, RowPlayback, SessionClip, Track,
    };
    use common::port_config::PortConfig;
    // 1 拍 = 24,000 フレーム。どの端もブロックの切れ目に乗らない。
    const NOTE: usize = 91_200;
    const LAP: usize = 96_000;
    const LOOP: usize = 45_013;
    let dir = bounce_temp_dir("edges_cell_notes");
    let ports = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
    let synth = PluginInstance { id: 9100, ..PluginInstance::with_ports("p".into(), common::plugin_format::PluginFormat::Clap, ports) };
    let mut song = Song { bpm: 120.0, tracks: vec![Track { id: 1, devices: vec![Device::Plugin(synth)], ..Track::default() }], ..Song::default() };
    let mut midi = MidiContent::default();
    let (id, probability) = (midi.alloc_note_id(), common::model::FULL_NOTE_PROBABILITY);
    midi.notes.push(Note { id, start_beat: 0.0, duration_beats: 3.8, pitch: 64, velocity: 100, muted: false, probability, feel: Default::default() });
    let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
    song.place_clip(1, Clip { length_beats: 4.0, content_id, ..Clip::default() });
    let scene_id = song.push_scene();
    let clip = Clip { id: 77, length_beats: 4.0, content_id, ..Clip::default() };
    song.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
    let adsr = AdsrConfig { attack_ms: 300.0, decay_ms: 10.0, sustain: 1.0, release_ms: 10.0 };
    song.mod_sources.push(ModSource { id: 1, owner_track_id: 1, color: [0.0; 3], kind: ModSourceKind::Adsr(adsr), enabled: true });
    let target = AutomationTarget::PluginParam { device_id: 9100, param_id: 1, legacy_device_index: None };
    song.tracks[0].mod_routings = vec![ModRouting { id: 1, target, source_id: 1, depth: 0.8, polarity: Polarity::Unipolar, enabled: true }];
    song.enforce_edit_invariants();

    for cell in [true, false] {
        song.tracks[0].launcher = if cell { RowPlayback::Launcher { clip_id: 77 } } else { RowPlayback::Arranger };
        let host = Host::start(&song, &DeviceLatencies::new());
        let mut p = player_with(&format!("edges_cell_notes_{cell}"), &dir, &song, &DeviceLatencies::new(), None, Some(&host));
        p.run(4);
        set_loop(&mut p, 0.0, LOOP as f64 / 24_000.0);
        // 偽の楽器は、ノートの頭で +1、終わりで -0.5 の 1 サンプルを出す。
        let (mut out, mut track) = (Vec::new(), Vec::new());
        for _ in 0..4 * LAP / N {
            out.extend(p.listen(1));
            track.push((out.len(), p.project().mod_tick.publish_plane().as_ref().scalar(1)));
        }
        let edges: Vec<(usize, bool)> = out.iter().enumerate().filter(|(_, x)| x.0.abs() > 1e-3).map(|(k, x)| (k, x.0 > 0.0)).collect();
        let first = edges.first().expect("鳴る").0;
        let got: Vec<_> = edges.iter().map(|&(k, on)| (k - first, on)).collect();
        // 折返しの Off と On は同じサンプルに重なり、正に見える。
        let want: Vec<_> = if cell {
            (0..4).flat_map(|lap| [(lap * LAP, true), (lap * LAP + NOTE, false)]).collect()
        } else {
            (0..=4 * LAP / LOOP).map(|k| (k * LOOP, true)).collect()
        };
        let want: Vec<_> = want.into_iter().filter(|x| first + x.0 < out.len()).collect();
        assert_eq!(got, want, "セル: {cell}");
        if !cell {
            continue;
        }
        // 立ち上がり (300ms) の後、離すまで、ノートごとの値もトラックの値も上がりきったまま。
        let held = |at: usize| at.checked_sub(first).is_some_and(|at| (15_000..NOTE - 2 * N).contains(&(at % LAP)));
        let mut at = 0;
        for s in host.seen(9100).iter().skip_while(|s| !s.playing) {
            if held(first + at) {
                assert!(s.note_mod.is_none_or(|v| (v - 0.8).abs() < 1e-3), "ノートごと {at}: {:?}", s.note_mod);
            }
            at += s.frames as usize;
        }
        let track: Vec<_> = track.iter().filter(|x| held(x.0 - N)).collect();
        assert!(track.len() > 1_000 && track.iter().all(|x| x.1 > 0.999), "トラック {:?}", track.iter().find(|x| x.1 <= 0.999));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
