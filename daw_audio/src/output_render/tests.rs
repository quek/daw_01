//! デバイスのコールバック 1 回ぶんの検査。先読みするときは本物の worker pool に手を流す。

use std::collections::HashMap;

use common::device_scope_bridge::{DeviceScopeBridgeHandle, MAX_DEVICE_SCOPES};
use common::model::{Song, Track};
use common::protocol::ProjectKey;
use common::song_index::SongIndex;
use common::timing::SongBounds;

use super::*;
use crate::audio_clip_renderer::AudioClipRenderer;
use crate::engine::{
    EngineCommandSender, EngineShared, PlaybackCommand, ProjectDelivery, ProjectRt, ProjectShared, RecordingLanes,
    RtBundle,
};

const SR: u32 = 48_000;
const FRAMES: usize = 256;
const CH: usize = 2;
const KEY: ProjectKey = ProjectKey(1);

struct Rig {
    renderer: OutputRenderer,
    bridge: Arc<AudioBridgeHandle>,
    shared: Arc<SharedState>,
    project: Arc<ProjectShared>,
    buf: Vec<f32>,
    /// コールバックに届いたフレームの通し番号 (本番は `EngineCallback` が数える)。
    device_frame: u64,
    // 生かしておくだけ (落とすと RT 側の受け口が閉じる)。
    _keep: (rtrb::Producer<RtBundle>, rtrb::Producer<ProjectDelivery>),
}

#[allow(clippy::field_reassign_with_default)]
fn rig(tag: &str, ahead: bool) -> Rig {
    let pid = std::process::id();
    let engine = Arc::new(EngineShared::new());
    let (_cmd_tx, cmd_rx) = EngineCommandSender::channel();
    let (mut project_tx, project_rx) = rtrb::RingBuffer::new(8);
    let (project_recycle_tx, project_recycle_rx) = rtrb::RingBuffer::new(8);
    let (mut device_tx, device_rx) = rtrb::RingBuffer::new(4);
    let worker_bridge =
        common::worker_bridge::WorkerBridgeHandle::create(&format!("daw01_test_ahead_wb_{tag}_{pid}")).unwrap();
    let pool = crate::audio_worker::AudioWorkerPool::new(3).unwrap();
    let worker = Arc::new(crate::engine::WorkerRig::new(Some(pool), Vec::new(), 3, worker_bridge));
    device_tx.push(crate::engine::DeviceBundle { worker: Some(worker), sampler: None }).ok().unwrap();
    let (device_recycle_tx, device_recycle_rx) = rtrb::RingBuffer::new(4);
    std::mem::forget((project_recycle_rx, device_tx, device_recycle_rx));
    let local = DeviceRt::new(
        common::process_data::MAX_FRAMES,
        cmd_rx,
        Arc::clone(&engine),
        project_rx,
        project_recycle_tx,
        device_rx,
        device_recycle_tx,
    );
    let bridge = Arc::new(AudioBridgeHandle::create(&format!("daw01_test_ahead_ab_{tag}_{pid}")).unwrap());
    let metrics = Arc::new(MetricsBridgeHandle::create(&format!("daw01_test_ahead_mb_{tag}_{pid}")).unwrap());
    let scope = Arc::new(ScopeBridgeHandle::create(&format!("daw01_test_ahead_sc_{tag}_{pid}")).unwrap());
    let device_scope =
        Arc::new(DeviceScopeBridgeHandle::create(&format!("daw01_test_ahead_ds_{tag}_{pid}")).unwrap());

    // project を 1 つ開く (recv loop の `OpenProject` と同じ手順)。
    let slot = bridge.claim_project_slot(KEY).unwrap();
    let (project, pool_rx, pool_recycle_tx) = ProjectShared::new_with_stretch_rings(KEY, slot);
    let project = Arc::new(project);
    let (mut bundle_tx, bundle_rx) = rtrb::RingBuffer::new(8);
    let (recycle_tx, recycle_rx) = rtrb::RingBuffer::new(8);
    std::mem::forget(recycle_rx);
    let rt = ProjectRt::new(
        common::process_data::MAX_FRAMES,
        Arc::clone(&project),
        bundle_rx,
        recycle_tx,
        pool_rx,
        pool_recycle_tx,
    );
    project_tx.push(ProjectDelivery::Open(Box::new(rt))).ok().unwrap();
    let mut song = Song::default();
    let mut t = Track::default();
    t.id = 1;
    song.tracks.push(t);
    bundle_tx.push(bundle(&Arc::new(song))).ok().unwrap();

    let shared = Arc::new(SharedState::new());
    shared.render_ahead_wanted.store(ahead, Ordering::Release);
    let renderer = OutputRenderer::new(
        local,
        Arc::clone(&shared),
        Arc::clone(&bridge),
        metrics,
        scope,
        device_scope,
        SR,
        CH,
    );
    Rig {
        renderer,
        bridge,
        shared,
        project,
        buf: vec![0.0; FRAMES * CH],
        device_frame: 0,
        _keep: (bundle_tx, project_tx),
    }
}

