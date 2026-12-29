//! 配線の形 → 積む op の並びと、遅らせる量。描いた音で確かめるのは `export::tests::latency`。

use super::*;
use crate::graph::delay_line::Delay;
use crate::graph::native::ScMode;
use crate::graph::program::KeyTo;
use crate::graph::render_graph::Step;
use super::tail::{DeviceTails, Ring, song_ring};
use common::model::{
    AudioTap, AutomationLane, AutomationTarget, AuxInputRoute, AuxOutputRoute, Device, EqBand, EqParam, FollowerConfig,
    MasterLimiterParam, ModRouting, ModSource, ModSourceKind, NativeDevice, NativeKind, NativeParamId, Parallel, ParallelChain,
    PluginInstance, Polarity, Send, SendMode, TapPoint, TapSource, Track,
};
use common::plugin_format::PluginFormat;
use common::port_config::PortConfig;
use common::protocol::TailLength;

const SR: u32 = 48_000;

const FX: PortConfig = PortConfig {
    has_note_input: false,
    has_note_output: false,
    has_audio_output: true,
    has_audio_input: true,
    has_video_input: false,
    has_video_output: false,
};
const SYNTH: PortConfig = PortConfig { has_note_input: true, has_audio_input: false, ..FX };

fn track(id: u32, f: impl FnOnce(&mut Track)) -> Track {
    let mut t = Track { id, ..Track::default() };
    f(&mut t);
    t
}

fn child(id: u32, parent: u32) -> Track {
    track(id, |t| t.parent_group_id = Some(parent))
}

fn song(tracks: Vec<Track>) -> Song {
    Song { tracks, ..Song::default() }
}

fn plugin(id: u64, ports: PortConfig) -> PluginInstance {
    PluginInstance { id, ..PluginInstance::with_ports(format!("test.{id}"), PluginFormat::Clap, ports) }
}

fn fx(id: u64) -> Device {
    Device::Plugin(plugin(id, FX))
}

/// main (`routes[0]`) と aux 出力をトラックへ流す楽器。
fn multi_out(id: u64, routes: &[Option<u32>]) -> Device {
    let aux_outputs = routes.iter().map(|r| r.map(AuxOutputRoute::to_track)).collect();
    Device::Plugin(PluginInstance { aux_outputs, ..plugin(id, SYNTH) })
}

/// 空の chain を並べた Parallel。
fn parallel(id: u64, chains: &[u64]) -> Parallel {
    let chains = chains.iter().map(|&id| ParallelChain { id, ..ParallelChain::new("c") }).collect();
    Parallel { id, chains, ..Parallel::new() }
}

/// 鍵 (サイドチェイン) を読む device の種類。配線の規則は同じなので、鍵のテストは両方で回す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Consumer {
    Plugin,
    Native,
}

const CONSUMERS: [Consumer; 2] = [Consumer::Plugin, Consumer::Native];

fn consumer(kind: Consumer, id: u64, tap: AudioTap) -> Device {
    let aux_input = Some(AuxInputRoute { tap });
    match kind {
        Consumer::Plugin => Device::Plugin(PluginInstance { aux_inputs: vec![aux_input], ..plugin(id, FX) }),
        Consumer::Native => Device::Native(NativeDevice { aux_input, ..NativeDevice::new_added(NativeKind::Comp, id, 1) }),
    }
}

fn send(id: u32, dest_track_id: u32, mode: SendMode) -> Send {
    Send { id, dest_track_id, gain: 1.0, mode, enabled: true }
}

fn compile(song: &Song) -> Schedule {
    compile_late(song, &DeviceLatencies::new())
}

fn compile_late(song: &Song, latencies: &DeviceLatencies) -> Schedule {
    compile_schedule(song, latencies, &LoadingDevices::new(), SR, RenderScope::Mix).expect("compile")
}

fn position(s: &Schedule, what: &str, pred: impl Fn(&NodeOp) -> bool) -> usize {
    s.nodes.iter().position(pred).unwrap_or_else(|| panic!("{what} が無い: {:?}", s.nodes))
}

fn head(s: &Schedule, track: u32) -> usize {
    position(s, "頭の区間", |op| matches!(op, NodeOp::ProcessTrack { track_idx } if *track_idx == track))
}

fn tail(s: &Schedule, track: u32) -> usize {
    position(s, "後ろの区間", |op| matches!(op, NodeOp::ProcessGroupFx { track_idx } if *track_idx == track))
}

fn frames(delay: Option<Delay>) -> u32 {
    delay.map_or(0, |d| d.frames)
}

/// `dst` を空にして合流する op の位置と、合流するトラックごとの (index, 遅らせる量)。
fn mixed(s: &Schedule, dst: BufRef) -> (usize, Vec<(u32, u32)>) {
    let at = position(s, "合流", |op| matches!(op, NodeOp::Mix { dst: d, .. } if *d == dst));
    let NodeOp::Mix { srcs, .. } = &s.nodes[at] else { unreachable!() };
    (at, srcs.iter().map(|&(t, delay)| (t, frames(delay))).collect())
}

/// `src` を、`owner` の device `id` の鍵として届ける op の位置。
fn key_position(s: &Schedule, src: BufRef, owner: u32, id: u64) -> Option<usize> {
    let program = if owner == MASTER_OWNER { &s.master_program } else { &s.track_programs[owner as usize] };
    let to_device = |to| match to {
        KeyTo::Plugin { device_id, port } => (device_id, port) == (id, 0),
        KeyTo::Native { slot } => {
            let ns = &program.natives[slot as usize];
            ns.device_id == id && ns.sc_mode == ScMode::Staged && ns.sc.is_some()
        }
    };
    s.nodes.iter().position(|op| matches!(*op, NodeOp::Key { src: from, owner: o, to, .. } if (from, o) == (src, owner) && to_device(to)))
}

