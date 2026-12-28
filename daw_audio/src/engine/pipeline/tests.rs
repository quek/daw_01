//! 先読みの描き溜めが、先読みしない直列の描画と同じ音を出すことの検査。便は本番と同じ口 (`project_ctl`) で作る。

use super::slot::ScopeCapture;
use super::*;
use crate::audio_worker::AudioWorkerPool;
use crate::export::tests::{bounce_temp_dir, busy_song, curve_clip, lfo};
use crate::mod_plan_publish::ModPhaseTableBuilder;
use crate::project_ctl::{handle_project_command, open_project, publish_audio_clip_schedule};
use common::model::{
    AutomationLane, AutomationTarget, LaunchSettings, ModRouting, Polarity, RowPlayback, SessionAutomationClip,
    TrackBuiltinParam,
};
use common::protocol::AudioCommand;
use common::worker_bridge::WorkerBridgeHandle;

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
    // 生かしておくだけ (落とすと RT 側の受け口が閉じる)。
    _keep: Box<dyn std::any::Any>,
}

fn player(tag: &str, dir: &std::path::Path, song: &Song, latencies: &crate::graph::DeviceLatencies, runners: Option<u32>) -> Player {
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
    if let Some(n) = runners {
        let wb = WorkerBridgeHandle::create(&format!("daw01_test_pipe_wb_{tag}_{pid}")).unwrap();
        let rig = WorkerRig::new(Some(AudioWorkerPool::new(n).unwrap()), Vec::new(), n as usize, wb);
        device_tx.push(DeviceBundle { worker: Some(Arc::new(rig)), sampler: None }).ok().unwrap();
    }

    let mut projects = HashMap::new();
    assert!(open_project(KEY, &mut projects, &engine, &bridge, &mut project_tx));
    let ctl = projects.get_mut(&KEY).unwrap();
    ctl.shared.device_latencies.store(Arc::new(latencies.clone()));
    ctl.shared.project_dir.store(Some(Arc::new(dir.to_path_buf())));
    let full = crate::audio_clip_renderer::compile_audio_schedule(song, None, Some(dir), SR, true);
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
        _keep: Box::new((project_tx, project_recycle_rx, device_tx, device_recycle_rx, decode_rx)),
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
    p.shared.preroll_total_samples.store(48_000, Ordering::Release);
    p.shared.preroll_remaining_samples.store(48_000, Ordering::Release);
    p.run(20);
    assert!(p.shared.preroll_remaining_samples.load(Ordering::Acquire) > 0, "前提: count-in の途中");
    let off = NoteTransition::Off { note_id: PREVIEW_NOTE_ID, key: 60 };
    p.project().push_preview(0, off);
    p.run(4);
    assert!(p.project().pipe.previews_next.iter().any(|&(t, ev)| t == 0 && matches!(ev, NoteTransition::Off { .. })));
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
    while p.project().launcher.jumped_beats() == 0.0 {
        assert!(Instant::now() < until, "折り返さない");
        p.run(1);
    }
    let heard = p.bridge.find_project(KEY).unwrap().playhead_samples();
    assert!(heard > p.shared.playhead.load(Ordering::Acquire), "前提: 折返しはまだ聞こえていない");
    p.shared.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
    p.run(8);
    assert_eq!(p.project().launcher.jumped_beats(), 0.0);
    assert_eq!(p.shared.playhead.load(Ordering::Acquire), heard + N as u64);
    let _ = std::fs::remove_dir_all(&dir);
}