fn bundle(song: &Arc<Song>) -> RtBundle {
    RtBundle {
        song: Some(Arc::clone(song)),
        song_index: Arc::new(SongIndex::build(song)),
        song_bounds: SongBounds::of(Some(song), SR, &common::tempo_map::TempoMap::from_song(song)),
        tempo_map: Arc::new(common::tempo_map::TempoMap::from_song(song)),
        schedule: Some(
            crate::graph::compile_schedule(
                song,
                &HashMap::new(),
                &crate::graph::LoadingDevices::new(),
                SR,
                FRAMES as u32,
                common::protocol::RenderScope::Mix,
            )
            .unwrap(),
        ),
        reset_song_scoped_state: false,
        input_delay_replacements: Vec::new(),
        scratch_growth: Some(crate::mixer::ScratchGrowth::new(0, song.tracks.len())),
        launcher_growth: Some(crate::launcher::LauncherGrowth::for_song(song)),
        plane: None,
        follower_maps: None,
        plugin_refs: Arc::new(HashMap::new()),
        preview_sequence: None,
        loop_region: common::model::LoopRegion::default(),
        recording_lanes: Arc::new(RecordingLanes::new()),
        chord_audition: Arc::default(),
        audio_clip_renderer: Arc::new(AudioClipRenderer::empty()),
        device_scope_watch: [0; MAX_DEVICE_SCOPES],
        mod_plan: None,
        mod_phase_table: None,
        input_stage: None,
        audio_take: None,
    }
}

impl Rig {
    /// コールバック 1 回。検査は実時間より速く回すので、先読みの手が終わるのを待ってから次へ進む。
    fn cycle(&mut self) {
        let input = InputBlock::new(&[], 0, self.buf.len() / CH, Default::default(), self.device_frame);
        self.renderer.render(&mut self.buf, input);
        self.device_frame += FRAMES as u64;
        std::thread::sleep(std::time::Duration::from_micros(300));
    }

    fn published_playhead(&self) -> u64 {
        self.bridge.find_project(KEY).unwrap().playhead_samples()
    }

    fn play(&self) {
        self.project.metronome_enabled.store(true, Ordering::Release);
        self.project.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    }

    fn stop(&self) {
        self.project.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
    }
}

/// デバイスへ渡した音の中の 2 拍目のクリック (曲の位置 24000) と、そのコールバックの直後に publish された再生位置の
/// ずれ (= 再生位置 − そのコールバックの末尾が曲のどこか)。聞こえている音と再生位置が揃っていれば先読みの有無で同じ。
fn second_click_offset(ahead: bool) -> i64 {
    let mut r = rig(if ahead { "pos_on" } else { "pos_off" }, ahead);
    for _ in 0..4 {
        r.cycle();
    }
    r.play();
    // 渡した音を並べる (L だけ)。クリックの頭 = 1000 サンプル以上の無音の後の最初の非ゼロ。
    let mut silent_run = usize::MAX;
    let mut onsets = Vec::new();
    for k in 0..200 {
        r.cycle();
        let published = r.published_playhead();
        for (i, f) in r.buf.as_chunks::<CH>().0.iter().enumerate() {
            if f[0].abs() > 1e-6 {
                if silent_run >= 1000 {
                    onsets.push((k * FRAMES + i, k, published));
                }
                silent_run = 0;
            } else {
                silent_run = silent_run.saturating_add(1);
            }
        }
    }
    assert!(onsets.len() >= 2, "1 拍目と 2 拍目のクリックが鳴る: {onsets:?}");
    let (o0, _, _) = onsets[0];
    let (o1, k1, published) = onsets[1];
    assert_eq!(o1 - o0, 24_000, "120 BPM の 1 拍 = 24000 サンプル間隔で渡る");
    // コールバック k1 の末尾は曲の位置 24000 + ((k1 + 1) × FRAMES − o1)。
    let end_of_callback = 24_000 + ((k1 + 1) * FRAMES - o1) as i64;
    published as i64 - end_of_callback
}

