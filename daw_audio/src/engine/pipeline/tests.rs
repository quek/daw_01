//! 先読みの描き溜めが、先読みしない直列の描画と同じ音を出すことの検査。便は本番と同じ口 (`project_ctl`) で作る。

use super::slot::ScopeCapture;
use super::*;
use crate::audio_worker::AudioWorkerPool;
use crate::export::tests::{bounce_temp_dir, busy_song};
use crate::mod_plan_publish::ModPhaseTableBuilder;
use crate::project_ctl::{handle_project_command, open_project, publish_audio_clip_schedule};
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
    // 生かしておくだけ (落とすと RT 側の受け口が閉じる)。
    _keep: Box<dyn std::any::Any>,
}

fn player(tag: &str, dir: &std::path::Path, song: &Song, latencies: &crate::graph::DeviceLatencies, runners: Option<u32>) -> Player {
    let pid = std::process::id();
    let engine = Arc::new(EngineShared::new());
    engine.last_buffer_frames.store(N as u32, Ordering::Release);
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
    let load = AudioCommand::LoadSong { project: KEY, song: song.clone() };
    handle_project_command(ctl, load, &engine, SR, &mut cmd_tx, &decode_tx, &phase_tables);
    ctl.housekeeping(&engine, SR, &phase_tables, None);
    let shared = Arc::clone(&ctl.shared);
    Player {
        dev,
        shared,
        bridge,
        scope: common::scope_bridge::ScopeBridgeHandle::create(&format!("daw01_test_pipe_sc_{tag}_{pid}")).unwrap(),
        device_scope: DeviceScopeBridgeHandle::create(&format!("daw01_test_pipe_ds_{tag}_{pid}")).unwrap(),
        _keep: Box::new((projects, cmd_tx, project_tx, project_recycle_rx, device_tx, device_recycle_rx, phase_tables, decode_rx)),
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
        let until = Instant::now() + Duration::from_secs(5);
        while out.len() < blocks * 2 * N {
            assert!(Instant::now() < until, "進まない");
            let at = self.callback();
            if at != last {
                assert_eq!(at, last + N as u64, "ブロックが欠けた");
                last = at;
                out.extend_from_slice(&self.dev.master_l[..N]);
                out.extend_from_slice(&self.dev.master_r[..N]);
            } else {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        out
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