/// パラアウトの (plugin, port, 送り先のトラック) を積んだ順に。
fn paraouts(s: &Schedule) -> Vec<(u64, u8, u32)> {
    let tap = |op: &NodeOp| match *op {
        NodeOp::ParallelOutTap { device_id, port, dst_track, .. } => Some((device_id, port, dst_track)),
        _ => None,
    };
    s.nodes.iter().filter_map(tap).collect()
}

/// `ops` が鳴らす device を順に。
fn played(ops: &[ChainOp]) -> Vec<u64> {
    let device = |op: &ChainOp| match *op {
        ChainOp::Plugin { device_id, .. } | ChainOp::Native { device_id, .. } => Some(device_id),
        _ => None,
    };
    ops.iter().filter_map(device).collect()
}

// ---- 合流 ----

#[test]
fn empty_song_compiles_to_master_only_mix() {
    let s = compile(&Song::default());
    assert_eq!(s.nodes.len(), 1);
    assert_eq!(mixed(&s, BufRef::Master), (0, vec![]));
}

#[test]
fn flat_audio_tracks_emit_process_then_mix() {
    let s = compile(&song(vec![track(1, |_| {}), track(2, |_| {})]));
    assert_eq!(s.nodes.len(), 3);
    let (mix, srcs) = mixed(&s, BufRef::Master);
    assert_eq!(srcs, [(0, 0), (1, 0)]);
    assert!(head(&s, 0) < mix && head(&s, 1) < mix);
}

/// 子を持つトラックはそれだけで group になり、自分のクリップは鳴らさない。子は group のバスへ畳まれ、master へは
/// group だけが行く。
#[test]
fn group_with_children_compiles_to_two_phase_mix() {
    let s = compile(&song(vec![track(1, |_| {}), child(2, 1), child(3, 1), track(4, |_| {})]));
    assert!(!s.nodes.iter().any(|op| matches!(op, NodeOp::ProcessTrack { track_idx: 0 })));
    let (join, children) = mixed(&s, BufRef::TrackScratch(0));
    assert_eq!(children, [(1, 0), (2, 0)]);
    assert!(head(&s, 1) < join && head(&s, 2) < join && join < tail(&s, 0));
    let (mix, srcs) = mixed(&s, BufRef::Master);
    assert_eq!(srcs, [(0, 0), (3, 0)]);
    assert!(tail(&s, 0) < mix && head(&s, 3) < mix);
}

#[test]
fn nested_groups_emit_inner_group_before_outer() {
    let s = compile(&song(vec![track(1, |_| {}), child(2, 1), child(3, 2)]));
    let (inner, outer) = (mixed(&s, BufRef::TrackScratch(1)).0, mixed(&s, BufRef::TrackScratch(0)).0);
    assert!(head(&s, 2) < inner && inner < tail(&s, 1) && tail(&s, 1) < outer);
}

/// 親・send・鍵のどれで輪を作っても描けない。
#[test]
fn routing_loops_are_rejected() {
    let pair = |f: &dyn Fn(&mut Track, u32)| song(vec![track(1, |t| f(t, 2)), track(2, |t| f(t, 1))]);
    let mut cases = vec![
        ("親", pair(&|t, other| t.parent_group_id = Some(other))),
        ("send", pair(&|t, other| t.sends = vec![send(1, other, SendMode::PostFader)])),
        ("自分への send", song(vec![track(1, |t| t.sends = vec![send(1, 1, SendMode::PostFader)])])),
    ];
    for kind in CONSUMERS {
        let key = |t: &mut Track, other| t.devices = vec![consumer(kind, u64::from(t.id) + 10, AudioTap::post_fader(other))];
        cases.push(("鍵", pair(&key)));
    }
    for (what, song) in cases {
        assert_eq!(compile_schedule_for_test(&song, SR).err(), Some(GraphError::Cycle), "{what}");
    }
}

#[test]
fn parent_pointing_to_unknown_track_is_rejected() {
    assert_eq!(compile_schedule_for_test(&song(vec![child(1, 99)]), SR).err(), Some(GraphError::DanglingReference(99)));
}

// ---- 遅れ ----

/// r.md #39: `master_latency_samples` は master の **出力** に現れる遅れなので、どの経路で入った遅れも拾う。
#[test]
fn master_latency_samples_covers_every_path_to_the_output() {
    let lat = DeviceLatencies::from([(10, 64), (20, 100), (90, 2048)]);
    let late = |id| track(id, |t| t.devices = vec![fx(20)]);
    let sender = track(1, |t| t.sends = vec![send(1, 2, SendMode::PostFader)]);
    let kit = track(1, |t| t.devices = vec![multi_out(10, &[Some(2)])]);
    let mut limited = song(vec![track(1, |_| {})]);
    limited.master_limiter.on = true;
    let look = limiter_lookahead_samples(SR);
    assert_eq!(look, 240, "5 ms");
    let through_master = |tracks| Song { master_fx_chain: vec![fx(90)], ..song(tracks) };
    for (what, song, want) in [
        ("遅れの無い曲", song(vec![track(1, |_| {})]), 0),
        ("並んだトラック", song(vec![track(1, |_| {}), late(2)]), 100),
        ("group の子", song(vec![track(1, |_| {}), Track { parent_group_id: Some(1), ..late(2) }]), 100),
        ("send の先", song(vec![sender, late(2)]), 100),
        ("パラアウトの先 (楽器の遅れも乗る)", song(vec![kit, late(2)]), 64 + 100),
        ("master fx", through_master(vec![track(1, |_| {})]), 2048),
        ("トラックと master fx は直列", through_master(vec![late(1), track(2, |_| {})]), 100 + 2048),
        ("master の Limiter の先読み", limited, look),
    ] {
        assert_eq!(compile_late(&song, &lat).master_latency_samples, want, "{what}");
    }
}

