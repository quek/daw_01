//! 先読みの描き溜めが、先読みしない直列の描画と同じ音を出すことの検査。便は本番と同じ口 (`project_ctl`) で作る。

use super::slot::ScopeCapture;
use super::*;
use crate::audio_worker::AudioWorkerPool;
use crate::export::tests::latency::host::{Host, Seen};
use crate::export::tests::{bounce_temp_dir, busy_song, curve_clip, lfo, render_mix_with};
use crate::graph::DeviceLatencies;
use crate::mod_plan_publish::ModPhaseTableBuilder;
use crate::project_ctl::{handle_project_command, open_project, publish_audio_clip_schedule};
use common::model::{
    AutomationLane, AutomationTarget, LaunchSettings, ModRouting, Polarity, RowPlayback, SessionAutomationClip,
    TrackBuiltinParam,
};
use common::protocol::{AudioCommand, CellPress};
use common::worker_bridge::WorkerBridgeHandle;

mod bypass;
mod cell_laps;
mod cell_takes;
mod loop_edges;
mod loop_turns;
mod recorded_cells;

const SR: u32 = 48_000;
const N: usize = 256;
const KEY: ProjectKey = ProjectKey(1);

/// 本番と同じ便で `song` を開いたデバイス (`runners` = worker pool の runner の数、`None` = 直列)。
struct Player {
    dev: DeviceRt,
    shared: Arc<ProjectShared>,
    bridge: AudioBridgeHandle,
    scope: common::scope_bridge::ScopeBridgeHandle,
    device_scope: DeviceScopeBridgeHandle,
    /// project への command (本番の受信ループと同じ口)。
    send: Box<dyn FnMut(AudioCommand)>,
    /// decode の worker へ頼んだ仕事 (worker は居ない)。
    decodes: std::sync::mpsc::Receiver<crate::project_ctl::DecodeJob>,
    // 生かしておくだけ (落とすと RT 側の受け口が閉じる)。
    _keep: Box<dyn std::any::Any>,
}

fn player(tag: &str, dir: &std::path::Path, song: &Song, latencies: &DeviceLatencies, runners: Option<u32>) -> Player {
    player_with(tag, dir, song, latencies, runners, None)
}

/// `host` = 曲のプラグインを動かす偽の plugin host (直列だけ)。
fn player_with(
    tag: &str,
    dir: &std::path::Path,
    song: &Song,
    latencies: &DeviceLatencies,
    runners: Option<u32>,
    host: Option<&Host>,
) -> Player {
    let pid = std::process::id();
    let engine = Arc::new(EngineShared::new());
    let bridge = AudioBridgeHandle::create(&format!("daw01_test_pipe_ab_{tag}_{pid}")).unwrap();
    let (mut cmd_tx, cmd_rx) = EngineCommandSender::channel();
    let (mut project_tx, project_rx) = rtrb::RingBuffer::new(4);
    let (project_recycle_tx, project_recycle_rx) = rtrb::RingBuffer::new(4);
    let (mut device_tx, device_rx) = rtrb::RingBuffer::new(4);
    let (device_recycle_tx, device_recycle_rx) = rtrb::RingBuffer::new(4);
    let mut dev = DeviceRt::new(
        common::process_data::MAX_FRAMES,
        cmd_rx,
        Arc::clone(&engine),
        project_rx,
        project_recycle_tx,
        device_rx,
        device_recycle_tx,
    );
    dev.render_ahead = runners.is_some();
    // 見るのは音の中身: 実時間に間に合わなかった回の無音を混ぜない (進みが止まれば pool が見捨てるので、待ち続けはしない)。
    dev.wait = Some(Duration::from_secs(5));
    if let Some(n) = runners {
        let wb = WorkerBridgeHandle::create(&format!("daw01_test_pipe_wb_{tag}_{pid}")).unwrap();
        let rig = WorkerRig::new(Some(AudioWorkerPool::new(n).unwrap()), Vec::new(), n as usize, wb);
        device_tx.push(DeviceBundle { worker: Some(Arc::new(rig)), sampler: None }).ok().unwrap();
    }

    let mut projects = HashMap::new();
    assert!(open_project(KEY, &mut projects, &engine, &bridge, &mut project_tx));
    let ctl = projects.get_mut(&KEY).unwrap();
    ctl.shared.device_latencies.store(Arc::new(latencies.clone()));
    if let Some(host) = host {
        device_tx.push(DeviceBundle { worker: host.lend(&ctl.shared), sampler: None }).ok().unwrap();
    }
    ctl.shared.project_dir.store(Some(Arc::new(dir.to_path_buf())));
    let full = crate::audio_clip_renderer::compile_audio_schedule(song, None, &crate::recording_sources::RecordingSources::default(), Some(dir), SR, true);
    publish_audio_clip_schedule(&ctl.shared, 0, full, SR);
    let phase_tables = ModPhaseTableBuilder::spawn();
    let (decode_tx, decode_rx) = std::sync::mpsc::channel();
    let shared = Arc::clone(&ctl.shared);
    let mut send: Box<dyn FnMut(AudioCommand)> = Box::new(move |cmd| {
        let ctl = projects.get_mut(&KEY).unwrap();
        handle_project_command(ctl, cmd, SR, &mut cmd_tx, &decode_tx, &phase_tables);
        ctl.housekeeping(SR, &phase_tables, None);
    });
    send(AudioCommand::LoadSong { project: KEY, song: song.clone() });
    Player {
        dev,
        shared,
        bridge,
        scope: common::scope_bridge::ScopeBridgeHandle::create(&format!("daw01_test_pipe_sc_{tag}_{pid}")).unwrap(),
        device_scope: DeviceScopeBridgeHandle::create(&format!("daw01_test_pipe_ds_{tag}_{pid}")).unwrap(),
        send,
        decodes: decode_rx,
        _keep: Box::new((project_tx, project_recycle_rx, device_tx, device_recycle_rx)),
    }
}

impl Player {
    fn project(&mut self) -> &mut ProjectRt {
        &mut self.dev.projects[0]
    }