/// 先読みしても、publish する再生位置 (GUI の表示・映像・MIDI 録音の位置合わせの元) は今デバイスへ渡している音の位置と
/// 一致する (先読みしないときと同じ)。
#[test]
fn 先読みしても再生位置は渡している音と揃う() {
    let off = second_click_offset(false);
    let on = second_click_offset(true);
    assert!((0..=2).contains(&off), "先読みしないとき再生位置はコールバックの末尾 (クリックの立ち上がりの丸め込み): {off}");
    assert_eq!(on, off, "先読みでもずれない (出すブロックの位置を publish している)");
}

/// 先読みは再生中に切り替えても音も位置も途切れない (溜めてある分から順に出す)。
#[test]
fn 先読みは再生中に切り替えても位置が跳ばない() {
    let mut r = rig("switch", false);
    for _ in 0..4 {
        r.cycle();
    }
    r.play();
    for _ in 0..4 {
        r.cycle();
    }
    let mut last = r.published_playhead();
    for ahead in [true, false, true] {
        r.shared.render_ahead_wanted.store(ahead, Ordering::Release);
        for _ in 0..20 {
            r.cycle();
            let now = r.published_playhead();
            assert_eq!(now, last + FRAMES as u64, "先読み {ahead} へ替えた");
            last = now;
        }
    }
}

/// 止めたら描き溜めを捨て、聞こえていた所のすぐ後で止まる (先に計画した位置まで進まない)。seek も同じで、
/// 次に聞こえるのは飛び先から。
#[test]
fn 先読み中の停止と_seek_は聞こえている位置で効く() {
    let mut r = rig("stop", true);
    for _ in 0..4 {
        r.cycle();
    }
    r.play();
    for _ in 0..60 {
        r.cycle();
    }
    let heard = r.published_playhead();
    assert!(r.project.playhead.load(Ordering::Acquire) > heard + 4 * FRAMES as u64, "前提: 先まで描き溜めている");
    r.stop();
    for _ in 0..8 {
        r.cycle();
    }
    assert_eq!(r.published_playhead(), heard + FRAMES as u64, "fade-out の 1 ブロックだけ進んで止まる");
    assert_eq!(r.project.playhead.load(Ordering::Acquire), heard + FRAMES as u64);

    r.play();
    for _ in 0..60 {
        r.cycle();
    }
    r.project.pending_seek.store(1_000_000, Ordering::Release);
    let mut seen = Vec::new();
    for _ in 0..60 {
        r.cycle();
        seen.push(r.published_playhead());
    }
    let first = seen.iter().position(|&p| p >= 1_000_000).expect("飛ばない");
    assert_eq!(seen[first], 1_000_000 + FRAMES as u64, "飛び先の頭から聞こえる");
    assert!(seen[first..].windows(2).all(|w| w[1] == w[0] + FRAMES as u64), "飛んだ後は途切れない: {seen:?}");
}

/// コールバックは、先読みの有無・切り替え・停止と再開を含めて確保も解放もしない
/// (`cargo test -p daw_audio --features rt-assert`)。
#[cfg(feature = "rt-assert")]
#[test]
fn コールバックは確保しない() {
    let mut r = rig("rt", true);
    // 初回の便の取り込みなどの温まりは検査の外。
    for _ in 0..8 {
        r.cycle();
    }
    r.play();
    for _ in 0..8 {
        r.cycle();
    }
    assert_no_alloc::assert_no_alloc(|| {
        for ahead in [true, false, true] {
            r.shared.render_ahead_wanted.store(ahead, Ordering::Release);
            for _ in 0..50 {
                r.cycle();
            }
            r.stop();
            for _ in 0..8 {
                r.cycle();
            }
            r.play();
        }
    });
}