/// r.md #129 §15.3 T8: Limiter の遅延は compile 時に焼く。静的に OFF でも On のレーン (や変調) があれば
/// 遅延を焼き、PDC の会計 (`master_latency_samples`) と DSP (`master_limiter_latency`) が同じ値を見る
/// (以前は On をオートメーションすると遅延と会計が食い違った = §18-G)。
#[test]
fn master_limiter_latency_is_baked_from_the_static_on_or_an_on_lane() {
    let on = AutomationTarget::MasterLimiter(MasterLimiterParam::On);
    let baked = |edit: &dyn Fn(&mut Song)| {
        let mut song = song(vec![track(1, |_| {})]);
        edit(&mut song);
        let s = compile(&song);
        (s.master_limiter_latency, s.master_latency_samples)
    };
    let (off, look) = ((false, 0), (true, limiter_lookahead_samples(SR)));
    let lane = |enabled| AutomationLane { enabled, ..AutomationLane::new(on.clone(), 0.0) };
    let routing =
        ModRouting { id: 1, target: on.clone(), source_id: 3, depth: 1.0, polarity: Polarity::Unipolar, enabled: true };
    assert_eq!(baked(&|_| {}), off, "静的 OFF・レーン無し");
    assert_eq!(baked(&|s| s.song_lanes = vec![lane(true)]), look, "On レーン");
    assert_eq!(baked(&|s| s.song_lanes = vec![lane(false)]), off, "無効なレーンは数えない");
    assert_eq!(baked(&|s| s.song_mod_routings = vec![routing.clone()]), look, "On への変調");
}

/// `RenderScope` の段の有無は schedule の形に焼く: `Mix` だけが master の段 (fx chain / Limiter の遅延) を持ち、
/// トラックのフェーダーを持ち、`Sources` だけがトラックの fx を外す。master の段を通さない scope は master fx と
/// Limiter の遅延を出力遅延に数えない (bounce の書き出し窓がずれない)。
#[test]
fn render_scope_shapes_the_master_stage_and_track_faders() {
    let lat = DeviceLatencies::from([(20, 512), (90, 2048)]);
    let mut song = Song { master_fx_chain: vec![fx(90)], ..song(vec![track(1, |t| t.devices = vec![fx(20)])]) };
    song.master_limiter.on = true;
    let look = limiter_lookahead_samples(SR);
    let shape = |scope| {
        let s = compile_schedule(&song, &lat, &LoadingDevices::new(), SR, scope).unwrap();
        (s.master_stage, played(&s.master_program.ops).len(), s.master_limiter_latency, s.master_latency_samples, s.track_programs[0].fader)
    };
    assert_eq!(shape(RenderScope::Mix), (true, 1, true, 512 + 2048 + look, true));
    assert_eq!(shape(RenderScope::PostFx), (false, 0, false, 512, false), "PostFx 点まで (fx は数え、フェーダーは掛けない)");
    assert_eq!(shape(RenderScope::Sources { through_instrument: false }), (false, 0, false, 0, false), "音声入力を持つ fx も数えない");
}

/// 合流は一番遅い道に揃える: 早い側だけを、差のぶん遅らせる。
#[test]
fn a_join_delays_only_the_earlier_paths() {
    let lat = DeviceLatencies::from([(10, 100), (30, 40)]);
    let sends = |t: &mut Track| t.sends = vec![send(1, 3, SendMode::PostFader)];
    let s = compile_late(
        &song(vec![
            track(1, |t| {
                t.devices = vec![fx(10)];
                sends(t);
            }),
            track(2, sends),
            track(3, |t| t.devices = vec![fx(30)]),
        ]),
        &lat,
    );
    let sent = |op: &NodeOp| match *op {
        NodeOp::MixSend { src_track_idx, delay, .. } => Some((src_track_idx, frames(delay))),
        _ => None,
    };
    assert_eq!(s.nodes.iter().filter_map(sent).collect::<Vec<_>>(), [(0, 0), (1, 100)], "リターンは遅い送り元に揃える");
    assert_eq!(mixed(&s, BufRef::Master).1, [(0, 40), (1, 140), (2, 0)], "原音はリターンの出口に揃える");
}

/// r.md #105: bypass 中の device は鳴らさないので、申告した遅れを数えず、鍵も届けない。
#[test]
fn bypassed_device_is_excluded_from_pdc_and_sidechain_taps() {
    let lat = DeviceLatencies::from([(20, 2048)]);
    let key = consumer(Consumer::Plugin, 77, AudioTap::post_fader(1));
    let mut song = song(vec![track(1, |_| {}), track(2, |t| t.devices = vec![fx(20)]), track(3, |t| t.devices = vec![key])]);
    let shape = |song: &Song| {
        let s = compile_late(song, &lat);
        (s.master_latency_samples, key_position(&s, BufRef::TrackScratch(0), 2, 77).is_some())
    };
    assert_eq!(shape(&song), (2048, true));
    for t in &mut song.tracks[1..] {
        t.devices[0].set_bypassed(true);
    }
    assert_eq!(shape(&song), (0, false));
}

// ---- 鍵 (サイドチェイン) ----

/// tap の 3 つの点は、それぞれの器を読む。
#[test]
fn each_tap_point_reads_its_own_buffer() {
    for (point, src) in [
        (TapPoint::PostFader, BufRef::TrackScratch(0)),
        (TapPoint::PostFx, BufRef::PreFaderScratch(0)),
        (TapPoint::PreFx, BufRef::PreFxScratch(0)),
    ] {
        let key = consumer(Consumer::Plugin, 77, AudioTap::new(TapSource::Track(1), point));
        let s = compile(&song(vec![track(1, |_| {}), track(2, |t| t.devices = vec![key])]));
        assert!(key_position(&s, src, 1, 77).is_some(), "{point:?}: {:?}", s.nodes);
    }
}