    /// `n` 回、描き溜めが追いつく間を空けて回す。
    fn run(&mut self, n: usize) {
        for _ in 0..n {
            self.callback();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// `blocks` 回まわした音。
    fn listen(&mut self, blocks: usize) -> Vec<(f32, f32)> {
        let mut out = Vec::with_capacity(blocks * N);
        for _ in 0..blocks {
            self.callback();
            out.extend(self.output());
        }
        out
    }

    /// 最後のコールバックが出した音。
    fn output(&self) -> impl Iterator<Item = (f32, f32)> {
        self.dev.master_l[..N].iter().copied().zip(self.dev.master_r[..N].iter().copied())
    }

    /// コールバック 1 回。戻り値 = 出したブロックの末尾の再生位置。
    fn callback(&mut self) -> u64 {
        let io = crate::device::input::DeviceIo::NONE;
        self.dev.process_buffer(&self.bridge, &self.scope, &self.device_scope, SR, N, io);
        self.bridge.find_project(KEY).unwrap().playhead_samples()
    }

    /// 頭から `blocks` 個ぶんの音 (L, R の順)。無音で待っている回 (位置が進まない) は飛ばす。
    fn record(&mut self, blocks: usize) -> Vec<f32> {
        for _ in 0..4 {
            self.callback();
        }
        self.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let (mut out, mut last) = (Vec::new(), 0);
        while out.len() < blocks * 2 * N {
            let at = self.next_heard(last);
            assert_eq!(at, last + N as u64, "ブロックが欠けた");
            last = at;
            out.extend_from_slice(&self.dev.master_l[..N]);
            out.extend_from_slice(&self.dev.master_r[..N]);
        }
        out
    }

    /// 再生位置が `last` から動くまで回す。戻り値 = 鳴ったブロックの末尾の再生位置。
    fn next_heard(&mut self, last: u64) -> u64 {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < until, "進まない");
            let at = self.callback();
            if at != last {
                return at;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

/// 先のブロックをどれだけ重ねて流しても、直列に 1 ブロックずつ描いた音と bit 一致する。envelope follower のある曲
/// (読む刻みを書くブロックを待ってから次を計画する) と、無い曲 (上限まで重ねる) の両方。
#[test]
fn 先読みで重ねて流しても直列と_bit_一致する() {
    let dir = bounce_temp_dir("pipeline");
    let (with_follower, latencies) = busy_song(&dir);
    let mut without = with_follower.clone();
    without.mod_sources.clear();
    // 曲末 (2 拍 = 187 ブロック) の手前まで。
    const BLOCKS: usize = 180;
    for (song, tag) in [(&with_follower, "fol"), (&without, "deep")] {
        let serial = player(&format!("{tag}_s"), &dir, song, &latencies, None).record(BLOCKS);
        assert!(serial.iter().any(|x| x.abs() > 0.1), "前提: 鳴っている");
        for runners in [2, 9] {
            let mut p = player(&format!("{tag}_{runners}"), &dir, song, &latencies, Some(runners));
            let ahead = p.record(BLOCKS);
            let diff = serial.iter().zip(&ahead).position(|(a, b)| a.to_bits() != b.to_bits());
            assert_eq!(diff.map(|i| (i / (2 * N), i % (2 * N))), None, "{tag}: runner {runners} 本 (ブロック, 位置)");
            let pipe = &p.project().pipe;
            assert!(pipe.next - pipe.play > AHEAD_MIN, "{tag}: 描き溜めている ({})", pipe.next - pipe.play);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// つまみを動かしている間は、聞こえるブロックがどれも差し替えの前に描いたものになる。その間もメーター・内蔵 device の値・
/// 変調の値は聞こえている音のもので、トラックや変調の増減・並べ替えの直後も、別の行の値にならない。
#[test]
fn 編集し続けてもメーターは聞こえている音のもの() {
    use common::model::{Device, NativeDevice, NativeKind, Track};
    let dir = bounce_temp_dir("pipeline_meters");
    let (mut song, latencies) = busy_song(&dir);
    song.mod_sources = vec![lfo(1, song.tracks[0].id, 3.0)];
    for (t, volume) in song.tracks.iter_mut().zip([0.2, 0.35, 0.5, 0.65, 0.8, 0.95, 1.1, 1.25]) {
        t.volume = volume;
    }
    let ids: Vec<u32> = song.tracks.iter().map(|t| t.id).collect();
    // 音の変わらない編集: 2 本の並べ替えと、頭に足した黙っているトラック (Comp と LFO つき。消すと元へ戻る)。
    let mut swapped = song.clone();
    swapped.tracks.swap(3, 5);
    let mut grown = song.clone();
    let comp = Device::Native(NativeDevice::new_added(NativeKind::Comp, 9100, 2));
    grown.tracks.insert(0, Track { id: 900, devices: vec![comp], ..Track::default() });
    grown.mod_sources.insert(0, lfo(2, 900, 5.0));
    let edits = [swapped, song.clone(), grown, song.clone()];

    let shown = |tag: &str, edit: bool| {
        let mut p = player(tag, &dir, &song, &latencies, Some(2));
        p.run(4);
        p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let (mut out, mut last) = (Vec::new(), 0);
        let (mut peaks, mut voices, mut natives, mut mods) = (Vec::new(), Vec::new(), Vec::new(), common::mod_plane::ModPlane::default());
        for k in 0..150 {
            if edit {
                (p.send)(AudioCommand::LoadSong { project: KEY, song: edits[k % edits.len()].clone() });
            }
            last = p.next_heard(last);
            let plane = p.project().plane.clone().expect("面");
            assert!(plane.read_tracks(&mut peaks, &mut voices) && plane.read_native_meters(&mut natives) && plane.read_mod_plane(&mut mods));
            let peak = |id: &u32| peaks.iter().find(|(t, ..)| t == id).map(|&(_, l, r)| l.max(r));
            let gr = |id: u64| natives.iter().find(|(d, _)| *d == id).map(|(_, v)| v.gr_db());
            let mut row: Vec<Option<f32>> = ids.iter().map(peak).collect();
            row.extend([gr(9001), gr(9002), mods.ids().contains(&1).then(|| mods.scalar(1))]);
            out.push(row);
        }
        out
    };
    let (still, edited) = (shown("meters_still", false), shown("meters_edit", true));
    assert!(still[149].iter().flatten().filter(|v| v.abs() > 0.01).count() > 8, "前提: 値が出ている {:?}", still[149]);
    for (k, (want, got)) in still.iter().zip(&edited).enumerate() {
        for (i, (w, g)) in want.iter().zip(got).enumerate() {
            let near = matches!((w, g), (Some(w), Some(g)) if (w - g).abs() < 1e-3);
            assert!(near, "{k} 個目のブロックの {i} 番の値: {g:?} (編集しなければ {w:?})");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// r.md #129 §11.2: 可視化の音は聞こえるときに出し、見出しは変わった slot だけ書き換える。
#[test]
fn 可視化の音は溜めてから見出しと一緒に出る() {
    let scope = DeviceScopeBridgeHandle::create(&format!("daw01_test_pipe_capture_{}", std::process::id())).unwrap();
    let mut headers = [(ProjectKey::NONE, 0); MAX_DEVICE_SCOPES];
    let mut watch = [0u64; MAX_DEVICE_SCOPES];
    watch[2] = 77;
    let capture = ScopeCapture::new();
    let mut reader = common::device_scope_bridge::DeviceScopeReader::default();
    let mut frames = Vec::new();
    capture.flush(&mut DeviceScopeCtx { bridge: &scope, headers: &mut headers }, KEY, &watch);
    assert_eq!(reader.read(&scope, 2, &mut frames).map(|(p, d, _)| (p, d)), Some((KEY, 77)));
    for n in [4usize, 3] {
        capture.clear();
        capture.write_block(2, &vec![0.25; n], &vec![0.25; n]);
        assert_eq!(reader.read(&scope, 2, &mut frames).map(|(_, _, o)| o.frames), Some(0), "まだ聞こえていない");
        capture.flush(&mut DeviceScopeCtx { bridge: &scope, headers: &mut headers }, KEY, &watch);
        assert_eq!(reader.read(&scope, 2, &mut frames).map(|(_, _, o)| o.frames), Some(n));
    }
}

/// 捨てたブロックがまだ列に残っている間の 2 度目の巻き戻しは、その間に決まった位置 (seek 先) を戻さない。
#[test]
fn 続けて巻き戻しても飛び先は消えない() {
    let dir = bounce_temp_dir("pipeline_seek");
    let (song, latencies) = busy_song(&dir);
    let mut p = player("seek2", &dir, &song, &latencies, Some(2));
    p.record(20);
    p.project().rewind(true);
    p.shared.playhead.store(4_096, Ordering::Release);
    p.project().rewind(true);
    assert_eq!(p.shared.playhead.load(Ordering::Acquire), 4_096);
    let _ = std::fs::remove_dir_all(&dir);
}

/// count-in の間に離した鍵の Off は、手を流す最初のブロックまで残る。
#[test]
fn count_in_の間に離した鍵の_off_は消えない() {
    let dir = bounce_temp_dir("pipeline_countin");
    let (song, latencies) = busy_song(&dir);
    let mut p = player("countin", &dir, &song, &latencies, Some(2));
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    p.shared.pending_count_in.store(48_000, Ordering::Release);
    p.run(20);
    assert!(p.project().count_in.left > 0, "前提: count-in の途中");
    let off = NoteTransition::Off { note_id: PREVIEW_NOTE_ID, key: 60 };
    p.project().push_preview(1, off);
    p.run(4);
    assert!(p.project().pipe.previews_next.iter().any(|&(t, ev)| t == 1 && matches!(ev, NoteTransition::Off { .. })));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 最初のトラックの音量を揺らす LFO の深さ (変調 1) を、`length_beats` 拍のセルの `points` が動かす曲。
fn song_with_depth_cell(dir: &std::path::Path, length_beats: f64, points: &[(f64, f64)]) -> (Song, crate::graph::DeviceLatencies) {
    let (mut song, latencies) = busy_song(dir);
    song.mod_sources.push(lfo(2, song.tracks[0].id, 2.0));
    song.tracks[0].mod_routings.push(ModRouting {
        id: 1,
        source_id: 2,
        target: AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
        depth: 0.0,
        polarity: Polarity::Unipolar,
        enabled: true,
    });
    let clip = curve_clip(&mut song, 1, length_beats, points);
    let mut lane = AutomationLane::new(AutomationTarget::ModRoutingDepth { routing_id: 1 }, 0.0);
    lane.put_session_clip(SessionAutomationClip { scene_id: song.push_scene(), clip, launch: LaunchSettings::default() });
    song.push_lane(song.tracks[0].id, lane);
    song.enforce_edit_invariants();
    (song, latencies)
}

/// 止まっている間に撃ったセルの変調のレーンは、鳴り始めの最初のブロックから効く。止まっている間も刻みは評価されていて、
/// それを使い回すと、最初のブロックだけ撃つ前の値で鳴る。
#[test]
fn 止まっている間に撃ったセルの変調は鳴り始めから効く() {
    let dir = bounce_temp_dir("pipeline_mod_cell");
    let (song, latencies) = song_with_depth_cell(&dir, 4.0, &[(0.0, -1.0)]);
    let mut launched = song.clone();
    launched.tracks[0].automation_lanes[0].launcher = RowPlayback::Launcher { clip_id: 1 };
    let mut arranged = song.clone();
    let lane = &mut arranged.tracks[0].automation_lanes[0];
    lane.clips.push(lane.session_clips[0].clip.clone());

    const BLOCKS: usize = 8;
    let want = player("mod_arr", &dir, &arranged, &latencies, None).record(BLOCKS);
    let mut p = player("mod_cell", &dir, &song, &latencies, None);
    p.run(4);
    (p.send)(AudioCommand::LoadSong { project: KEY, song: launched });
    let got = p.record(BLOCKS);
    let without = player("mod_none", &dir, &song, &latencies, None).record(BLOCKS);
    assert_ne!(want, without, "前提: 深さのレーンが音に効いている");
    let diff = want.iter().zip(&got).position(|(a, b)| a.to_bits() != b.to_bits());
    assert_eq!(diff.map(|i| (i / (2 * N), i % (2 * N))), None, "(ブロック, 位置)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 描き溜めを捨てて戻しても、位置を飛ばしても、セルのレーンが動かす変調は通して鳴らしたときと同じに進む (セルの時計は続くので、
/// ランチャーの行と変調の刻みが同じ位置へ戻らないとずれる)。
#[test]
fn 巻き戻しても飛んでもセルの変調は途切れない() {
    let dir = bounce_temp_dir("pipeline_mod_jump");
    let (mut song, latencies) = song_with_depth_cell(&dir, 2.0, &[(0.0, -1.0), (2.0, 1.0)]);
    song.tracks[0].automation_lanes[0].launcher = RowPlayback::Launcher { clip_id: 1 };
    type Act = fn(&mut Player);
    // 40 個鳴らして `act` をし、もう 80 個鳴らす間の、鳴ったブロックの頭の深さ。
    let depths = |tag: &str, act: Act| {
        let mut p = player(tag, &dir, &song, &latencies, Some(2));
        p.run(4);
        p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let (mut out, mut last) = (Vec::new(), 0);
        while out.len() < 120 {
            if out.len() == 40 {
                act(&mut p);
            }
            last = p.next_heard(last);
            let project = p.project();
            let heard = (0..project.pipe.play).rev().find(|&q| !project.pipe.slot(q).is_cancelled()).expect("鳴ったブロック");
            let block = &project.pipe.slots[slot_index(heard)].mods;
            out.push(block.shown().depth(1).expect("深さ"));
        }
        out
    };
    let through = depths("jump_none", |_| {});
    assert!(through[119] - through[0] > 1.0, "前提: 深さが動いている");
    let jumps: [(&str, Act); 2] = [
        ("jump_rewind", |p| p.project().rewind(true)),
        ("jump_seek", |p| p.shared.pending_seek.store(100 * N as u64, Ordering::Release)),
    ];
    for (tag, act) in jumps {
        for (k, (want, got)) in through.iter().zip(depths(tag, act)).enumerate() {
            // 張り直した直後の刻みは 1 刻みぶん先を引く。1 ブロック (4 刻み) ずれたら落ちる。
            assert!((want - got).abs() < 0.005, "{tag}: {k} 個目のブロックの深さ {got} (通すと {want})");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// ループの折返しまで描き溜めた所で止めたら、折返しは無かったことになる (位置もランチャーの時計も)。
#[test]
fn 描き溜めた折返しは止めたら無かったことになる() {
    let dir = bounce_temp_dir("pipeline_wrap");
    let (song, latencies) = busy_song(&dir);
    let mut p = player("wrap", &dir, &song, &latencies, Some(4));
    p.run(4);
    p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 0.0, end_beat: 1.0 };
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    let until = Instant::now() + Duration::from_secs(5);
    while p.project().launcher.jump_mark() == 0.0 {
        assert!(Instant::now() < until, "折り返さない");
        p.run(1);
    }
    let heard = p.bridge.find_project(KEY).unwrap().playhead_samples();
    assert!(heard > p.shared.playhead.load(Ordering::Acquire), "前提: 折返しはまだ聞こえていない");
    p.shared.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
    p.run(8);
    assert_eq!(p.project().launcher.jump_mark(), 0.0);
    assert_eq!(p.shared.playhead.load(Ordering::Acquire), heard + N as u64);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 曲末 (2 拍) より後ろや直前から再生しても、鳴り出すのを待っているセルがあれば、量子化の境目 (4 拍) まで止まらない。
/// 待っているセルが無くなれば今までどおり曲末で止まる。
#[test]
fn 鳴り出すのを待つセルがある間は曲末で止まらない() {
    use common::model::{Clip, FollowAction, FollowActionKind, SessionClip};
    const BLOCKS_PER_BEAT: u64 = 24_000 / N as u64;
    let dir = bounce_temp_dir("pipeline_waiting_cell");
    let (mut song, latencies) = busy_song(&dir);
    assert_eq!((song.bpm, song.time_sig), (120.0, (4, 4)), "前提");
    let scene_id = song.push_scene();
    let clip = Clip { id: 7, start_beat: 0.0, length_beats: 1.0, ..song.tracks[0].clips[0].clone() };
    song.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
    let with = |row: RowPlayback, looping: bool| {
        let mut s = song.clone();
        s.tracks[0].session_clips[0].launch.looping = looping;
        s.tracks[0].launcher = row;
        s
    };
    let cell = RowPlayback::Launcher { clip_id: 7 };
    // 0.5 拍のワンショットが 4 拍から鳴り、1 拍後にフォローで鳴り直す (その間、鳴っている行は無い)。
    let mut follow = with(cell, false);
    let launch = &mut follow.tracks[0].session_clips[0];
    launch.clip.length_beats = 0.5;
    launch.launch.follow = FollowAction { enabled: true, a: FollowActionKind::PlayAgain, multiplier: 2, ..FollowAction::default() };
    // 行き先の列が消えているフォローは、待たずに止まる。
    let mut nowhere = follow.clone();
    nowhere.tracks[0].session_clips[0].launch.follow.a = FollowActionKind::Jump { scene_id: 99 };
    // (曲, 始める拍, 止まる拍。None = 止まらない)
    let cases = [
        ("曲末の後ろから", with(cell, true), 2.5, None),
        ("曲末の手前から", with(cell, true), 1.5, None),
        ("ワンショット", with(cell, false), 2.5, Some(5)),
        ("フォローで鳴り直す", follow, 2.5, None),
        ("行き先の無いフォロー", nowhere, 2.5, Some(4)),
        ("止めた行だけ", with(RowPlayback::LauncherStopped, true), 2.5, Some(2)),
        ("アレンジだけ", with(RowPlayback::Arranger, true), 2.5, Some(2)),
        ("アレンジだけ、手前から", with(RowPlayback::Arranger, true), 1.5, Some(2)),
        ("曲の中から、ワンショット", with(cell, false), 1.5, Some(5)),
    ];
    for (k, (what, song, from, stops)) in cases.iter().enumerate() {
        for runners in [None, Some(2)] {
            let mut p = player(&format!("waiting_{k}_{}", runners.is_some()), &dir, song, &latencies, runners);
            p.run(4);
            p.shared.pending_seek.store((from * 24_000.0) as u64, Ordering::Release);
            p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
            let (mut stopped, mut past_end, mut peak) = (None, false, 0.0_f32);
            for _ in 0..4 * BLOCKS_PER_BEAT {
                p.callback();
                if runners.is_some() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let at = p.bridge.find_project(KEY).unwrap();
                if stopped.is_none() && p.shared.playback.load(Ordering::Acquire) == PlaybackCommand::Stop as u8 {
                    stopped = Some((at.playhead_beat() + 1e-6) as u64);
                }
                past_end |= at.take_stopped_past_end();
                if at.playhead_beat() > 4.1 {
                    peak = peak.max(common::meter::compute_block_peak(&p.dev.master_l[..N]));
                }
            }
            assert_eq!(stopped, *stops, "{what} (runner {runners:?}): 止まった拍");
            if *stops == Some(2) && *from > 2.0 {
                let at = p.bridge.find_project(KEY).unwrap().playhead_samples();
                assert_eq!(at, (from * 24_000.0) as u64, "{what} (runner {runners:?}): 走り出さずに止まったら動かない");
            }
            assert_eq!(past_end, *from > 2.0 && stops.is_some(), "{what} (runner {runners:?}): 曲末以降で止まった知らせ");
            assert_eq!(peak > 0.05, song.tracks[0].launcher == cell, "{what} (runner {runners:?}): セルの音 {peak}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 「走り出した位置が曲末以降だったか」は、再生中のテンポの編集でも、テンポに変調が掛かって表と実際の拍がずれる曲でも変わらない。
#[test]
fn 曲末以降から走り出したかはテンポが動いても変わらない() {
    use common::model::{AutomationTarget, Clip, ModRouting, ModSource, ModSourceKind, Polarity, SessionClip, StepsConfig};
    let dir = bounce_temp_dir("pipeline_past_end_tempo");
    let (song, latencies) = busy_song(&dir);
    // 止まるまで回す。戻り値 = 曲末以降で止まったという知らせが出たか。
    let until_stop = |p: &mut Player, at: &mut dyn FnMut(&mut Player)| {
        for k in 0..2_000 {
            at(p);
            p.callback();
            if k > 0 && p.shared.playback.load(Ordering::Acquire) == PlaybackCommand::Stop as u8 {
                p.run(4);
                return p.bridge.find_project(KEY).unwrap().take_stopped_past_end();
            }
        }
        panic!("止まらない");
    };

    // 曲の中から走り、曲末 (2 拍) の後ろの 4 拍からワンショットが鳴る。その間 (3 拍) にテンポを変える。
    let mut shot = song.clone();
    let scene_id = shot.push_scene();
    let clip = Clip { id: 7, start_beat: 0.0, length_beats: 1.0, ..shot.tracks[0].clips[0].clone() };
    shot.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings { looping: false, ..LaunchSettings::default() } });
    shot.tracks[0].launcher = RowPlayback::Launcher { clip_id: 7 };
    let mut p = player("past_end_edit", &dir, &shot, &latencies, None);
    p.run(4);
    p.shared.pending_seek.store(36_000, Ordering::Release); // 1.5 拍
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    let edited = Song { bpm: 100.0, ..shot };
    let sent = std::cell::Cell::new(false);
    let mut edit = |p: &mut Player| {
        if !sent.get() && p.bridge.find_project(KEY).unwrap().playhead_beat() > 3.0 {
            (p.send)(AudioCommand::LoadSong { project: KEY, song: edited.clone() });
            sent.set(true);
        }
    };
    assert!(!until_stop(&mut p, &mut edit), "曲の中から走り出した");
    assert!(sent.get() && p.bridge.find_project(KEY).unwrap().playhead_beat() > 4.9, "前提: 編集した後にワンショットが鳴り終えた");

    // 変調で速くなる曲を最後まで鳴らし、止まった所から続ける。
    let mut fast = song;
    let steps = StepsConfig { values: vec![1.0], ..StepsConfig::default() };
    fast.mod_sources.push(ModSource { id: 90, owner_track_id: common::model::MASTER_TRACK_ID, color: [1.0; 3], kind: ModSourceKind::Steps(steps), enabled: true });
    let target = AutomationTarget::SongTempo;
    fast.song_mod_routings.push(ModRouting { id: 91, target, source_id: 90, depth: 0.1, polarity: Polarity::Unipolar, enabled: true });
    let mut p = player("past_end_fast", &dir, &fast, &latencies, None);
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    assert!(!until_stop(&mut p, &mut |_| {}), "頭から走り出した");
    let stopped = p.bridge.find_project(KEY).unwrap().playhead_samples();
    assert!(stopped < 47_000, "前提: 表の曲末 (48000) より手前で止まる: {stopped}");
    p.shared.playback.store(PlaybackCommand::PlayContinue as u8, Ordering::Release);
    assert!(until_stop(&mut p, &mut |_| {}), "曲末から走り出した");
    assert_eq!(p.bridge.find_project(KEY).unwrap().playhead_samples(), stopped, "走り出さずに止まったら動かない");
    let _ = std::fs::remove_dir_all(&dir);
}

/// ブロック `k` の前にすること。
type Act = fn(&mut Player, &Song, usize);

/// 曲の位置が動くことのいろいろ (トラック 3 の行を操作する)。
fn transport_acts() -> [(&'static str, Act); 7] {
    fn play(p: &mut Player, cmd: PlaybackCommand) {
        p.shared.playback.store(cmd as u8, Ordering::Release);
    }
    fn cell(p: &mut Player, lane_id: u32, pressed: bool) {
        let press = if pressed { CellPress::Fire } else { CellPress::Release };
        (p.send)(AudioCommand::LaunchCell { project: KEY, track_id: 3, lane_id, clip_id: 2, press, immediate: true });
    }
    [
        ("通し", |_, _, _| {}),
        ("ループ", |p, _, _| {
            p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 0.1, end_beat: 0.77 };
        }),
        ("seek", |p, _, k| {
            if k % 37 == 20 {
                p.shared.pending_seek.store(1_000 + 131 * k as u64, Ordering::Release);
            }
        }),
        ("セル", |p, _, k| match k {
            30 => cell(p, 1, true),
            45 => cell(p, 2, true),
            70 => (p.send)(AudioCommand::StopRow { project: KEY, track_id: 3, lane_id: 1, immediate: true }),
            90 => cell(p, 1, true),
            // 鳴っているクリップと同時に止まる。
            120 => (p.send)(AudioCommand::StopAllRows { project: KEY, immediate: true }),
            _ => {}
        }),
        ("編集", |p, song, k| {
            // 頭に黙っているトラックを足したり消したりする (計画は毎回組み直され、行の番号もずれる)。
            let mut song = song.clone();
            if k % 2 == 0 {
                song.tracks.insert(0, common::model::Track { id: 900, ..Default::default() });
            }
            (p.send)(AudioCommand::LoadSong { project: KEY, song });
        }),
        ("テンポ", |p, song, k| {
            if k % 50 == 25 {
                (p.send)(AudioCommand::LoadSong { project: KEY, song: Song { bpm: 90.0 + k as f32, ..song.clone() } });
            }
        }),
        ("停止", |p, _, k| match k {
            // 遅れて届く分が残っているうちに再開する。
            50 => play(p, PlaybackCommand::Stop),
            51 => play(p, PlaybackCommand::Play),
            // 止めている間に頭出しして再開する。
            90 => play(p, PlaybackCommand::Stop),
            100 => p.shared.pending_seek.store(20_000, Ordering::Release),
            110 => play(p, PlaybackCommand::Play),
            _ => {}
        }),
    ]
}

/// 鳴るトラックと、遅れを申告するプラグイン (9004) だけの黙ったトラックが、`group` (3) に入る曲 (`group` に届く音は遅延線
/// だけで遅れる)。
fn late_group(dir: &std::path::Path, group: common::model::Track) -> Song {
    use common::model::{Device, Track};
    let (mut song, _) = busy_song(dir);
    let late = common::model::plugins(&song.tracks[1].devices).next().expect("遅れる plugin").clone();
    let sound = Track { id: 1, clips: song.tracks[0].clips.clone(), parent_group_id: Some(3), ..Track::default() };
    let silent = Track { id: 2, devices: vec![Device::Plugin(late)], parent_group_id: Some(3), ..Track::default() };
    song.tracks = vec![sound, silent, group];
    song
}

/// device 9004 が `latency` 遅れる `song` を、`act` をしながら `blocks` 個ぶん直列に再生した音。
fn heard_through(tag: &str, dir: &std::path::Path, song: &Song, latency: u32, blocks: usize, act: Act) -> Vec<(f32, f32)> {
    let latencies = [(9004, latency)].into_iter().collect();
    play_through(&mut player(tag, dir, song, &latencies, None), song, blocks, act)
}

/// 止まっている所から再生し、`act` をしながら `blocks` 個ぶん回した音。
fn play_through(p: &mut Player, song: &Song, blocks: usize, act: Act) -> Vec<(f32, f32)> {
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    let (mut out, mut last) = (Vec::new(), 0);
    for k in 0..blocks {
        act(p, song, k);
        if p.dev.render_ahead {
            // 描き溜めが追いつくまでの無音は数えない (何回あるかは走るたびに違う)。
            let at = p.next_heard(last);
            assert_eq!(at, last + N as u64, "ブロックが欠けた");
            last = at;
            out.extend(p.output());
        } else {
            out.extend(p.listen(1));
        }
    }
    out
}

/// 遅れのある所で動くつまみ (音量・Pan・送り。レーンのカーブとセル、深さの動く変調) は、曲の位置がどう飛んでも、計画が何度
/// 差し替わっても、そこを流れる音と一緒に遅れるだけで、遅れの無い同じ曲と bit 一致する。
#[test]
fn 遅れのある所のつまみは何が起きても音と一緒に遅れる() {
    use common::model::{Send, SendMode, Track};
    const LATENCY: usize = 700;
    const BLOCKS: usize = 200;
    let dir = bounce_temp_dir("pipeline_late");
    let send = Send { id: 1, dest_track_id: 4, gain: 0.5, mode: SendMode::PostFader, enabled: true };
    let mut song = late_group(&dir, Track { id: 3, sends: vec![send], ..Track::default() });
    song.tracks.push(Track { id: 4, ..Track::default() });
    song.mod_sources = vec![lfo(1, 3, 5.0), lfo(2, 3, 2.0)];
    song.tracks[2].mod_routings = [(1, TrackBuiltinParam::Volume, 0.3), (2, TrackBuiltinParam::Pan, 0.5)]
        .map(|(id, param, depth)| (id, 1, AutomationTarget::TrackBuiltin(param), depth))
        .into_iter()
        .chain([(3, 2, AutomationTarget::ModRoutingDepth { routing_id: 1 }, 0.4)])
        .map(|(id, source_id, target, depth)| ModRouting { id, source_id, target, depth, polarity: Polarity::Bipolar, enabled: true })
        .collect();
    let scene_id = song.push_scene();
    for (id, param) in [(1, TrackBuiltinParam::Volume), (2, TrackBuiltinParam::SendGain { send_id: 1, legacy_send_idx: None })] {
        let mut lane = AutomationLane { id, ..AutomationLane::new(AutomationTarget::TrackBuiltin(param), 0.9) };
        lane.clips.push(curve_clip(&mut song, 1, 1.5, &[(0.0, 0.2), (0.6, 0.8), (1.5, 0.1)]));
        let clip = curve_clip(&mut song, 2, 0.4, &[(0.0, 1.0), (0.4, 0.0)]);
        lane.put_session_clip(SessionAutomationClip { scene_id, clip, launch: LaunchSettings::default() });
        song.tracks[2].automation_lanes.push(lane);
    }
    song.enforce_edit_invariants();

    let heard = |tag: &str, latency: u32, act: Act| heard_through(tag, &dir, &song, latency, BLOCKS, act);
    let acts = transport_acts();
    let through = heard("late_ref", 0, acts[0].1);
    // worker と先読みがあっても同じ (次のブロックを重ねて流す)。
    let latencies = [(9004, LATENCY as u32)].into_iter().collect();
    let pooled = player("late_pool", &dir, &song, &latencies, Some(2)).record(180); // 曲末の手前まで
    let pooled: Vec<_> = pooled.chunks(2 * N).flat_map(|b| (0..N).map(|i| (b[i], b[N + i]))).collect();
    let differs = through.iter().zip(&pooled[LATENCY..]).skip(4 * N).position(|(a, b)| a != b);
    assert_eq!(differs, None, "worker あり");
    let written = render_mix_with(&EngineShared::new(), &[(9004, LATENCY as u32)].into_iter().collect(), &song, 0.0, 1.9);
    // 再生だけは、始めに音を立ち上げる。
    let differs = through.iter().zip(written.l.iter().zip(&written.r)).skip(4 * N).position(|(a, (&l, &r))| *a != (l, r));
    assert_eq!(differs, None, "書き出し (遅れの分は切り落とされる)");
    for (i, (what, act)) in acts.into_iter().enumerate() {
        let want = heard(&format!("late_{i}a"), 0, act);
        // 黙っているトラックを足し引きしても、LFO の位相もレーンの線も続く。他は「前提」。
        assert_eq!(want == through, matches!(what, "通し" | "編集"), "{what} で音が変わるのは、曲の位置かテンポが動いたときだけ");
        let got = heard(&format!("late_{i}b"), LATENCY as u32, act);
        assert!(want.iter().any(|(l, _)| l.abs() > 0.05), "前提: 鳴っている");
        let diff = want.iter().zip(&got[LATENCY..]).position(|(a, b)| a != b);
        assert_eq!(diff.map(|i| (i / N, i % N, want[i], got[LATENCY + i])), None, "{what}: (ブロック, 位置, 正しい音, 出た音)");
    }
    // 音量のレーンを録る: 手を動かした所だけ、待たずに (= 遅れのぶん前の音から) 効く。録り終えた後は、録ったとおりに届く。
    let (start, turn, end) = (60, 80, 110);
    let record: Act = |p, song, k| {
        let mut lanes = |lanes| (p.send)(AudioCommand::SetRecordingLanes { project: KEY, lanes });
        match k {
            60 => lanes(vec![(3, AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume))]),
            110 => lanes(Vec::new()),
            _ => {}
        }
        if k == 80 {
            let mut song = song.clone();
            song.tracks[2].volume = 0.25;
            (p.send)(AudioCommand::LoadSong { project: KEY, song });
        }
    };
    let (want, got) = (heard("late_ra", 0, record), heard("late_rb", LATENCY as u32, record));
    assert_ne!(want[end * N - LATENCY..end * N], through[end * N - LATENCY..end * N], "前提: 録音で音が変わっている");
    let differs: Vec<usize> = (0..got.len() - LATENCY).filter(|&i| want[i] != got[LATENCY + i]).collect();
    let by_hand = |i: &usize| [start, turn].iter().any(|k| (k * N - LATENCY..k * N).contains(i));
    assert!(differs.iter().any(|i| *i < start * N) && differs.iter().any(|i| *i > start * N), "つまみはすぐ効く");
    assert_eq!(differs.iter().find(|i| !by_hand(i)), None, "録音で、手を動かした所のほかが違う");
    let _ = std::fs::remove_dir_all(&dir);
}

/// ノート起点の変調は、再生 (直列でも、先読みと worker があっても) と書き出しで同じ音になる。ブロックの長さは両者で違う。
#[test]
fn ノートで動くつまみは再生と書き出しで一致する() {
    use common::model::{AdsrConfig, Clip, ClipContent, MidiContent, ModSource, ModSourceKind, Note, Track};
    let dir = bounce_temp_dir("pipeline_note_mod");
    let (mut song, _) = busy_song(&dir);
    let mut midi = MidiContent::default();
    for k in 0..30 {
        let id = midi.alloc_note_id();
        let (start_beat, probability) = (0.1 * f64::from(k) + 0.0003, common::model::FULL_NOTE_PROBABILITY);
        midi.notes.push(Note { id, start_beat, duration_beats: 0.08, pitch: 60, velocity: 100, muted: false, probability, feel: Default::default() });
    }
    let sound = Track { id: 1, clips: song.tracks[0].clips.clone(), ..Track::default() };
    song.tracks = vec![sound, Track { id: 2, ..Track::default() }];
    let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
    song.place_clip(2, Clip { length_beats: 4.0, content_id, ..Clip::default() });
    let adsr = AdsrConfig { attack_ms: 200.0, decay_ms: 10.0, sustain: 1.0, release_ms: 10.0 };
    song.mod_sources = vec![ModSource { id: 1, owner_track_id: 2, color: [0.0; 3], kind: ModSourceKind::Adsr(adsr), enabled: true }];
    let still = song.clone();
    let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan);
    song.tracks[0].mod_routings = vec![ModRouting { id: 1, target, source_id: 1, depth: 0.8, polarity: Polarity::Unipolar, enabled: true }];
    song.enforce_edit_invariants();

    let none = crate::graph::DeviceLatencies::new();
    let written = render_mix_with(&EngineShared::new(), &none, &song, 0.0, 1.9);
    assert_ne!(written.l, render_mix_with(&EngineShared::new(), &none, &still, 0.0, 1.9).l, "前提: 変調が音を変えている");
    for (tag, runners) in [("note_serial", None), ("note_pool", Some(2))] {
        let heard = player(tag, &dir, &song, &none, runners).record(180);
        let heard = heard.chunks(2 * N).flat_map(|b| (0..N).map(|i| (b[i], b[N + i])));
        // 再生だけは、始めに音を立ち上げる。
        let differs = heard.zip(written.l.iter().zip(&written.r)).skip(4 * N).position(|((l, r), (wl, wr))| (l - wl).abs().max((r - wr).abs()) > 1e-6);
        assert_eq!(differs, None, "{tag}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 遅れのある所の、曲の位置で動く内蔵 device (Auto Filter の LFO、拍で決まる Delay の長さ) は、届く音の位置で動く:
/// 遅れの無い同じ曲の音が、遅れのぶん後に出るだけになる。
#[test]
fn 遅れのある所の_lfo_は音の位置で動く() {
    use common::model::{AutoFilterSettings, DelayDiv, DelaySettings, Device, LfoDiv, LfoTimeMode, NativeDevice, NativeParams, Track};
    // 係数を作り直す刻み (`native_dsp::CONTROL`) の倍数。端数は、刻みの中の位置がずれるぶんだけ音が変わる。
    const LATENCY: usize = 704;
    const BLOCKS: usize = 200;
    // 止まっている間の LFO は自分で進むので、鳴り始めの係数の滑りと、それが残響に残る間は違う。
    const SETTLED: usize = 40 * N;
    let dir = bounce_temp_dir("pipeline_lfo");
    let filter = |lfo_mode| AutoFilterSettings {
        freq_hz: 900.0,
        lfo_amt_pct: 60.0,
        lfo_mode,
        lfo_hz: 3.0,
        lfo_div: LfoDiv::D8,
        ..AutoFilterSettings::default()
    };
    let devices = [
        NativeParams::AutoFilter(filter(LfoTimeMode::Synced)),
        NativeParams::AutoFilter(filter(LfoTimeMode::Rate)),
        NativeParams::Delay(DelaySettings { sync: true, div_l: DelayDiv::D16, div_r: DelayDiv::D16, feedback_pct: 0.0, ..DelaySettings::default() }),
    ];
    let devices = (50..).zip(devices).map(|(id, params)| Device::Native(NativeDevice { params, ..NativeDevice::new_added(params.kind(), id, 2) })).collect();
    let mut song = late_group(&dir, Track { id: 3, devices, ..Track::default() });
    song.enforce_edit_invariants();

    let mut through = Vec::new();
    for (i, (what, act)) in transport_acts().into_iter().enumerate() {
        let want = heard_through(&format!("lfo_{i}a"), &dir, &song, 0, BLOCKS, act);
        let got = heard_through(&format!("lfo_{i}b"), &dir, &song, LATENCY as u32, BLOCKS, act);
        assert!(want.iter().any(|(l, _)| l.abs() > 0.05), "前提: 鳴っている");
        let differs = want.iter().zip(&got[LATENCY..]).map(|(a, b)| (a.0 - b.0).abs().max((a.1 - b.1).abs())).enumerate().skip(SETTLED);
        let worst = differs.max_by(|a, b| a.1.total_cmp(&b.1)).expect("音");
        assert!(worst.1 < 1e-4, "{what}: {:?} (ブロック {})", worst, worst.0 / N);
        if i == 0 {
            through = want;
        }
    }
    let written = render_mix_with(&EngineShared::new(), &[(9004, LATENCY as u32)].into_iter().collect(), &song, 0.0, 1.9);
    let worst = through.iter().zip(written.l.iter().zip(&written.r)).skip(SETTLED).map(|(a, (l, r))| (a.0 - l).abs().max((a.1 - r).abs()));
    assert!(worst.fold(0.0, f32::max) < 1e-4, "書き出し");
    let _ = std::fs::remove_dir_all(&dir);
}

/// [`fx_after_a_late_track`] の、遅れて音が届くプラグイン。
const FX: u64 = 9100;

/// [`late_group`] のグループがプラグイン [`FX`] を持つ曲。
fn fx_after_a_late_track(dir: &std::path::Path) -> Song {
    use common::model::{Device, PluginInstance, Track};
    use common::port_config::PortConfig;
    let ports = PortConfig { has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
    let fx = PluginInstance { id: FX, ..PluginInstance::with_ports("fx".into(), common::plugin_format::PluginFormat::Clap, ports) };
    let mut song = late_group(dir, Track { id: 3, devices: vec![Device::Plugin(fx)], ..Track::default() });
    song.enforce_edit_invariants();
    song
}

/// 時刻 `at` (frames) に描いていたブロックが受け取ったものを、位置をその時刻まで進めて返す。`from` = そのブロックの頭の時刻。
fn seen_at(seen: &[Seen], at: usize) -> (usize, Seen) {
    let mut from = 0;
    for s in seen {
        if at < from + s.frames as usize {
            let passed = if s.playing { at - from } else { 0 };
            let beats = passed as f64 * f64::from(s.bpm) / (60.0 * f64::from(SR));
            return (from, Seen { beat: s.beat + beats, sample: s.sample + passed as i64, ..*s });
        }
        from += s.frames as usize;
    }
    panic!("時刻 {at} は最後のブロックより後");
}

/// テンポが動く間も、プラグインに渡す時刻は、処理した長さだけ進む (拍をいまのテンポで割り戻すと、前後に跳ぶ)。
#[test]
fn テンポが動いてもプラグインに渡す時刻は処理した長さだけ進む() {
    let dir = bounce_temp_dir("pipeline_plugin_time");
    let mut song = fx_after_a_late_track(&dir);
    let mut lane = AutomationLane::new(AutomationTarget::SongTempo, 120.0);
    lane.id = 1;
    lane.clips.push(curve_clip(&mut song, 1, 8.0, &[(0.0, 120.0), (0.5, 60.0), (4.0, 200.0)]));
    song.song_lanes.push(lane);
    song.enforce_edit_invariants();
    let host = Host::start(&song, &DeviceLatencies::new());
    let mut p = player_with("plugin_time", &dir, &song, &DeviceLatencies::new(), None, Some(&host));
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    p.run(200);
    let seen: Vec<_> = host.seen(FX).into_iter().filter(|s| s.playing).collect();
    let tempos: std::collections::HashSet<u32> = seen.iter().map(|s| s.bpm.to_bits()).collect();
    assert!(seen.len() > 100 && tempos.len() > 50, "前提: テンポが動いている");
    for pair in seen.windows(2) {
        assert_eq!(pair[1].sample - pair[0].sample, i64::from(pair[0].frames), "{pair:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 遅れのある所のプラグインへは、届く音の位置が渡る: 遅れの無い同じ曲で受け取るものが、遅れのぶん後に来る。
/// まだ止まっている所では、始まりへ向かって走っている位置になる。
#[test]
fn 遅れのある所のプラグインには音の位置が渡る() {
    use common::model::{Clip, SessionClip};
    const BLOCKS: usize = 200;
    const LATE: usize = 3;
    let dir = bounce_temp_dir("pipeline_transport");
    let song = fx_after_a_late_track(&dir);
    // グループの行がセルを鳴らしている曲 (再生を始めた拍が、セルの頭になる)。
    let mut on_a_cell = song.clone();
    let scene_id = on_a_cell.push_scene();
    let clip = Clip { id: 7, length_beats: 0.5, ..Clip::default() };
    on_a_cell.tracks[2].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
    on_a_cell.tracks[2].launcher = RowPlayback::Launcher { clip_id: 7 };

    let heard = |tag: &str, song: &Song, latency: usize, act: Act| {
        let latencies = [(9004, latency as u32)].into();
        let host = Host::start(song, &latencies);
        let mut p = player_with(tag, &dir, song, &latencies, None, Some(&host));
        play_through(&mut p, song, BLOCKS, act);
        host.seen(FX)
    };
    let acts = transport_acts().map(|(what, act)| (what, &song, act)).into_iter();
    let acts = acts.chain(transport_acts().into_iter().filter(|a| a.0 == "停止").map(|(_, act)| ("セルの行を停止", &on_a_cell, act)));
    for (i, (what, song, act)) in acts.enumerate() {
        let now = heard(&format!("pos_{i}a"), song, 0, act);
        let late = heard(&format!("pos_{i}b"), song, LATE * N, act);
        assert_eq!(now.iter().any(|s| s.cell == 7), std::ptr::eq(song, &on_a_cell), "前提: {what}");
        assert!(now.len() > BLOCKS && now.len() == late.len(), "前提: 毎ブロック呼ばれる ({} / {})", now.len(), late.len());
        assert!(now.iter().any(|s| s.playing), "前提: 再生している");
        let mut time = 0;
        for (k, late) in late.iter().enumerate() {
            let start = time;
            time += late.frames as usize;
            let Some(at) = start.checked_sub(LATE * N) else { continue };
            let (_, heard) = seen_at(&now, at);
            // 止まっている所から見て、遅れの間に始まる再生。
            let begins = (at + 1..=start).map(|t| (t, seen_at(&now, t))).find(|(t, (from, s))| t == from && s.playing);
            let want = match begins {
                Some((t, (_, begin))) if !heard.playing => {
                    // 始まりの所の行の拍 (アレンジなら曲の拍、セルならセルの拍) から、まっすぐ手前へ。
                    let beat = begin.beat - (t - at) as f64 * f64::from(begin.bpm) / (60.0 * f64::from(SR));
                    Seen { beat, sample: begin.sample - (t - at) as i64, ..begin }
                }
                _ => heard,
            };
            let want = Seen { frames: late.frames, ..want };
            assert!((late.beat - want.beat).abs() < 1e-6, "{what}: ブロック {k} {:?} (正しくは {want:?})", late);
            assert_eq!(Seen { beat: 0.0, ..*late }, Seen { beat: 0.0, ..want }, "{what}: ブロック {k}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 画面へ出すボイスの起点は、画面の再生位置の軸にある: 遅れて鳴る音源 (遅れた鍵を待つ) でも、再生位置から起点を引いたものが、
/// 鳴り始めてからの時間になる。
#[test]
fn 画面のボイスの起点は遅れて鳴る音源でも再生位置に揃う() {
    use common::model::{AudioTap, AuxInputRoute, Clip, ClipContent, Device, MidiContent, Note, PluginInstance, TapPoint, TapSource, Track};
    use common::port_config::PortConfig;
    const BLOCKS: usize = 200;
    const LATE: usize = 3;
    let dir = bounce_temp_dir("pipeline_voice_origin");
    let ports = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
    let key = AudioTap::new(TapSource::Track(2), TapPoint::PostFader);
    let synth = PluginInstance {
        id: FX,
        aux_inputs: vec![Some(AuxInputRoute { tap: key })],
        ..PluginInstance::with_ports("p".into(), common::plugin_format::PluginFormat::Clap, ports)
    };
    // トラック 3 は、遅れるトラック 2 を鍵にする楽器だけ。
    let mut song = late_group(&dir, Track { id: 3, devices: vec![Device::Plugin(synth)], ..Track::default() });
    song.tracks.iter_mut().for_each(|t| t.parent_group_id = None);
    let mut midi = MidiContent::default();
    for (start_beat, duration_beats) in [(0.15, 0.3), (0.6, 2.0)] {
        let (id, probability) = (midi.alloc_note_id(), common::model::FULL_NOTE_PROBABILITY);
        midi.notes.push(Note { id, start_beat, duration_beats, pitch: 60, velocity: 100, muted: false, probability, feel: Default::default() });
    }
    let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
    song.place_clip(3, Clip { length_beats: 4.0, content_id, ..Clip::default() });
    song.enforce_edit_invariants();

    // ブロックごとの、鳴っているボイスの (押してからの拍, 押してからの秒, 離してからの秒)。`None` = 途中で折り返したブロック
    // (画面の再生位置は末尾の位置なので、折り返した先になる)。
    let ages = |tag: &str, latency: usize, act: Act| {
        let latencies = [(9004, latency as u32)].into();
        let host = Host::start(&song, &latencies);
        let mut p = player_with(tag, &dir, &song, &latencies, None, Some(&host));
        p.run(4);
        p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let (mut peaks, mut voices, mut out, mut last) = (Vec::new(), Vec::new(), Vec::new(), 0);
        for k in 0..BLOCKS {
            act(&mut p, &song, k);
            let end = p.callback();
            let (secs, wrapped) = (end as f64 / f64::from(SR), end < last);
            last = end;
            let slot = p.bridge.find_project(KEY).unwrap();
            let plane = common::audio_bridge::TelemetryPlane::open(p.bridge.os_id(), slot.plane_id()).unwrap();
            assert!(plane.read_tracks(&mut peaks, &mut voices));
            let age = |v: &common::audio_bridge::VoiceSnapshot| [slot.playhead_beat() - v.on_beat, secs - v.on_secs, v.off_secs.map_or(-1.0, |x| secs - x)];
            out.push((!wrapped).then(|| voices.iter().filter(|v| v.0 == 3).map(|v| age(&v.1)).collect::<Vec<_>>()));
        }
        out
    };
    for (i, (what, act)) in transport_acts().into_iter().enumerate().filter(|a| matches!(a.1.0, "通し" | "ループ" | "seek" | "編集")) {
        let now = ages(&format!("voice_{i}a"), 0, act);
        let late = ages(&format!("voice_{i}b"), LATE * N, act);
        // ブロックの長さで割り切れない遅れ: 位置の飛びがブロックの途中に届く。
        let odd = ages(&format!("voice_{i}c"), LATE * N + 200, act);
        assert!(now.iter().flatten().flatten().any(|a| a[2] >= 0.0), "前提: {what}: 離したノートもある");
        for (k, (now, late)) in now.iter().zip(&late[LATE..]).enumerate() {
            let (Some(now), Some(late)) = (now, late) else { continue };
            let same = now.len() == late.len() && now.iter().flatten().zip(late.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-6);
            assert!(same, "{what}: ブロック {k} {late:?} (正しくは {now:?})");
        }
        // 位置揃えの残り (1 ブロック未満) だけ、押してからの拍と秒がずれる。
        let (beats, secs) = (N as f64 / 24_000.0, N as f64 / f64::from(SR));
        let near = |(a, b): (&[f64; 3], &[f64; 3])| {
            // 折返しで鳴らし直したばかり: 遅れて届く方では、前に鳴らした同じノートがまだ続いている。
            let just_struck = a[1] <= secs && b[1] > 2.0 * secs;
            let released = a[2] < 0.0 || b[2] < 0.0 || (a[2] - b[2]).abs() <= secs;
            just_struck || (a[0] - b[0]).abs() <= beats && (a[1] - b[1]).abs() <= secs && released
        };
        for (k, (now, odd)) in now.iter().zip(&odd[LATE..]).enumerate() {
            let (Some(now), Some(odd)) = (now, odd) else { continue };
            // 鳴り始めと消え際は、どちらかの本数が 1 ブロック先に変わる。
            if now.len() != odd.len() {
                continue;
            }
            let same = now.iter().zip(odd).all(near);
            assert!(same, "{what}: 半端な遅れのブロック {k} {odd:?} (正しくは {now:?} の近く)");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 遅れて届くノートごとの変調 (ADSR) は、そのノートの位置で進む: 折り返し・seek・停止のとき、いまの位置が先に飛んでも、
/// まだ鳴っているノートの値は飛ばない。
#[test]
fn 遅れて届くノートごとの変調は音の位置で進む() {
    use common::model::{AdsrConfig, Clip, ClipContent, Device, MidiContent, ModSource, ModSourceKind, Note, PluginInstance, Track};
    use common::port_config::PortConfig;
    use crate::mod_tick::MOD_TICK_FRAMES;
    const BLOCKS: usize = 200;
    const LATE: usize = 3;
    let dir = bounce_temp_dir("pipeline_note_origin");
    let plugin = |id, ports| Device::Plugin(PluginInstance { id, ..PluginInstance::with_ports("p".into(), common::plugin_format::PluginFormat::Clap, ports) });
    let notes = PortConfig { has_note_input: true, ..PortConfig::default() };
    let devices = vec![
        plugin(9004, PortConfig { has_note_output: true, ..notes }),
        plugin(FX, PortConfig { has_audio_output: true, ..notes }),
    ];
    let mut midi = MidiContent::default();
    for (start_beat, duration_beats) in [(0.15, 2.0), (2.3, 0.2), (2.6, 1.0)] {
        let (id, probability) = (midi.alloc_note_id(), common::model::FULL_NOTE_PROBABILITY);
        midi.notes.push(Note { id, start_beat, duration_beats, pitch: 60, velocity: 100, muted: false, probability, feel: Default::default() });
    }
    let mut song = Song { tracks: vec![Track { id: 3, devices, ..Track::default() }], ..busy_song(&dir).0 };
    song.mod_sources.clear();
    let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
    song.place_clip(3, Clip { length_beats: 4.0, content_id, ..Clip::default() });
    let adsr = AdsrConfig { attack_ms: 900.0, decay_ms: 10.0, sustain: 1.0, release_ms: 300.0 };
    song.mod_sources.push(ModSource { id: 1, owner_track_id: 3, color: [0.0; 3], kind: ModSourceKind::Adsr(adsr), enabled: true });
    let target = AutomationTarget::PluginParam { device_id: FX, param_id: 1, legacy_device_index: None };
    song.tracks[0].mod_routings = vec![ModRouting { id: 1, target, source_id: 1, depth: 0.8, polarity: Polarity::Unipolar, enabled: true }];
    song.enforce_edit_invariants();

    let heard = |tag: &str, latency: usize, act: Act| {
        let latencies = [(9004, latency as u32)].into();
        let host = Host::start(&song, &latencies);
        let mut p = player_with(tag, &dir, &song, &latencies, None, Some(&host));
        play_through(&mut p, &song, BLOCKS, act);
        host.seen(FX)
    };
    for (i, (what, act)) in transport_acts().into_iter().enumerate() {
        let now = heard(&format!("origin_{i}a"), 0, act);
        let late = heard(&format!("origin_{i}b"), LATE * N, act);
        assert!(now.iter().any(|s| s.note_mod.is_some_and(|v| v > 0.0)), "前提: {what}: 変調が動いている");
        let (mut time, mut compared) = (0, 0);
        for (k, late) in late.iter().enumerate() {
            let start = time;
            time += late.frames as usize;
            let Some(at) = start.checked_sub(LATE * N) else { continue };
            // ループの端で割れたブロックは、受け取る値の時刻が違うので比べない。
            let (from, now) = seen_at(&now, at);
            if (from, now.frames) != (at, late.frames) {
                continue;
            }
            compared += 1;
            let same = match (now.note_mod, late.note_mod) {
                // 値を送る刻みは、いまの曲の位置で数える (ずれは 1 刻みまで)。
                (Some(a), Some(b)) => (a - b).abs() < 0.8 * f64::from(MOD_TICK_FRAMES) / f64::from(SR) / 0.3,
                (a, b) => a == b,
            };
            assert!(same, "{what}: ブロック {k} {:?} (正しくは {:?})", late.note_mod, now.note_mod);
        }
        assert!(compared > BLOCKS * 9 / 10, "{what}: 比べたのは {compared} 個だけ");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 鳴らしたままトラックの並びを変えても (上へ足す・消す・並べ替える・グループへ出し入れする・取り消す)、伸びているノートも
/// 伸縮しているオーディオも鳴り直さず、何もしない再生と同じ音になる。
#[test]
fn トラックの並びを変えても鳴っている音は途切れない() {
    use common::model::{
        AudioTap, Clip, ClipContent, Device, FollowerConfig, MidiContent, ModParam, ModSource, ModSourceKind, Note, PluginInstance, StretchMode, Track,
    };
    use common::port_config::PortConfig;
    let dir = bounce_temp_dir("pipeline_rows");
    let (mut song, _) = busy_song(&dir);
    // 音のあるトラックの音量を、速さが音で動く LFO で揺らす (位相は積み上げた物なので、作り直すと跳ぶ)。
    let kind = ModSourceKind::EnvelopeFollower { tap: Some(AudioTap::post_fader(1)), follower: FollowerConfig::default() };
    song.mod_sources = vec![lfo(1, 1, 5.0), ModSource { id: 2, owner_track_id: 1, kind, ..lfo(2, 1, 1.0) }];
    for content in song.clip_contents.values_mut() {
        let ClipContent::Audio(audio) = content else { continue };
        for ev in &mut audio.events {
            (ev.stretch_mode, ev.pitch_semitones) = (StretchMode::Stretch, 3.0);
        }
    }
    let ports = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
    let synth = PluginInstance { id: FX, ..PluginInstance::with_ports("p".into(), common::plugin_format::PluginFormat::Clap, ports) };
    let route = |id, source_id, target, depth| ModRouting { id, source_id, target, depth, polarity: Polarity::Unipolar, enabled: true };
    let mod_routings = vec![
        route(1, 1, AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 0.3),
        route(2, 2, AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate }, 0.3),
        route(3, 1, AutomationTarget::ModRoutingDepth { routing_id: 1 }, 0.1),
    ];
    // 深さの動く変調は、もう 1 つのトラックにもある。
    let pan = vec![
        route(4, 1, AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan), 0.3),
        route(5, 1, AutomationTarget::ModRoutingDepth { routing_id: 4 }, 0.2),
    ];
    let sound = Track { id: 1, clips: song.tracks[0].clips.clone(), mod_routings, ..Track::default() };
    song.tracks = vec![sound, Track { id: 2, devices: vec![Device::Plugin(synth)], mod_routings: pan, ..Track::default() }];
    let mut midi = MidiContent::default();
    for (start_beat, duration_beats) in [(0.1, 0.5), (0.2, 1.4)] {
        let (id, probability) = (midi.alloc_note_id(), common::model::FULL_NOTE_PROBABILITY);
        midi.notes.push(Note { id, start_beat, duration_beats, pitch: 60 + 4 * id as u8, velocity: 100, muted: false, probability, feel: Default::default() });
    }
    let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
    song.place_clip(2, Clip { length_beats: 4.0, content_id, ..Clip::default() });
    song.enforce_edit_invariants();

    // 描き溜めるとき (`ahead`) は、偽のプラグインの依頼口が足りないので、オーディオのトラックだけを聞く。
    let heard = |tag: &str, ahead: bool, act: Act| {
        let host = (!ahead).then(|| Host::start(&song, &DeviceLatencies::new()));
        let mut p = player_with(tag, &dir, &song, &DeviceLatencies::new(), ahead.then_some(2), host.as_ref());
        play_through(&mut p, &song, 180, act)
    };
    let acts: [(&str, Act); 3] = [
        ("上へ足して取り消す", |p, song, k| {
            let mut edited = song.clone();
            match k % 30 {
                10 => edited.tracks.insert(0, Track { id: 900, ..Track::default() }),
                20 => {}
                _ => return,
            }
            (p.send)(AudioCommand::LoadSong { project: KEY, song: edited });
        }),
        ("並べ替えて戻す", |p, song, k| {
            let mut edited = song.clone();
            match k % 30 {
                10 => edited.tracks.reverse(),
                20 => {}
                _ => return,
            }
            (p.send)(AudioCommand::LoadSong { project: KEY, song: edited });
        }),
        ("グループへ入れて出す", |p, song, k| {
            let mut edited = song.clone();
            match k % 30 {
                10 => {
                    edited.tracks[1].parent_group_id = Some(900);
                    edited.tracks.insert(0, Track { id: 900, ..Track::default() });
                }
                20 => {}
                _ => return,
            }
            (p.send)(AudioCommand::LoadSong { project: KEY, song: edited });
        }),
    ];
    for ahead in [false, true] {
        let still = heard(&format!("rows_still_{ahead}"), ahead, |_, _, _| {});
        assert!(still[40 * N..].iter().any(|(l, _)| l.abs() > 0.05), "前提: 鳴っている");
        for (i, (what, act)) in acts.into_iter().enumerate() {
            let got = heard(&format!("rows_{i}_{ahead}"), ahead, act);
            // 足す順番が変わるので、丸めだけは違う。
            let differs = still.iter().zip(&got).position(|(a, b)| (a.0 - b.0).abs().max((a.1 - b.1).abs()) > 1e-5);
            assert_eq!(differs.map(|i| (i / N, i % N, still[i], got[i])), None, "{what} (描き溜め {ahead}): (ブロック, 位置, 何もしない音, 出た音)");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// まだクリップの無いレーンを、遅れより短く 1 回だけ録る。クリップの入った曲と「録り終わり」が続けて届いても、手で動かした
/// 値は、録っている間の音が通り過ぎるまで残る (レーンの値を送ると、それで上書きされる)。
#[test]
fn クリップの無いレーンを短く録っても手で動かした値が残る() {
    const LATE: usize = 6;
    let dir = bounce_temp_dir("pipeline_short_take");
    let target = AutomationTarget::PluginParam { device_id: FX, param_id: 1, legacy_device_index: None };
    let mut song = fx_after_a_late_track(&dir);
    song.tracks[2].automation_lanes = vec![AutomationLane { id: 1, ..AutomationLane::new(target.clone(), 0.5) }];
    let mut recorded = song.clone();
    let clip = curve_clip(&mut recorded, 1, 4.0, &[(0.0, 0.8), (4.0, 0.8)]);
    recorded.tracks[2].automation_lanes[0].clips = vec![clip];

    let latencies = [(9004, (LATE * N) as u32)].into();
    let lanes = |on: bool| AudioCommand::SetRecordingLanes { project: KEY, lanes: on.then(|| (3, target.clone())).into_iter().collect() };
    // 0 = 録り始めと録り終わりが、同じブロックの間に届く。
    for held in [2, 0] {
        let host = Host::start(&song, &latencies);
        let mut p = player_with(&format!("short_take{held}"), &dir, &song, &latencies, None, Some(&host));
        play_through(&mut p, &song, 20, |_, _, _| {});
        (p.send)(lanes(true));
        let start = host.seen(FX).len();
        (0..held).for_each(|_| _ = p.callback());
        (p.send)(AudioCommand::LoadSong { project: KEY, song: recorded.clone() });
        (p.send)(lanes(false));
        (0..20).for_each(|_| _ = p.callback());
        let sent: Vec<_> = host.seen(FX)[start..].iter().map(|s| s.param).collect();
        assert_eq!(sent[..held + LATE], vec![None; held + LATE], "録っている間の音が通り過ぎるまで送らない: {sent:?}");
        assert_eq!(sent.last(), Some(&Some(0.8)), "その後はレーンの値: {sent:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 鳴っている楽器を別のトラックへ移すと、ノートはそこで止まる (元のトラックが残っていても消えていても)。鍵盤で弾いた音は、
/// 弾いた後に並びが変わっても、弾いたトラックで鳴る。別の曲を開くと、前の曲のノートは残らない。
#[test]
fn ノートはトラックの並びではなく持ち主に付いていく() {
    use common::model::{Clip, ClipContent, Device, MidiContent, Note, PluginInstance, Track};
    use common::port_config::PortConfig;
    let dir = bounce_temp_dir("pipeline_owner");
    let ports = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
    let synth = PluginInstance { id: FX, ..PluginInstance::with_ports("p".into(), common::plugin_format::PluginFormat::Clap, ports) };
    let track = |id| Track { id, ..Track::default() };
    let mut song = Song { bpm: 120.0, project_id: 5, tracks: vec![Track { devices: vec![Device::Plugin(synth)], ..track(1) }, track(2)], ..Song::default() };
    let mut midi = MidiContent::default();
    let (id, probability) = (midi.alloc_note_id(), common::model::FULL_NOTE_PROBABILITY);
    midi.notes.push(Note { id, start_beat: 0.1, duration_beats: 3.0, pitch: 64, velocity: 100, muted: false, probability, feel: Default::default() });
    let content_id = song.alloc_content(ClipContent::Midi(midi), String::new());
    song.place_clip(1, Clip { length_beats: 4.0, content_id, ..Clip::default() });
    song.enforce_edit_invariants();

    let mut moved = song.clone();
    moved.tracks[1].devices = std::mem::take(&mut moved.tracks[0].devices);
    let mut alone = moved.clone();
    alone.tracks.remove(0);
    let start = |tag: &str| {
        let host = Host::start(&song, &DeviceLatencies::new());
        let p = player_with(tag, &dir, &song, &DeviceLatencies::new(), None, Some(&host));
        (host, p)
    };
    // 偽の楽器は、ノートの頭で正、終わりで負の 1 サンプルを出す。
    let edges = |out: &[(f32, f32)]| out.iter().map(|x| x.0).filter(|x| x.abs() > 1e-3).map(|x| x > 0.0).collect::<Vec<_>>();
    for (what, edited) in [("元のトラックは残る", moved), ("元のトラックも消える", alone)] {
        let (_host, mut p) = start(&format!("owner_{}", edited.tracks.len()));
        assert_eq!(edges(&play_through(&mut p, &song, 40, |_, _, _| {})), [true], "前提: {what}: 鳴り始めた");
        (p.send)(AudioCommand::LoadSong { project: KEY, song: edited });
        assert_eq!(edges(&p.listen(40)), [false], "{what}: 移した所で止まる");
    }

    let (_host, mut p) = start("owner_played");
    p.run(4);
    p.project().push_preview(1, NoteTransition::On { note_id: PREVIEW_NOTE_ID, key: 60, velocity: 1.0 });
    let mut above = song.clone();
    above.tracks.insert(0, track(9));
    (p.send)(AudioCommand::LoadSong { project: KEY, song: above });
    assert_eq!(edges(&p.listen(4)), [true], "弾いたトラックで鳴る");

    play_through(&mut p, &song, 40, |_, _, _| {});
    let sounding = |p: &mut Player| p.project().scratch.iter().any(|r| !r.state.active_notes.is_empty() && r.state.latest.anchor.is_some());
    let left = |p: &mut Player| p.project().scratch.iter().any(|r| !r.state.active_notes.is_empty() || !r.state.pending_offs.is_empty() || r.state.latest.anchor.is_some());
    assert!(sounding(&mut p), "前提: 鳴っている");
    p.project().push_preview(1, NoteTransition::On { note_id: PREVIEW_NOTE_ID, key: 61, velocity: 1.0 });
    (p.send)(AudioCommand::LoadSong { project: KEY, song: Song { project_id: 6, tracks: vec![track(1), track(2)], ..Song::default() } });
    p.callback();
    assert!(!left(&mut p) && p.project().pipe.hot.is_empty(), "前の曲のノートが残っている");
    assert!(edges(&p.listen(4)).is_empty(), "前の曲で弾いた鍵が鳴る");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 止めた所そのものから再生し直しても、止める前の位置の続きにはならない。
#[test]
fn 止めた所から音程を変えて再生し直すと_新しい速さの位置から鳴る() {
    use common::model::{Clip, ClipContent, Track};
    const FRAMES: u32 = SR * 4;
    const AT: usize = 40 * N;
    let dir = bounce_temp_dir("pipeline_raw_replay");
    let (mut song, _) = busy_song(&dir);
    write_position_wav(&dir, FRAMES);
    song.mod_sources.clear();
    let clip = Clip { length_beats: 4.0, ..song.tracks[0].clips[0].clone() };
    song.tracks = vec![Track { id: 1, clips: vec![clip.clone()], ..Track::default() }];
    let none = DeviceLatencies::new();
    let mut p = player("raw_replay", &dir, &song, &none, None);
    p.record(AT / N);
    p.shared.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
    p.run(4);
    let Some(ClipContent::Audio(audio)) = song.clip_contents.get_mut(&clip.content_id) else { panic!("audio") };
    audio.events[0].pitch_semitones = 12.0;
    (p.send)(AudioCommand::LoadSong { project: KEY, song });
    p.run(4);
    p.shared.pending_seek.store(AT as u64, Ordering::Release);
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    let heard = p.listen(12);
    let (i, pos) = (10 * N, f64::from(heard[10 * N].0) * f64::from(FRAMES));
    assert!((pos - (2 * (AT + i)) as f64).abs() < 8.0, "素材の {} の代わりに {pos} が鳴った", 2 * (AT + i));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `busy_song` の素材を、値 = 読んでいる位置 (`/ frames`) の音に差し替える。
fn write_position_wav(dir: &std::path::Path, frames: u32) {
    let spec = hound::WavSpec { channels: 2, sample_rate: SR, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut wav = hound::WavWriter::create(dir.join("source.wav"), spec).unwrap();
    for i in 0..frames * 2 {
        wav.write_sample((i / 2) as f32 / frames as f32).unwrap();
    }
    wav.finalize().unwrap();
}

/// テンポのカーブがある曲でも、Raw のクリップは素材を元の速さのまま鳴らす: 再生と書き出し、アレンジとセル、曲の頭からと
/// 途中から。旧実装は位置を「拍 × いまのテンポ」で出し直していて、刻みごとに跳んでいた。
#[test]
fn テンポが動く曲の_raw_は再生でも書き出しでも元の速さで鳴る() {
    use common::model::{Clip, SessionClip, Track};
    const FRAMES: u32 = SR * 2;
    let dir = bounce_temp_dir("pipeline_raw_tempo");
    let (mut song, _) = busy_song(&dir);
    write_position_wav(&dir, FRAMES);
    let clip = Clip { length_beats: 4.0, ..song.tracks[0].clips[0].clone() };
    song.mod_sources.clear();
    // セルが小節の頭を待たずに鳴る。
    song.global_launch_quantize = common::model::LaunchQuantize::Off;
    let mut tempo = AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) };
    tempo.clips.push(curve_clip(&mut song, 1, 4.0, &[(0.0, 70.0), (2.0, 160.0), (2.0, 90.0), (4.0, 140.0)]));
    song.song_lanes.push(tempo);
    let mut cell_song = song.clone();
    song.tracks = vec![Track { id: 1, clips: vec![clip.clone()], ..Track::default() }];
    let scene_id = cell_song.push_scene();
    let cell = SessionClip { scene_id, clip: Clip { id: 7, start_beat: 0.0, ..clip }, launch: LaunchSettings::default() };
    cell_song.tracks = vec![Track { id: 1, session_clips: vec![cell], launcher: RowPlayback::Launcher { clip_id: 7 }, ..Track::default() }];

    let none = DeviceLatencies::new();
    // 1 sample ごとに素材も 1 sample 進む。鳴り始めは素材の `from` sample 目。
    let check = |what: &str, heard: &[f32], from: usize| {
        let pos: Vec<f64> = heard.iter().map(|v| f64::from(*v) * f64::from(FRAMES)).collect();
        assert!(pos.len() > 20_000 && pos[pos.len() - 1] > 20_000.0, "{what}: 前提: 鳴っている");
        let jump = pos.windows(2).position(|w| (w[1] - w[0] - 1.0).abs() > 0.1);
        assert_eq!(jump.map(|i| (i, pos[i], pos[i + 1])), None, "{what}: 跳んだ所");
        assert!((pos[0] - from as f64).abs() < 8.0, "{what}: 素材の {from} の代わりに {} が鳴った", pos[0]);
    };
    // 再生だけは、始めに音を立ち上げる。
    const FADE: usize = 4 * N;
    const MIDDLE: usize = 40_000;
    for (row, song) in [("アレンジ", &song), ("セル", &cell_song)] {
        let mut song = song.clone();
        song.enforce_edit_invariants();
        let map = common::tempo_map::TempoMap::from_song(&song);
        let beat = |sample: usize| map.samples_to_beat(sample as u64, SR);
        let written = render_mix_with(&EngineShared::new(), &none, &song, 0.0, beat(90_000));
        check(&format!("{row} 書き出し"), &written.l[1..], 1);
        let written = render_mix_with(&EngineShared::new(), &none, &song, beat(MIDDLE), beat(90_000));
        check(&format!("{row} 途中から書き出し"), &written.l, MIDDLE);
        // 止まっている所から再生すると、セルは頭から鳴る。
        for from in [0, MIDDLE] {
            let mut p = player("raw_tempo", &dir, &song, &none, None);
            p.run(4);
            p.shared.pending_seek.store(from as u64, Ordering::Release);
            p.run(4);
            p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
            let heard: Vec<f32> = p.listen((90_000 - from) / N).into_iter().map(|(l, _)| l).collect();
            check(&format!("{row} {from} から再生"), &heard[FADE..], if row == "セル" { FADE } else { from + FADE });
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 1 小節の頭ごとに短い音が 1 つ鳴る曲 (2 小節目 = 拍 4..8 をループする)。`cell` ならセルが、でなければアレンジのクリップが鳴らす。
/// 次の小節の頭には別の (負の) 音があり、ループの端を越えて描くと聞こえる。
fn bar_song(dir: &std::path::Path, bpm: f32, tempo: &[(f64, f64)], cell: bool) -> Song {
    use common::model::{
        AudioContent, AudioEvent, AudioSource, AudioSourcePath, Clip, ClipContent, SessionClip, StretchMode, Track,
    };
    let mut song = Song { bpm, ..Song::default() };
    let hit = |song: &mut Song, name: &str, level: f32| {
        let spec = hound::WavSpec { channels: 1, sample_rate: SR, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
        let mut w = hound::WavWriter::create(dir.join(name), spec).unwrap();
        (0..4_800).for_each(|k| w.write_sample(if k < 24 { level } else { 0.0 }).unwrap());
        w.finalize().unwrap();
        let source_id = song.alloc_audio_source_id();
        let source = AudioSource {
            path: AudioSourcePath::Absolute(dir.join(name)),
            sample_rate: SR,
            channels: 1,
            frames: 4_800,
            original_bpm: None,
            root_key: None,
        };
        song.media.audio_sources.insert(source_id, source);
        let event = AudioEvent {
            id: 1,
            source_id,
            event_length_beats: 0.1,
            source_end_frames: 4_800,
            stretch_mode: StretchMode::Raw,
            ..AudioEvent::default()
        };
        song.alloc_content(ClipContent::Audio(AudioContent { events: vec![event], next_event_id: 2 }), String::new())
    };
    let (up, down) = (hit(&mut song, "up.wav", 0.8), hit(&mut song, "down.wav", -0.8));
    let id = song.alloc_track_id();
    song.tracks.push(Track { id, ..Track::default() });
    let clip = |start_beat: f64, content_id| Clip { start_beat, length_beats: 4.0, content_id, ..Clip::default() };
    song.place_clip(id, clip(4.0, up));
    song.place_clip(id, clip(8.0, down));
    if cell {
        let scene_id = song.push_scene();
        let clip = Clip { id: 77, ..clip(0.0, up) };
        song.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 77 };
    }
    if !tempo.is_empty() {
        let mut curve = curve_clip(&mut song, 1, 16.0, tempo);
        curve.start_beat = 0.0;
        let mut lane = AutomationLane::new(AutomationTarget::SongTempo, f64::from(bpm));
        lane.id = 1;
        lane.clips.push(curve);
        song.song_lanes.push(lane);
    }
    song.enforce_edit_invariants();
    song
}

/// 音の立ち上がり (直前の 64 サンプルが静かで 0.1 を越えた所) の `(位置, 正の音か)`。
fn onsets(x: &[f32]) -> Vec<(usize, bool)> {
    let mut quiet = 64;
    let mut out = Vec::new();
    for (k, v) in x.iter().enumerate() {
        if v.abs() > 0.1 {
            if quiet >= 64 {
                out.push((k, *v > 0.0));
            }
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
    out
}

/// 曲のループを何周しても、アレンジのクリップ・セル・クリックは同じサンプルで鳴り、1 周の長さも変わらない。
/// ループの端がブロックの途中に来る長さと、テンポが動く曲と、先読みの両方で。
#[test]
fn 曲のループを何周してもセルとクリックとアレンジの頭はずれない() {
    const ROUNDS: usize = 20;
    let dir = bounce_temp_dir("pipeline_loop_drift");
    /// (名前, bpm, テンポカーブ, 1 周の長さ)。
    type Case = (&'static str, f32, &'static [(f64, f64)], Option<usize>);
    let cases: [Case; 4] = [
        // 1 周がブロックの整数倍 (対照)。
        ("120", 120.0, &[], Some(96_000)),
        ("割り切れない", 133.0, &[], Some(86_617)),
        ("テンポの坂", 120.0, &[(0.0, 150.0), (4.0, 170.0), (8.0, 230.0), (16.0, 240.0)], None),
        ("テンポの段", 120.0, &[(0.0, 150.0), (7.97, 150.0), (7.98, 240.0), (16.0, 240.0)], None),
    ];
    for (name, bpm, tempo, period) in cases {
        let heard = |what: &str, song: &Song, click: bool, runners: Option<u32>| {
            let tag = format!("drift_{bpm}_{}_{what}_{}", tempo.len(), runners.is_some());
            let mut p = player(&tag, &dir, song, &DeviceLatencies::new(), runners);
            p.run(4);
            p.shared.metronome_enabled.store(click, Ordering::Release);
            p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 4.0, end_beat: 8.0 };
            // 折り返した先と同じ位置から鳴らす。
            let (region, song_bounds) = (p.project().loop_region, p.project().song_bounds.samples);
            let (start, _) = effective_loop_bounds(Some(song), region, SR, &p.project().tempo_map, song_bounds).unwrap();
            p.shared.pending_seek.store(start, Ordering::Release);
            p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
            let (mut out, mut last) = (Vec::new(), start);
            while out.len() < period.unwrap_or(96_000) * ROUNDS {
                last = p.next_heard(last);
                out.extend(p.output().map(|(l, _)| l));
            }
            // クリックは小節の頭だけを数える。
            let every = if click { 4 } else { 1 };
            onsets(&out).into_iter().step_by(every).collect::<Vec<_>>()
        };
        for runners in [None, Some(2)] {
            let arranged = heard("arr", &bar_song(&dir, bpm, tempo, false), false, runners);
            let launched = heard("cell", &bar_song(&dir, bpm, tempo, true), false, runners);
            let mut empty = bar_song(&dir, bpm, tempo, false);
            // 曲末で止めない無音のクリップだけを残す。
            empty.tracks[0].muted = true;
            let clicked = heard("click", &empty, true, runners);
            let at = |v: &[(usize, bool)]| v.iter().map(|x| x.0).collect::<Vec<_>>();
            let what = format!("{name} (runner {runners:?})");
            assert!(arranged.len() >= ROUNDS, "{what}: {} 回鳴った", arranged.len());
            assert!(arranged.iter().chain(&launched).all(|x| x.1), "{what}: 端の先の音が漏れた {arranged:?}");
            assert_eq!(at(&launched), at(&arranged), "{what}: セルとアレンジ");
            // クリックは正弦波なので、立ち上がりが数サンプル遅れて見える。その差が変わらなければずれていない。
            let late: Vec<usize> = at(&clicked).iter().zip(at(&arranged)).map(|(c, a)| c.wrapping_sub(a)).collect();
            assert!(late[0] < 16 && late.iter().all(|d| *d == late[0]), "{what}: クリックのアレンジからの遅れ {late:?}");
            let gaps: Vec<usize> = arranged.windows(2).map(|w| w[1].0 - w[0].0).collect();
            let want = period.unwrap_or(gaps[0]);
            assert!(gaps.iter().all(|g| *g == want), "{what}: 1 周の長さ {gaps:?} ({want} のはず)");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 試聴が合わせる小節の頭 ([`ProjectRt::heard`]) は、聞こえる音のもの: 遅延補償・テンポの坂・曲のループの端・先読みのどれでも、
/// 小節の頭に置いた音が鳴るサンプルを指す。
#[test]
fn 試聴が合わせる小節の頭は聞こえる音の小節の頭() {
    let dir = bounce_temp_dir("pipeline_heard_bar");
    let (busy, _) = busy_song(&dir);
    let late = common::model::plugins(&busy.tracks[1].devices).next().expect("遅れる plugin").clone();
    for (name, tempo) in [("一定", &[][..]), ("坂", &[(0.0, 150.0), (4.0, 170.0), (8.0, 230.0), (16.0, 240.0)][..])] {
        let mut song = bar_song(&dir, 133.0, tempo, false);
        let id = song.alloc_track_id();
        song.tracks.push(common::model::Track { id, devices: vec![common::model::Device::Plugin(late.clone())], ..Default::default() });
        for (latency, runners) in [(0, None), (1_000, None), (1_000, Some(2))] {
            let latencies = [(9004, latency)].into_iter().collect();
            let mut p = player(&format!("bar_{}_{latency}_{}", tempo.len(), runners.is_some()), &dir, &song, &latencies, runners);
            p.run(4);
            p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 4.0, end_beat: 8.0 };
            p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
            let (mut out, mut last, mut told) = (Vec::new(), 0, Vec::new());
            while out.len() < 5 * SR as usize {
                last = p.next_heard(last);
                let bar = p.project().heard().bar.expect("鳴っているのに位置が無い");
                told.push((out.len() as f64 - bar * f64::from(SR)).round() as usize);
                out.extend(p.output().map(|(l, _)| l));
            }
            let heard = onsets(&out);
            assert!(heard.len() >= 2, "{name} {latency} {runners:?}: {heard:?}");
            for (at, _) in heard {
                // 音の出る回の頭で見た、いちばん近い小節の頭。
                let bar = told[at / N];
                assert!(at.abs_diff(bar) <= 1, "{name} {latency} {runners:?}: {at} で鳴るのに、小節の頭は {bar}");
            }
            // 飛んだ後は、飛んだ先が聞こえるまで、飛ぶ前の位置を渡さない。
            let to = p.project().tempo_map.beat_to_samples(5.5, SR);
            p.shared.pending_seek.store(to, Ordering::Release);
            let until = Instant::now() + Duration::from_secs(5);
            let bar = loop {
                assert!(Instant::now() < until, "飛んだ先が鳴らない");
                p.callback();
                if let Some(bar) = p.project().heard().bar {
                    break bar;
                }
            };
            let map = &p.project().tempo_map;
            let want = map.seconds_between(4.0, 5.5) - f64::from(latency) / f64::from(SR);
            assert!((bar - want).abs() < 1e-3, "{name} {latency} {runners:?}: 飛んだ先は {want} なのに {bar}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 曲のループの端で折り返した残りは、アレンジの Raw のクリップならループの始まりの位置から読み直し、セルなら自分の周のまま
/// 続きを読む。どちらも折り返しのほかでは途切れない。
#[test]
fn ループの端で折り返しても_raw_のクリップとセルは正しい位置を読む() {
    use common::model::{Clip, SessionClip, Track};
    const FRAMES: u32 = SR * 10;
    const FADE: usize = 4 * N;
    let dir = bounce_temp_dir("pipeline_raw_loop");
    let (mut base, _) = busy_song(&dir);
    write_position_wav(&dir, FRAMES);
    base.mod_sources.clear();
    let clip = Clip { start_beat: 0.0, length_beats: 12.0, ..base.tracks[0].clips[0].clone() };
    let Some(common::model::ClipContent::Audio(audio)) = base.clip_contents.get_mut(&clip.content_id) else { panic!("audio") };
    (audio.events[0].event_length_beats, audio.events[0].source_end_frames) = (12.0, u64::from(FRAMES));
    type Case = (&'static str, f32, &'static [(f64, f64)]);
    let cases: [Case; 4] = [
        ("一定", 133.0, &[]),
        ("坂", 120.0, &[(0.0, 100.0), (4.0, 170.0), (8.0, 230.0), (16.0, 240.0)]),
        ("段", 120.0, &[(0.0, 150.0), (5.33, 150.0), (5.33, 90.0), (16.0, 90.0)]),
        ("端のすぐ前の段", 120.0, &[(0.0, 90.0), (7.99, 90.0), (7.99, 240.0), (16.0, 240.0)]),
    ];
    for (name, bpm, tempo) in cases {
        for cell in [false, true] {
            let mut song = Song { bpm, ..base.clone() };
            song.tracks = vec![Track { id: 1, ..Track::default() }];
            if cell {
                // 曲のループ (4 拍) と周がそろわない長さ。
                let scene_id = song.push_scene();
                let clip = Clip { id: 7, length_beats: 3.0, ..clip.clone() };
                song.tracks[0].put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
                song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 7 };
            } else {
                song.tracks[0].clips = vec![clip.clone()];
            }
            if !tempo.is_empty() {
                let mut lane = AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::SongTempo, f64::from(bpm)) };
                lane.clips.push(curve_clip(&mut song, 1, 16.0, tempo));
                song.song_lanes.push(lane);
            }
            song.enforce_edit_invariants();
            for runners in [None, Some(2)] {
                let what = format!("{name} セル {cell} runner {runners:?}");
                let tag = format!("raw_loop_{bpm}_{}_{cell}_{}", tempo.len(), runners.is_some());
                let mut p = player(&tag, &dir, &song, &DeviceLatencies::new(), runners);
                p.run(4);
                p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 4.0, end_beat: 8.0 };
                let map = common::tempo_map::TempoMap::from_song(&song);
                let start = map.beat_to_samples(4.0, SR);
                p.shared.pending_seek.store(start, Ordering::Release);
                p.run(4);
                p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
                let (mut pos, mut last) = (Vec::new(), start);
                while pos.len() < 6 * SR as usize {
                    last = p.next_heard(last);
                    pos.extend(p.output().map(|(l, _)| f64::from(l) * f64::from(FRAMES)));
                }
                let pos = &pos[FADE..];
                let from = if cell { 0.0 } else { start as f64 };
                assert!((pos[0] - from - FADE as f64).abs() < 4.0, "{what}: {} から鳴った", pos[0]);
                let breaks: Vec<(usize, f64)> =
                    (1..pos.len()).filter(|&i| (pos[i] - pos[i - 1] - 1.0).abs() > 0.1).map(|i| (i, pos[i])).collect();
                assert!(breaks.len() >= 2, "{what}: 前提: 折り返した {breaks:?}");
                assert!(breaks.iter().all(|(_, at)| (at - from).abs() < 2.0), "{what}: {from} でない所へ跳んだ {breaks:?}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// テンポの段差の拍で、クリック・Raw のクリップ・テンポの表 (書き出しの範囲と再生位置の換算) が同じサンプルを指す。
#[test]
fn 段差の拍でクリックとクリップと換算はそろう() {
    let dir = bounce_temp_dir("pipeline_step_grid");
    // 拍 4 と 8 の頭に音があり、クリックは拍ごと。段差は拍 4 の頭と、拍の格子に無い所。
    let song = bar_song(&dir, 120.0, &[(0.0, 100.0), (4.0, 100.0), (4.0, 170.0), (6.3, 170.0), (6.3, 80.0), (16.0, 80.0)], false);
    let heard = |click: bool| {
        let mut song = song.clone();
        song.tracks[0].muted = click;
        let mut p = player(&format!("step_{click}"), &dir, &song, &DeviceLatencies::new(), None);
        p.run(4);
        p.shared.metronome_enabled.store(click, Ordering::Release);
        p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let (mut out, mut last) = (Vec::new(), 0);
        while out.len() < 6 * SR as usize {
            last = p.next_heard(last);
            out.extend(p.output().map(|(l, _)| l));
        }
        onsets(&out).into_iter().map(|x| x.0).collect::<Vec<_>>()
    };
    let (clips, clicks) = (heard(false), heard(true));
    for (i, beat) in [4.0, 8.0].into_iter().enumerate() {
        let at = common::automation::beats_to_samples(&song, SR, beat);
        assert!((common::automation::samples_to_beats(&song, SR, at) - beat).abs() < 1e-4, "往復 {beat}");
        // テンポは刻み (64 サンプル) ごとに変わる。
        assert!((clips[i] as u64).abs_diff(at) < 64, "拍 {beat}: クリップ {} / 換算 {at}", clips[i]);
        let click = clicks.iter().copied().min_by_key(|c| c.abs_diff(clips[i])).unwrap();
        assert!(click.abs_diff(clips[i]) < 64 + 16, "拍 {beat}: クリック {click} / クリップ {}", clips[i]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 書き出しでも、セルは周の数によらず小節の頭のサンプルで鳴る (1 小節がサンプルで割り切れないテンポで)。
#[test]
fn 書き出しのセルは何周しても小節の頭で鳴る() {
    let dir = bounce_temp_dir("pipeline_export_cell");
    let song = bar_song(&dir, 133.0, &[], true);
    let out = render_mix_with(&EngineShared::new(), &DeviceLatencies::new(), &song, 0.0, 80.0);
    let heard: Vec<usize> = onsets(&out.l).into_iter().map(|x| x.0).collect();
    let bar = 4.0 * 60.0 * f64::from(SR) / 133.0;
    let want: Vec<usize> = (0..20).map(|k| (f64::from(k) * bar).ceil() as usize).collect();
    assert_eq!(heard, want);
    let _ = std::fs::remove_dir_all(&dir);
}

/// ループの端で何度割っても、描き溜めを捨ててやり直しても、次の回の頭はブロックの頭のまま (モニターする入力は回ごとに
/// 届くので、ずれるとブロックの後ろが無音の入力で描かれる)。
#[test]
fn ループの端で割ってもブロックは回の頭とそろう() {
    let dir = bounce_temp_dir("pipeline_period");
    let (song, latencies) = busy_song(&dir);
    for runners in [None, Some(2)] {
        let mut p = player(&format!("period_{}", runners.is_some()), &dir, &song, &latencies, runners);
        p.run(4);
        p.project().loop_region = common::model::LoopRegion { enabled: true, start_beat: 0.1, end_beat: 0.13 };
        p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let mut wraps = 0;
        for k in 0..400 {
            if k % 7 == 6 {
                p.project().rewind(k % 2 == 0);
            }
            let before = p.shared.playhead.load(Ordering::Acquire);
            p.run(1);
            wraps += u32::from(p.shared.playhead.load(Ordering::Acquire) < before);
            // 間に合わなかった回は、残りが次の回の同じ所から出る。
            let pipe = &p.project().pipe;
            assert!(pipe.offset == 0, "{runners:?}: {k} 回目の後、ブロックの途中 ({})", pipe.offset);
        }
        assert!(wraps > 50, "前提: 何度も折り返す ({wraps})");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// count-in のクリックと曲のクリックは、同じ間隔で続く (count-in の長さがブロックで割り切れないテンポで)。
#[test]
fn count_in_から曲へクリックの間隔は変わらない() {
    let dir = bounce_temp_dir("pipeline_countin_grid");
    let mut song = bar_song(&dir, 133.0, &[], false);
    song.tracks[0].muted = true;
    for runners in [None, Some(2)] {
        let mut p = player(&format!("countin_{}", runners.is_some()), &dir, &song, &DeviceLatencies::new(), runners);
        p.run(4);
        p.shared.metronome_enabled.store(true, Ordering::Release);
        let bar = (4.0 * 60.0 * f64::from(SR) / 133.0) as u64;
        p.shared.pending_count_in.store(bar, Ordering::Release);
        p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let mut out = Vec::new();
        while out.len() < 2 * bar as usize {
            p.callback();
            out.extend(p.output().map(|(l, _)| l));
            if runners.is_some() {
                std::thread::sleep(Duration::from_micros(300));
            }
        }
        let clicks: Vec<usize> = onsets(&out).into_iter().map(|x| x.0).collect();
        let beat = bar as f64 / 4.0;
        // 高さの違うクリック (小節の頭) は、立ち上がりの見え方が数サンプル違う。
        let steady = clicks.windows(2).all(|w| ((w[1] - w[0]) as f64 - beat).abs() < 8.0);
        assert!(clicks.len() >= 7 && steady, "{runners:?}: {clicks:?} (1 拍 {beat})");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 録音の開始で返す行は、count-in の間は元のままで、曲の最初のサンプルからアレンジで鳴る。count-in の途中で止めるか録音をやめるかしたら
/// 返さない。
#[test]
fn 録音で返す行は_count_in_明けからアレンジで鳴る() {
    use common::protocol::RowRecording;
    let dir = bounce_temp_dir("pipeline_return_on_record");
    let mut song = bar_song(&dir, 120.0, &[], false);
    song.tracks[0].clips[0].start_beat = 0.0;
    song.tracks[0].launcher = RowPlayback::LauncherStopped;
    let track_id = song.tracks[0].id;
    let bar = u64::from(SR) * 2;
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Then {
        Record,
        Stop,
        PunchOut,
        PunchOutLate,
        Cancel,
        Disarm,
    }
    for runners in [None, Some(2)] {
        for then in [Then::Record, Then::Stop, Then::PunchOut, Then::PunchOutLate, Then::Cancel, Then::Disarm] {
            let what = format!("{then:?} (runner {runners:?})");
            let mut p = player(&format!("return_{then:?}_{}", runners.is_some()), &dir, &song, &DeviceLatencies::new(), runners);
            p.run(4);
            let row = |recording| AudioCommand::SetRowRecording { project: KEY, track_id, recording };
            for cmd in [
                AudioCommand::BeginAtomic { project: KEY },
                AudioCommand::StartRecording { project: KEY },
                row(RowRecording::Return),
                AudioCommand::Play { project: KEY, preroll_samples: bar },
                AudioCommand::EndAtomic { project: KEY },
            ] {
                (p.send)(cmd);
            }
            // count-in の半分まで。`Stop` と `PunchOutLate` は、先読みが録音の頭まで描き終えた、最後の 1 回か 2 回が残る所。
            let late = matches!(then, Then::Stop | Then::PunchOutLate);
            let until = match then {
                Then::Stop => N as u64,
                Then::PunchOutLate => 2 * N as u64,
                _ => bar / 2,
            };
            let mut out: Vec<f32> = Vec::new();
            while p.bridge.find_project(KEY).unwrap().preroll_remaining() == 0 {
                p.run(1);
            }
            while p.bridge.find_project(KEY).unwrap().preroll_remaining() > until {
                p.run(1);
            }
            if !late {
                assert_eq!(p.project().launcher.rows().track_row(0).tail, crate::launcher::RowPhase::Silent, "{what}: count-in の間に返した");
            }
            match then {
                Then::Record => {}
                Then::Stop => (p.send)(AudioCommand::Stop { project: KEY }),
                Then::PunchOut | Then::PunchOutLate => {
                    (p.send)(AudioCommand::StopRecording { project: KEY });
                    (p.send)(AudioCommand::CancelCountIn { project: KEY });
                }
                Then::Cancel => (p.send)(row(RowRecording::Stay)),
                Then::Disarm => (p.send)(row(RowRecording::Off)),
            }
            if matches!(then, Then::PunchOut | Then::PunchOutLate) {
                (p.send)(row(RowRecording::Off));
            }
            if then == Then::PunchOutLate {
                // 描き溜めを捨てたので、count-in の残りも出ない (途中からの 1 回は、拍の頭でないクリックになる)。
                p.run(2);
                assert!(p.bridge.find_project(KEY).unwrap().playhead_samples() > 0, "{what}: count-in の続きへ戻った");
            }
            if then == Then::Stop {
                (p.send)(AudioCommand::StopRecording { project: KEY });
                (p.send)(row(RowRecording::Off));
                p.run(8);
                let transport = p.bridge.find_project(KEY).unwrap();
                assert!(!transport.playing() && transport.preroll_remaining() == 0, "{what}: count-in の途中で止めたのに走り出した");
                (p.send)(AudioCommand::PlayContinue { project: KEY });
            }
            let mut last = 0;
            while out.len() < 4 * N {
                last = p.next_heard(last);
                out.extend(p.output().map(|(l, _)| l));
            }
            let transport = p.bridge.find_project(KEY).unwrap();
            assert!(transport.playing(), "{what}: 止まった");
            // `Cancel` と `Disarm` は行の扱いだけで、録音は続いている。
            let recording = !matches!(then, Then::Stop | Then::PunchOut | Then::PunchOutLate);
            assert_eq!(transport.recording_live(), recording, "{what}");
            let want: Vec<(usize, bool)> = if then == Then::Record { vec![(0, true)] } else { Vec::new() };
            assert_eq!(onsets(&out), want, "{what}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// カウントインは出発する拍を見せる (前に止まっていた拍ではない)。描き溜めが曲の頭まで進んだ所で録音をやめても、録らない行の
/// セルは曲の頭から数えたまま続く。
#[test]
fn カウントインの終わり際にやめても_録らない行の時計は動かない() {
    use common::model::{Clip, SessionClip, Track};
    use common::protocol::RowRecording;
    let dir = bounce_temp_dir("pipeline_count_in_clock");
    let mut song = bar_song(&dir, 120.0, &[], false);
    song.tracks[0].launcher = RowPlayback::LauncherStopped;
    let (track_id, content_id) = (song.tracks[0].id, song.tracks[0].clips[0].content_id);
    let (other, scene_id) = (song.alloc_track_id(), song.push_scene());
    let mut cell_track = Track { id: other, launcher: RowPlayback::Launcher { clip_id: 70 }, ..Track::default() };
    let clip = Clip { id: 70, length_beats: 4.0, content_id, ..Clip::default() };
    cell_track.put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
    song.tracks.push(cell_track);
    let bar = u64::from(SR) * 2;
    for runners in [None, Some(2)] {
        let mut p = player(&format!("count_in_clock_{}", runners.is_some()), &dir, &song, &DeviceLatencies::new(), runners);
        p.run(4);
        (p.send)(AudioCommand::SeekTo { project: KEY, samples: 16 * bar });
        p.run(4);
        for cmd in [
            AudioCommand::BeginAtomic { project: KEY },
            AudioCommand::SeekTo { project: KEY, samples: bar },
            AudioCommand::StartRecording { project: KEY },
            AudioCommand::SetRowRecording { project: KEY, track_id, recording: RowRecording::Return },
            AudioCommand::Play { project: KEY, preroll_samples: bar / 2 },
            AudioCommand::EndAtomic { project: KEY },
        ] {
            (p.send)(cmd);
        }
        let seen = |p: &Player| {
            let telemetry = p.bridge.find_project(KEY).unwrap();
            (telemetry.preroll_remaining(), telemetry.playhead_beat())
        };
        while seen(&p).0 == 0 {
            p.run(1);
        }
        while seen(&p).0 > 2 * N as u64 {
            assert_eq!(seen(&p).1, 4.0, "count-in の拍 (runner {runners:?})");
            p.run(1);
        }
        (p.send)(AudioCommand::StopRecording { project: KEY });
        (p.send)(AudioCommand::CancelCountIn { project: KEY });
        (p.send)(AudioCommand::SetRowRecording { project: KEY, track_id, recording: RowRecording::Off });
        p.run(16);
        let rt = p.project();
        let crate::launcher::RowPhase::Cell { launch_beat, .. } = rt.launcher.rows().track_row(1).tail else { panic!("セルが鳴っていない") };
        assert_eq!(launch_beat, 4.0, "runner {runners:?}");
        let (at, beat) = (rt.shared.playhead.load(Ordering::Acquire), rt.playhead_beats);
        assert!(at > bar && (beat - rt.tempo_map.samples_to_beat(at, SR)).abs() < 1e-6, "{at} → {beat} 拍");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// count-in は録音と関わりなく数えられる: 途中で描き溜めを捨てても続きから数え、録音中にはならない。打ち切ると、描き溜めの
/// 残りの分だけですぐ曲に入り、その後に描き溜めを捨てても数え直さない。
#[test]
fn 録音なしでも数え_打ち切るとすぐ曲に入る() {
    let dir = bounce_temp_dir("pipeline_count_in_alone");
    let song = bar_song(&dir, 120.0, &[], false);
    let bar = u64::from(SR) * 2;
    for runners in [None, Some(2)] {
        let mut p = player(&format!("count_in_alone_{}", runners.is_some()), &dir, &song, &DeviceLatencies::new(), runners);
        p.run(4);
        (p.send)(AudioCommand::Play { project: KEY, preroll_samples: bar });
        let left = |p: &Player| p.bridge.find_project(KEY).unwrap().preroll_remaining();
        while left(&p) == 0 {
            p.run(1);
        }
        while left(&p) > bar / 2 {
            p.run(1);
        }
        // 描き溜めを捨てる。
        (p.send)(AudioCommand::SeekTo { project: KEY, samples: bar });
        p.run(8);
        assert!(left(&p) > bar / 4, "数えるのをやめた (runner {runners:?}): 残り {}", left(&p));
        assert!(!p.bridge.find_project(KEY).unwrap().recording_live());
        (p.send)(AudioCommand::CancelCountIn { project: KEY });
        (p.send)(AudioCommand::SeekTo { project: KEY, samples: 2 * bar });
        let mut turns = 0;
        while p.bridge.find_project(KEY).unwrap().playhead_samples() <= 2 * bar {
            p.run(1);
            turns += 1;
            assert!(turns < 200, "曲に入らない (runner {runners:?})");
        }
        assert_eq!(left(&p), 0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// もう聞こえている録音をやめても、描き溜めを捨てない (全体が途切れない)。
#[test]
fn 聞こえている録音をやめても音は途切れない() {
    use common::protocol::RowRecording;
    let dir = bounce_temp_dir("pipeline_punch_out");
    let mut song = bar_song(&dir, 120.0, &[], false);
    song.tracks[0].launcher = RowPlayback::LauncherStopped;
    let track_id = song.tracks[0].id;
    let mut p = player("punch_out", &dir, &song, &DeviceLatencies::new(), Some(2));
    p.run(4);
    (p.send)(AudioCommand::Play { project: KEY, preroll_samples: 0 });
    p.run(16);
    (p.send)(AudioCommand::StartRecording { project: KEY });
    (p.send)(AudioCommand::SetRowRecording { project: KEY, track_id, recording: RowRecording::Return });
    p.run(4);
    let planned = p.project().pipe.planned_frames;
    (p.send)(AudioCommand::StopRecording { project: KEY });
    (p.send)(AudioCommand::SetRowRecording { project: KEY, track_id, recording: RowRecording::Off });
    p.run(1);
    assert!(p.project().pipe.planned_frames - planned <= N as u64, "描き溜めを捨てて描き直した");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 録音で返した行は、録っている間、シーンのフォローアクションに連れて行かれない。ほかの行は移り、録り終えた後は、その行も移る。
#[test]
fn 録っている行はシーンのフォローアクションに付いて行かない() {
    use common::model::{Clip, FollowAction, FollowActionKind, SessionClip};
    use common::protocol::RowRecording;
    let dir = bounce_temp_dir("pipeline_follow_while_recording");
    let mut song = bar_song(&dir, 120.0, &[], false);
    let other = song.alloc_track_id();
    song.tracks.push(common::model::Track { id: other, ..common::model::Track::default() });
    let content_id = song.tracks[0].clips[0].content_id;
    let scenes = [song.push_scene(), song.push_scene()];
    for (scene, a) in song.scenes.iter_mut().zip([FollowActionKind::Next, FollowActionKind::Previous]) {
        scene.follow = FollowAction { enabled: true, a, ..FollowAction::default() };
    }
    for track in &mut song.tracks {
        for (id, scene_id) in [(70, scenes[0]), (71, scenes[1])] {
            let clip = Clip { id, length_beats: 4.0, content_id, ..Clip::default() };
            track.put_session_clip(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
        }
        track.launcher = RowPlayback::Launcher { clip_id: 70 };
    }
    song.last_launched_scene_id = scenes[0];
    let recorded = song.tracks[0].id;
    let atomic = |p: &mut Player, cmds: Vec<AudioCommand>| {
        (p.send)(AudioCommand::BeginAtomic { project: KEY });
        cmds.into_iter().for_each(|cmd| (p.send)(cmd));
        (p.send)(AudioCommand::EndAtomic { project: KEY });
    };
    let rows = |p: &mut Player| [0, 1].map(|i| p.project().launcher.rows().track_row(i).tail);
    for count_in in [true, false] {
        let what = if count_in { "カウントイン" } else { "パンチイン" };
        let mut p = player(&format!("follow_rec_{count_in}"), &dir, &song, &DeviceLatencies::new(), None);
        p.run(4);
        let record = || {
            vec![
                AudioCommand::StartRecording { project: KEY },
                AudioCommand::SetRowRecording { project: KEY, track_id: recorded, recording: RowRecording::Return },
            ]
        };
        if count_in {
            let play = vec![AudioCommand::Play { project: KEY, preroll_samples: u64::from(SR) / 2 }];
            atomic(&mut p, record().into_iter().chain(play).collect());
            while p.bridge.find_project(KEY).unwrap().preroll_remaining() == 0 {
                p.run(1);
            }
            while p.bridge.find_project(KEY).unwrap().preroll_remaining() > 0 {
                p.run(1);
            }
        } else {
            (p.send)(AudioCommand::Play { project: KEY, preroll_samples: 0 });
            p.run(SR as usize / N);
            assert_eq!(rows(&mut p).map(|r| r.cell_clip_id()), [Some(70); 2], "前提: セルが鳴っている");
            atomic(&mut p, record());
        }
        p.run(2);
        let mut moved = false;
        for _ in 0..5 * SR as usize / 2 / N {
            p.run(1);
            let [rec, other] = rows(&mut p);
            assert_eq!(rec, crate::launcher::RowPhase::Arranger, "{what}: 録っている行が移った");
            moved |= other.cell_clip_id() == Some(71);
        }
        assert!(moved, "{what}: ほかの行は次のシーンへ移る");
        (p.send)(AudioCommand::StopRecording { project: KEY });
        p.run(5 * SR as usize / 2 / N);
        assert!(rows(&mut p)[0].cell_clip_id().is_some(), "{what}: 録り終えた後は、今までどおり付いて行く");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