/// 鍵は、読み元を鳴らした後、受ける区間を鳴らす前に届ける (受けるトラックが先に並んでいても、読み元が chain でも)。
#[test]
fn a_key_is_delivered_between_its_source_and_its_destination() {
    for kind in CONSUMERS {
        for (tap, src) in [
            (AudioTap::post_fader(1), BufRef::TrackScratch(1)),
            (AudioTap::new(TapSource::Chain(11), TapPoint::PostFader), BufRef::ChainPostFader { owner: 1, slot: 0 }),
        ] {
            let s = compile(&Song {
                master_fx_chain: vec![consumer(kind, 900, tap)],
                ..song(vec![
                    track(2, |t| t.devices = vec![consumer(kind, 77, tap)]),
                    track(1, |t| t.devices = vec![Device::Parallel(parallel(10, &[11]))]),
                ])
            });
            let key = |owner, id| key_position(&s, src, owner, id).unwrap_or_else(|| panic!("{kind:?} {id}: {:?}", s.nodes));
            assert!(head(&s, 1) < key(0, 77) && key(0, 77) < head(&s, 0), "{kind:?}: {:?}", s.nodes);
            assert!(head(&s, 1) < key(MASTER_OWNER, 900), "{kind:?}: {:?}", s.nodes);
        }
    }
}

/// 鍵を受ける device は鍵の音に揃い、その遅れは受けたトラックの出口にも乗る。受けるのが leaf でも、バスでも、楽器兼 group の
/// 楽器の段でも同じ (1 ブロック待たない)。
#[test]
fn a_key_takes_its_source_latency_into_the_destination() {
    let lat = DeviceLatencies::from([(10, 100), (25, 50)]);
    for kind in CONSUMERS {
        let dest = || vec![consumer(kind, 20, AudioTap::post_fader(1)), fx(25)];
        let kit = || [dest(), vec![multi_out(7, &[None, Some(3)])]].concat();
        for (what, devices, part) in [("leaf", dest(), None), ("バス", dest(), Some(2)), ("楽器の段", kit(), Some(2))] {
            let s = compile_late(
                &song(vec![
                    track(1, |t| t.devices = vec![fx(10)]),
                    track(2, |t| t.devices = devices),
                    track(3, |t| t.parent_group_id = part),
                ]),
                &lat,
            );
            assert_eq!(s.tap_latency.devices[&20], 100, "{kind:?} {what}");
            assert_eq!(s.tap_latency.tracks[..2], [100, 150], "{kind:?} {what}");
            assert_eq!(mixed(&s, BufRef::Master).1[..2], [(0, 50), (1, 0)], "{kind:?} {what}");
        }
    }
}

/// Pre-FX の点は楽器の直後なので、そこを読む鍵は楽器の遅れだけを数える。バスはノートを受けないので、楽器を挿してあっても
/// チェーンの頭 (合流した音)。
#[test]
fn pre_fx_tap_sits_after_the_instrument_and_counts_only_its_latency() {
    let lat = DeviceLatencies::from([(10, 100), (11, 40)]);
    let key = consumer(Consumer::Native, 20, AudioTap::new(TapSource::Track(1), TapPoint::PreFx));
    let mut song = song(vec![
        track(1, |t| t.devices = vec![Device::Plugin(plugin(10, SYNTH)), fx(11)]),
        track(2, |t| t.devices = vec![key]),
    ]);
    let shape = |song: &Song| {
        let s = compile_late(song, &lat);
        let p = &s.track_programs[0];
        (played(&p.ops[..p.pre_fx_op]), s.tap_latency.devices[&20])
    };
    assert_eq!(shape(&song), (vec![10], 100));
    song.tracks.push(child(3, 1));
    assert_eq!(shape(&song), (vec![], 0));
}

/// 自トラックの Pre-FX や同じトラックの chain を読む鍵は、program の中で、受ける device の手前に届ける (トラックの依存辺には
/// ならない)。自トラックの出口は受ける device の下流なので読まない。
#[test]
fn a_key_from_the_same_track_stays_inside_the_program() {
    for kind in CONSUMERS {
        for (source, point, src) in [
            (TapSource::Track(1), TapPoint::PreFx, Some(BufRef::PreFxScratch(0))),
            (TapSource::Chain(11), TapPoint::PostFx, Some(BufRef::ChainPostFx { owner: 0, slot: 0 })),
            (TapSource::Track(1), TapPoint::PostFx, None),
        ] {
            let mut split = parallel(10, &[11, 12]);
            split.chains[1].devices = vec![consumer(kind, 77, AudioTap::new(source, point))];
            let s = compile(&song(vec![track(1, |t| t.devices = vec![fx(5), Device::Parallel(split)])]));
            assert!(!s.nodes.iter().any(|op| matches!(op, NodeOp::Key { .. })), "{kind:?} {point:?}: {:?}", s.nodes);
            let ops = &s.track_programs[0].ops;
            let key = ops.iter().enumerate().find_map(|(i, op)| Some((i, op.tap()?)));
            assert_eq!(key.map(|(_, src)| src), src, "{kind:?} {point:?}");
            if let Some((at, _)) = key {
                assert_eq!((played(&ops[..at]), played(&ops[at..])), (vec![5], vec![77]), "{kind:?} {point:?}");
            }
        }
    }
}

/// 前のブロックの音を読むのは、先に鳴らしようのない所を読む鍵だけ: master の chain と、自分の楽器のパラアウトを受けている
/// トラック。ブロックを跨いで残る program の中の器は先頭で、トラックの出口は末尾で読む (`Wires::settle`)。
#[test]
fn only_sources_that_cannot_play_first_are_read_from_the_previous_block() {
    for kind in CONSUMERS {
        let key = |source| consumer(kind, 20, AudioTap::new(source, TapPoint::PostFader));
        let s = compile(&Song {
            master_fx_chain: vec![Device::Parallel(parallel(60, &[61]))],
            ..song(vec![track(1, |t| t.devices = vec![key(TapSource::Chain(61))])])
        });
        assert_eq!(key_position(&s, BufRef::ChainPostFader { owner: MASTER_OWNER, slot: 0 }, 0, 20), Some(0), "{kind:?}");

        let kit = vec![multi_out(10, &[None, Some(2)]), key(TapSource::Track(2))];
        let s = compile(&song(vec![track(1, |t| t.devices = kit), track(2, |_| {})]));
        assert!(head(&s, 0) < tail(&s, 1), "鳴らす音 (パラアウト) は同じブロックで読む");
        assert_eq!(key_position(&s, BufRef::TrackScratch(1), 0, 20), Some(s.nodes.len() - 1), "{kind:?}: {:?}", s.nodes);
    }
}

/// r.md #129 T4: 内蔵の consumer が「処理しうるか」は `can_activate` (静的に ON、または On のレーン / 変調がある)。
/// bypass 中で On レーンの無い Comp は依存辺にも鍵にも数えない = 循環しない。On レーンがあれば処理しうるので数える
/// (レーンで ON になった瞬間から外部 SC で検出する)。
#[test]
fn a_bypassed_native_consumer_counts_only_when_it_can_activate() {
    let mut off = consumer(Consumer::Native, 12, AudioTap::post_fader(1));
    off.set_bypassed(true);
    let mut song = song(vec![
        track(1, |t| t.devices = vec![consumer(Consumer::Native, 11, AudioTap::post_fader(2))]),
        track(2, |t| t.devices = vec![off]),
    ]);
    let s = compile_schedule_for_test(&song, SR).expect("bypass 中の配線は循環しない");
    assert!(key_position(&s, BufRef::TrackScratch(0), 1, 12).is_none());
    assert!(key_position(&s, BufRef::TrackScratch(1), 0, 11).is_some());
    let on = AutomationTarget::NativeParam { device_id: 12, param: NativeParamId::On(NativeKind::Comp) };
    song.tracks[1].automation_lanes = vec![AutomationLane::new(on, 1.0)];
    assert_eq!(compile_schedule_for_test(&song, SR).err(), Some(GraphError::Cycle));
}

/// 居ないトラックを読む鍵は届けず、曲全体は描ける (編集の途中の配線で全体を黙らせない)。内蔵 device は自分の入力で検出する。
#[test]
fn sidechain_with_dangling_source_track_is_skipped() {
    for kind in CONSUMERS {
        let s = compile(&song(vec![track(1, |t| t.devices = vec![consumer(kind, 11, AudioTap::post_fader(99))])]));
        assert!(!s.nodes.iter().any(|op| matches!(op, NodeOp::Key { .. })), "{kind:?}: {:?}", s.nodes);
        assert!(s.track_programs[0].natives.iter().all(|ns| ns.sc_mode == ScMode::None));
    }
}

// ---- send ----

/// リターンの器を空にした後、FX を掛ける前に、post / pre fader の音を足す。原音もリターンも master へ行く。
#[test]
fn send_emits_mixsend_into_return_bus_after_clear_before_group_fx() {
    let sends = vec![send(11, 2, SendMode::PostFader), send(12, 2, SendMode::PreFader)];
    let s = compile(&song(vec![track(1, |t| t.sends = sends), track(2, |_| {})]));
    let (clear, children) = mixed(&s, BufRef::TrackScratch(1));
    assert!(children.is_empty());
    for (id, from) in [(11, SendMode::PostFader), (12, SendMode::PreFader)] {
        let sent = position(&s, "send", |op| {
            matches!(op, NodeOp::MixSend { src_track_idx: 0, mode, dst: 1, send_id, .. } if (*mode, *send_id) == (from, id))
        });
        assert!(head(&s, 0) < sent && clear < sent && sent < tail(&s, 1), "{:?}", s.nodes);
    }
    assert_eq!(mixed(&s, BufRef::Master).1, [(0, 0), (1, 0)]);
}

#[test]
fn send_to_dangling_dest_is_skipped() {
    let s = compile(&song(vec![track(1, |t| t.sends = vec![send(1, 99, SendMode::PostFader)])]));
    assert!(!s.nodes.iter().any(|op| matches!(op, NodeOp::MixSend { .. })), "{:?}", s.nodes);
    assert_eq!(s.track_programs[0].role, TrackRole::Leaf);
}

// ---- パラアウト (docs/plan_paraout.md) ----

/// 全部子: main も aux も子へ流す楽器兼 group。自分の音は残らないので器を空にして子だけを足し、楽器の後ろの FX は合流の後に
/// 掛ける。子が親の楽器を読んでも輪にはならない。
#[test]
fn paraout_all_children_clears_main_and_taps_every_port() {
    let kit = vec![multi_out(10, &[Some(2), Some(3)]), fx(11)];
    let s = compile(&song(vec![track(1, |t| t.devices = kit), child(2, 1), child(3, 1)]));
    assert_eq!(paraouts(&s), [(10, 0, 1), (10, 1, 2)]);
    let (join, children) = mixed(&s, BufRef::TrackScratch(0));
    assert_eq!(children, [(1, 0), (2, 0)]);
    for part in [1, 2] {
        assert!(head(&s, 0) < tail(&s, part) && tail(&s, part) < join, "{:?}", s.nodes);
    }
    assert!(join < tail(&s, 0));
    let p = &s.track_programs[0];
    assert_eq!((p.role, played(&p.ops[..p.head_end]), played(&p.ops[p.head_end..])), (TrackRole::GroupWithInstrument, vec![10], vec![11]));
}

/// 子でないトラックへ流すパラアウト: 出す側は leaf のまま、受ける側がバスになる。受けた音には楽器の遅れが乗っているので、master で
/// 二重に遅らせない。
#[test]
fn paraout_independent_dest_keeps_source_a_leaf() {
    let lat = DeviceLatencies::from([(10, 100)]);
    let kit = vec![multi_out(10, &[Some(4)])];
    let s = compile_late(&song(vec![track(1, |t| t.devices = kit), track(4, |_| {}), track(5, |_| {})]), &lat);
    assert_eq!(s.track_programs.iter().map(|p| p.role).collect::<Vec<_>>(), [TrackRole::Leaf, TrackRole::Bus, TrackRole::Leaf]);
    assert_eq!(paraouts(&s), [(10, 0, 1)]);
    assert!(head(&s, 0) < tail(&s, 1));
    assert_eq!(mixed(&s, BufRef::Master).1, [(0, 0), (1, 0), (2, 100)]);
}

/// 楽器兼 group: main は親に残り (キック)、子 (スネア) の FX の遅れに、main とほかの子を揃える。
#[test]
fn paraout_instrument_bus_pdc_aligns_main_and_children() {
    let lat = DeviceLatencies::from([(20, 100)]);
    let kit = vec![multi_out(10, &[None, Some(2), Some(3)])];
    let snare = Track { devices: vec![fx(20)], ..child(2, 1) };
    let s = compile_late(&song(vec![track(1, |t| t.devices = kit), snare, child(3, 1)]), &lat);
    let joined = s.nodes.iter().find_map(|op| match op {
        NodeOp::MixAdditive { srcs, dst: 0, own } => Some((frames(*own), srcs.iter().map(|&(t, d)| (t, frames(d))).collect::<Vec<_>>())),
        _ => None,
    });
    assert_eq!(joined, Some((100, vec![(1, 0), (2, 100)])), "{:?}", s.nodes);
}

// ---- r.md #129: 内蔵 device ----

/// T13: v38 の strip を持つ旧形式の fixture を読み込むと、組み込みが旧 strip と同じ位置で鳴る: 通常トラックは device 列の末尾
/// (Comp → EQ)、楽器兼 group は合流した後の区間、master は先頭 (Bus Comp → Tone EQ)。Limiter の遅延を焼くかは旧 `limiter.on` と一致する。
#[test]
fn v38_fixture_compiles_builtins_where_the_old_strip_ran() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../common/tests/fixtures/v38_strips.daw");
    let song = common::project::load_project(&path).expect("v38 fixture").song;
    let s = compile(&song);
    let builtins = |devices: &[Device]| -> Vec<u64> {
        devices.iter().filter_map(Device::as_native).filter(|n| n.builtin).map(|n| n.id).collect()
    };
    let kinds = |p: &ChainProgram| p.natives.iter().map(|ns| ns.dsp.kind()).collect::<Vec<_>>();
    for (t, p) in song.tracks.iter().zip(&s.track_programs) {
        assert_eq!(kinds(p), [NativeKind::Comp, NativeKind::Eq], "track {}", t.name);
        assert!(played(&p.ops).ends_with(&builtins(&t.devices)), "track {}", t.name);
        if t.name == "GWI" {
            assert_eq!(p.role, TrackRole::GroupWithInstrument);
            assert!(played(&p.ops[p.head_end..]).ends_with(&builtins(&t.devices)), "合流した後の区間");
        }
    }
    let master = played(&s.master_program.ops);
    assert_eq!(kinds(&s.master_program), [NativeKind::BusComp, NativeKind::ToneEq]);
    assert!(master.starts_with(&builtins(&song.master_fx_chain)));
    assert!(master.len() > 2, "組み込みの後ろに旧 fx chain: {master:?}");
    assert!(song.master_limiter.on, "fixture の旧 master strip は limiter ON");
    assert_eq!((s.master_limiter_latency, s.master_latency_samples), (true, limiter_lookahead_samples(SR)));
}

/// T15: pre-fader send の無い group でも、PostFx を読む鍵には、この buffer の group の device 列を通った音が届く (§18-C)。
#[test]
fn a_post_fx_tap_on_a_group_reads_this_buffers_chain_output() {
    let mut eq = NativeDevice::new_added(NativeKind::Eq, 11, 1);
    eq.set_param(NativeParamId::Eq { band: EqBand::Hmf, param: EqParam::Gain }, 9.0);
    let key = consumer(Consumer::Native, 40, AudioTap::new(TapSource::Track(2), TapPoint::PostFx));
    let song = song(vec![track(2, |t| t.devices = vec![Device::Native(eq)]), child(3, 2), track(1, |t| t.devices = vec![key])]);
    let mut s = compile(&song);
    assert_eq!([0, 1].map(|i: usize| s.track_programs[i].snapshot_post_fx), [true, false], "読まれる group だけが snapshot を取る");

    let n = 128usize;
    let x: Vec<f32> = (0..n).map(|i| (i as f32 * 0.37).sin() * 0.5).collect();
    let mut scratch: Vec<crate::mixer::TrackOut> = (0..3).map(|_| crate::mixer::TrackOut::new()).collect();
    scratch[1].track_l[..n].copy_from_slice(&x);
    scratch[1].track_r[..n].copy_from_slice(&x);
    let refs: crate::engine::PluginRefs = HashMap::new();
    let (mut ml, mut mr) = (vec![0.0; n], vec![0.0; n]);
    crate::graph::execute_schedule_post_dispatch(
        &mut s,
        &mut scratch,
        &mut ml,
        &mut mr,
        n,
        &song,
        &refs,
        SR,
        n as u32,
        true,
        false,
        &HashSet::new(),
        120.0,
        0.0,
        common::model::LoopRegion::default(),
        common::mod_plane::ModTickPlaneRef::default(),
        crate::mod_tick::FollowerDrive::default(),
        &crate::launcher::RowSourceTable::default(),
        crate::graph::NativeIo::default(),
    );
    let post_fx = &scratch[0].pre_fader_l[..n];
    assert!(post_fx != x && post_fx.iter().any(|v| *v != 0.0), "EQ を通った音");
    assert_eq!(s.track_programs[2].natives[0].sc.as_ref().expect("Staged").signal(n).0, post_fx);
}

// ---- r.md #131: 無効トラック (`docs/plan_rmd_131_track_disable.md`) ----

/// op が読み書きする track index。
fn op_tracks(op: &NodeOp) -> Vec<u32> {
    let buf = |b: BufRef| match b {
        BufRef::TrackScratch(i) | BufRef::PreFaderScratch(i) | BufRef::PreFxScratch(i) => Some(i),
        _ => None,
    };
    let own = match op {
        NodeOp::ProcessTrack { track_idx } | NodeOp::ProcessGroupFx { track_idx } => vec![*track_idx],
        NodeOp::Mix { srcs, dst } => srcs.iter().map(|&(t, _)| t).chain(buf(*dst)).collect(),
        NodeOp::MixAdditive { srcs, dst, .. } => srcs.iter().map(|&(t, _)| t).chain([*dst]).collect(),
        NodeOp::MixSend { dst, src_track_idx, .. } => vec![*dst, *src_track_idx],
        NodeOp::Key { owner, .. } => vec![*owner],
        NodeOp::ParallelOutTap { owner, dst_track, .. } => vec![*owner, *dst_track],
        NodeOp::EnvelopeFollow { .. } | NodeOp::ScopeTap { .. } => vec![],
    };
    own.into_iter().chain(op.tap().and_then(buf)).collect()
}

/// 遅れ 500 の group 1 ⊃ 遅れ 300 の 2 (3 へ送る) と、遅れ 40 の 3。
fn three_late_tracks() -> (Song, DeviceLatencies) {
    let song = song(vec![
        track(1, |t| t.devices = vec![fx(10)]),
        Track { devices: vec![fx(11)], sends: vec![send(1, 3, SendMode::PostFader)], ..child(2, 1) },
        track(3, |t| t.devices = vec![fx(12)]),
    ]);
    (song, DeviceLatencies::from([(10, 500), (11, 300), (12, 40)]))
}

/// 無効トラック (と無効 group の子孫) は **グラフに居ない**: 直列トレースの手も op も無く、program は空
/// (plugin の依頼も latency も無い)、master への合流にも出ない。戻すと元の schedule に戻る。
#[test]
fn 無効トラックと無効_group_の子孫はグラフに居ない() {
    let (mut song, lat) = three_late_tracks();
    let live = compile_late(&song, &lat);
    assert_eq!(live.master_latency_samples, 800, "対照: 全部有効なら group の経路 300 + 500");

    song.set_tracks_enabled(&[1], false);
    let s = compile_late(&song, &lat);
    assert_eq!(s.graph.trace.iter().filter(|s| matches!(s, Step::Process(_))).collect::<Vec<_>>(), Vec::<&Step>::new());
    for (i, p) in s.track_programs.iter().enumerate() {
        let off = i < 2;
        assert_eq!(p.role == TrackRole::Disabled, off, "track idx {i}: {:?}", p.role);
        assert_eq!(p.ops.is_empty(), off, "無効トラックの program は device を展開しない (idx {i})");
    }
    assert!(s.nodes.iter().flat_map(op_tracks).all(|i| i == 2), "無効トラックに触れる op がある: {:?}", s.nodes);
    assert_eq!(mixed(&s, BufRef::Master).1, [(2, 0)]);
    assert_eq!(s.master_latency_samples, 40, "無効な経路の latency は数えない");

    song.set_tracks_enabled(&[1], true);
    let back = compile_late(&song, &lat);
    assert_eq!(format!("{:?}", back.nodes), format!("{:?}", live.nodes), "戻すと同じ schedule");
    assert_eq!(back.master_latency_samples, 800);
}

/// 有効なトラックでも host への読み込みが確定していない plugin を持つ間は、engine からは **無効と同じ** に見える
/// (group の plugin なら子孫も)。読み込み中の表から外れると元の schedule に戻る。
#[test]
fn 読み込み中の_plugin_を持つトラックは無効と同じ_schedule_になる() {
    let (mut song, lat) = three_late_tracks();
    let compile = |song: &Song, loading: &[u64]| {
        let loading: LoadingDevices = loading.iter().copied().collect();
        let s = compile_schedule(song, &lat, &loading, SR, RenderScope::Mix).unwrap();
        let roles: Vec<TrackRole> = s.track_programs.iter().map(|p| p.role).collect();
        (format!("{:?}", s.nodes), format!("{:?}", s.graph.trace), roles, s.master_latency_samples)
    };
    let settled = compile(&song, &[]);
    let mut held = song.clone();
    for (loading, disabled) in [(10u64, 1u32), (11, 2), (12, 3)] {
        held.set_tracks_enabled(&[disabled], false);
        assert_eq!(compile(&song, &[loading]), compile(&held, &[]), "device {loading} の読み込み中 = track {disabled} の無効");
        held.set_tracks_enabled(&[disabled], true);
    }
    assert_eq!(compile(&song, &[99]), settled, "Song に居ない device の読み込みは関係ない");
    song.set_tracks_enabled(&[3], false);
    assert_eq!(compile(&song, &[10]).2, vec![TrackRole::Disabled; 3], "無効と読み込み中は独立に効く");
}

/// 待たせるのは **その描画で鳴らす** 読み込み中の plugin だけ (op と latency の会計と同じ規則): bypass 中の plugin と、
/// 素材だけを描く scope (Bounce In Place / Glue) の FX は、読み込みを待っても鳴り方が変わらないので待たない
/// (待つと Glue が無音を焼く)。素材の scope でも音源 (音声入力を持たない plugin) は待つ。
#[test]
fn 読み込みを待たせるのはその描画で鳴らす_plugin_だけ() {
    let mut bypassed = fx(30);
    bypassed.set_bypassed(true);
    let devices = [fx(10), Device::Plugin(plugin(20, SYNTH)), bypassed];
    let song = song((1u32..).zip(devices).map(|(id, d)| track(id, |t| t.devices = vec![d])).collect());
    let loading: LoadingDevices = [10, 20, 30].into_iter().collect();
    let held = |scope| {
        let s = compile_schedule(&song, &DeviceLatencies::new(), &loading, SR, scope).unwrap();
        s.track_programs.iter().map(|p| p.role == TrackRole::Disabled).collect::<Vec<_>>()
    };
    assert_eq!(held(RenderScope::Mix), [true, true, false], "bypass 中の plugin は待たない");
    assert_eq!(held(RenderScope::PostFx), [true, true, false]);
    assert_eq!(held(RenderScope::Sources { through_instrument: false }), [false, true, false], "素材の scope は FX を待たず、音源は待つ");
}

/// 無効トラックを読む側 / 無効トラックへ送る側は **無音 / 変調なし**: send (無効な送り元 / 無効な return)、
/// サイドチェイン元、パラアウトの送り先、AudioTap (follower) 元、無効トラックに帰属する follower。
/// 役割は構造で決まる — 無効な送り元しか持たない return も bus のまま (自分のクリップを鳴らし始めない)。
#[test]
fn 無効トラックへの送りとそこを読む_tap_は出ない() {
    let follower = |id: u32, owner: u32, tap: u32| ModSource {
        id,
        owner_track_id: owner,
        color: [0.0; 3],
        kind: ModSourceKind::EnvelopeFollower { tap: Some(AudioTap::post_fader(tap)), follower: FollowerConfig::default() },
        enabled: true,
    };
    let mut song = Song {
        // 21: 有効な track 2 に帰属し、無効にする track 1 を読む / 22: 無効にする track 1 に帰属し、有効な track 2 を読む。
        mod_sources: vec![follower(21, 2, 1), follower(22, 1, 2)],
        ..song(vec![
            // 無効にする送り元 (return 3 へ send)。
            track(1, |t| t.sends = vec![send(1, 3, SendMode::PreFader)]),
            // 有効。track 1 をサイドチェインに読み、無効にする return 4 へ send。
            track(2, |t| {
                t.devices = vec![consumer(Consumer::Plugin, 77, AudioTap::post_fader(1))];
                t.sends = vec![send(2, 4, SendMode::PreFader)];
            }),
            track(3, |_| {}),
            track(4, |_| {}),
            // パラアウト元 (有効) → 無効にする独立 dest 6。
            track(5, |t| t.devices = vec![multi_out(10, &[Some(6)])]),
            track(6, |_| {}),
        ])
    };
    let is_route = |op: &&NodeOp| {
        matches!(op, NodeOp::MixSend { .. } | NodeOp::Key { .. } | NodeOp::ParallelOutTap { .. } | NodeOp::EnvelopeFollow { .. })
    };
    let live = compile(&song);
    assert_eq!(live.nodes.iter().filter(is_route).count(), 6, "対照: send 2 / SC 1 / パラアウト 1 / follower 2");
    assert_eq!(live.follower_keys, [21, 22]);

    song.set_tracks_enabled(&[1, 4, 6], false);
    let s = compile(&song);
    assert_eq!(s.nodes.iter().filter(is_route).count(), 0, "無効トラックに触れる経路が残っている: {:?}", s.nodes);
    assert_eq!(s.follower_keys, [0, 0], "進まない follower は状態を引き継がない (固まった変調を残さない)");
    let (off, leaf) = (TrackRole::Disabled, TrackRole::Leaf);
    assert_eq!(
        s.track_programs.iter().map(|p| p.role).collect::<Vec<_>>(),
        [off, leaf, TrackRole::Bus, off, leaf, off],
        "return 3 は無効な送り元しか持たなくても bus のまま"
    );
}

/// 無効トラックの solo は数えない (他を黙らせない)。solo の透過も無効な子からは流れ込まない。
#[test]
fn 無効トラックの_solo_は数えない() {
    let mut song = song(vec![track(1, |_| {}), Track { solo: true, ..child(2, 1) }, track(3, |_| {})]);
    let solo = |song: &Song| {
        let mut s = compile(song);
        s.solo.resolve(song);
        (s.solo.any_solo(song), s.solo.of(0).0)
    };
    assert_eq!(solo(&song), (true, true), "対照: solo の子から group へ透過が流れ込む");
    song.set_tracks_enabled(&[2], false);
    assert_eq!(solo(&song), (false, false));
}

/// 響きの長さは、直列では足し、並列・合流・send では長い方。素通しの device と、流れていない音は数えない。
#[test]
fn the_ring_adds_up_along_the_connections() {
    let tails: DeviceTails = [(10, 100), (11, 20), (12, 300), (20, 5), (30, 1_000), (40, 7)].map(|(id, n)| (id, TailLength::Frames(n))).into();
    let mut wet = parallel(50, &[51, 52]);
    (wet.chains[0].devices, wet.chains[1].devices) = (vec![fx(10), fx(11)], vec![fx(12)]);
    let mut off = fx(30);
    off.set_bypassed(true);
    let reverb = NativeDevice::new_added(NativeKind::Reverb, 60, 1);
    let mut s = song(vec![
        track(1, |t| (t.devices, t.sends) = (vec![Device::Parallel(wet), off], vec![send(1, 3, SendMode::PostFader)])),
        track(2, |t| t.devices = vec![fx(11)]),
        track(3, |t| t.devices = vec![fx(20), Device::Native(reverb)]),
    ]);
    s.master_fx_chain = vec![fx(40)];
    let ring = |s: &Song, tails: &DeviceTails, scope| song_ring(s, tails, &[(60, 2)].into(), &LoadingDevices::new(), scope).unwrap();
    assert_eq!(ring(&s, &tails, RenderScope::Mix), Ring { frames: 300 + 5 + 2 + 7, unknown: false });
    assert_eq!(ring(&s, &tails, RenderScope::PostFx).frames, 300 + 5 + 2, "master を通さない");

    s.tracks[1].devices.push(fx(99));
    assert!(ring(&s, &tails, RenderScope::Mix).unknown);
    s.tracks[1].devices = vec![multi_out(12, &[None, Some(3)])];
    s.tracks[0].devices.clear();
    assert_eq!(ring(&s, &tails, RenderScope::Mix), Ring { frames: 300 + 5 + 2 + 7, unknown: false }, "パラアウト");
}
