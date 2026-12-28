use super::*;
use crate::graph::program::KeyTo;
use crate::graph::{DeviceLatencies, LoadingDevices, compile_schedule};
use std::collections::HashMap;

use common::model::{
    AudioTap, AuxInputRoute, AuxOutputRoute, Device, FollowerConfig, ModSource, ModSourceKind, NativeDevice, NativeKind,
    PluginInstance, Send, SendMode, Song, TapPoint, TapSource, Track,
};
use common::plugin_format::PluginFormat;
use common::protocol::RenderScope;

fn track(id: u32, f: impl FnOnce(&mut Track)) -> Track {
    let mut t = Track { id, ..Track::default() };
    f(&mut t);
    t
}

fn fx_plugin(id: u64) -> PluginInstance {
    PluginInstance {
        id,
        ..PluginInstance::with_ports(
            format!("test.fx{id}"),
            PluginFormat::Clap,
            common::port_config::PortConfig {
                has_note_input: false,
                has_note_output: false,
                has_audio_output: true,
                has_audio_input: true,
                has_video_input: false,
                has_video_output: false,
            },
        )
    }
}

fn comp_with_sc(id: u64, tap: AudioTap) -> Device {
    Device::Native(NativeDevice { aux_input: Some(AuxInputRoute { tap }), ..NativeDevice::new_added(NativeKind::Comp, id, 1) })
}

/// `Schedule::nodes` の op を一通り含む曲:
///
/// - G2 (group) ⊃ { G1 (group) ⊃ { A, B (latency 付き plugin → A に PDC) }, C }
/// - G1 の Comp は C の PostFader をサイドチェインに読む
/// - D は Comp で G1 の PostFader を、plugin で A の PreFx を aux 入力に読み、R1 へ post / pre fader の send を出す
/// - C の plugin の aux 出力が R1 へ流れる (パラアウト)
/// - R1 (return) の出力を envelope follower が聴く
fn busy_song() -> (Song, DeviceLatencies) {
    let mut lat = DeviceLatencies::new();
    lat.report(21, 128, false);
    let song = Song {
        tracks: vec![
            track(1, |t| t.parent_group_id = Some(10)),
            track(2, |t| {
                t.parent_group_id = Some(10);
                t.devices = vec![Device::Plugin(fx_plugin(21))];
            }),
            track(3, |t| {
                t.parent_group_id = Some(20);
                t.devices = vec![Device::Plugin(PluginInstance {
                    aux_outputs: vec![None, Some(AuxOutputRoute::to_track(30))],
                    ..fx_plugin(31)
                })];
            }),
            track(4, |t| {
                t.devices = vec![
                    comp_with_sc(40, AudioTap::post_fader(10)),
                    Device::Plugin(PluginInstance {
                        aux_inputs: vec![Some(AuxInputRoute {
                            tap: AudioTap { source: TapSource::Track(1), tap_point: TapPoint::PreFx },
                        })],
                        ..fx_plugin(41)
                    }),
                ];
                t.sends = vec![
                    Send { id: 1, dest_track_id: 30, gain: 0.5, mode: SendMode::PostFader, enabled: true },
                    Send { id: 2, dest_track_id: 30, gain: 0.5, mode: SendMode::PreFader, enabled: true },
                ];
            }),
            track(10, |t| {
                t.parent_group_id = Some(20);
                t.devices = vec![comp_with_sc(100, AudioTap::post_fader(3))];
            }),
            track(20, |_| {}),
            track(30, |t| t.devices = vec![Device::Native(NativeDevice::new_added(NativeKind::Eq, 300, 1))]),
        ],
        mod_sources: vec![ModSource {
            id: 1,
            owner_track_id: 30,
            color: [0.0; 3],
            kind: ModSourceKind::EnvelopeFollower { tap: Some(AudioTap::post_fader(30)), follower: FollowerConfig::default() },
            enabled: true,
        }],
        ..Song::default()
    };
    (song, lat)
}

/// job ごとの到達可能性 (`reach[a][b]` = a から辺を辿って b に着く、a == b を含む)。
fn reachability(g: &RenderGraph) -> Vec<Vec<bool>> {
    let n = g.job_count();
    let mut reach = vec![vec![false; n]; n];
    for (a, row) in reach.iter_mut().enumerate() {
        let mut stack = vec![a as u32];
        while let Some(j) = stack.pop() {
            if !std::mem::replace(&mut row[j as usize], true) {
                stack.extend_from_slice(g.succs_of(j));
            }
        }
    }
    reach
}

/// **正しさの根拠そのもの**: 直列トレース上で同じ資源を読み書きする手の組は、グラフでも必ず T と同じ順に
/// 並ぶ (同じ job の中で前にあるか、前の手の job から辿り着ける)。これが成り立てば、辺を守るどの順で job を
/// 実行しても結果は T の順と bit 一致する。
#[test]
fn 資源が衝突する手の組は直列トレースと同じ順に並ぶ() {
    let (song, lat) = busy_song();
    let sched = compile_schedule(&song, &lat, &LoadingDevices::new(), 48_000, RenderScope::Mix).expect("compile");
    let g = &sched.graph;
    let kinds = |pred: fn(&NodeOp) -> bool| sched.nodes.iter().filter(|op| pred(op)).count();
    assert!(kinds(|op| matches!(op, NodeOp::Mix { srcs, .. } if srcs.iter().any(|(_, d)| d.is_some()))) > 0, "前提: PDC");
    assert!(kinds(|op| matches!(op, NodeOp::Key { to: KeyTo::Plugin { .. }, .. })) > 0, "前提: plugin の SC");
    assert!(kinds(|op| matches!(op, NodeOp::Key { to: KeyTo::Native { .. }, .. })) >= 2, "前提: 内蔵 device の SC");
    assert!(kinds(|op| matches!(op, NodeOp::ParallelOutTap { .. })) > 0, "前提: パラアウト");
    assert!(kinds(|op| matches!(op, NodeOp::MixSend { .. })) >= 2, "前提: send");
    assert!(kinds(|op| matches!(op, NodeOp::EnvelopeFollow { .. })) > 0, "前提: follower");

    // 全手がちょうど 1 回、job の中は T の順。
    let pos: HashMap<Step, usize> = g.trace.iter().enumerate().map(|(i, s)| (*s, i)).collect();
    let mut job_of = vec![u32::MAX; g.trace.len()];
    for j in 0..g.job_count() as u32 {
        let steps = g.steps(j);
        assert!(steps.windows(2).all(|w| pos[&w[0]] < pos[&w[1]]), "job {j} の中が T の順でない");
        for s in steps {
            assert_eq!(std::mem::replace(&mut job_of[pos[s]], j), u32::MAX, "{s:?} が 2 回");
        }
    }
    assert!(job_of.iter().all(|&j| j != u32::MAX), "job に入っていない手がある");

    let res = Resources { n: song.tracks.len() };
    let reach = reachability(g);
    let (mut r1, mut w1, mut r2, mut w2) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut conflicts = 0;
    for (a, &sa) in g.trace.iter().enumerate() {
        res.access(sa, &sched.nodes, &mut r1, &mut w1);
        for (b, &sb) in g.trace.iter().enumerate().skip(a + 1) {
            res.access(sb, &sched.nodes, &mut r2, &mut w2);
            let conflict = w1.iter().any(|x| w2.contains(x) || r2.contains(x)) || r1.iter().any(|x| w2.contains(x));
            if !conflict {
                continue;
            }
            conflicts += 1;
            let (ja, jb) = (job_of[a], job_of[b]);
            assert!(reach[ja as usize][jb as usize], "{sa:?} (job {ja}) → {sb:?} (job {jb}) の順が守られない");
        }
    }
    assert!(conflicts > 20, "衝突の検査が空振りしている: {conflicts}");
}

/// **並列にできるものは並列に並ぶ**: 依存の無い bus (G2 と R1) の chain は、互いに辿り着けない別の job に入る
/// (= 同時に走れる)。重い leaf (D) の処理も、無関係な group (G2) の開始を待たせない。鍵を受けるトラックは、鍵の音を待つ。
#[test]
fn 依存の無い_bus_同士は別々の_job_で同時に走れる() {
    let (song, lat) = busy_song();
    let sched = compile_schedule(&song, &lat, &LoadingDevices::new(), 48_000, RenderScope::Mix).expect("compile");
    let g = &sched.graph;
    let job_with = |want: Step| (0..g.job_count() as u32).find(|&j| g.steps(j).contains(&want)).expect("job");
    let group_fx = |track_idx: u32| {
        let k = sched
            .nodes
            .iter()
            .position(|op| matches!(op, NodeOp::ProcessGroupFx { track_idx: t, .. } if *t == track_idx))
            .expect("ProcessGroupFx");
        job_with(Step::Node(k as u32))
    };
    let reach = reachability(g);
    let (g1, g2, r1, d) = (group_fx(4), group_fx(5), group_fx(6), job_with(Step::Process(3)));
    assert!(!reach[g2 as usize][r1 as usize] && !reach[r1 as usize][g2 as usize], "G2 と R1 が直列化されている");
    assert!(!reach[d as usize][g2 as usize], "leaf D が G2 を待たせている");
    assert!(reach[g1 as usize][d as usize], "D が鍵の G1 より先に走る");
    let has_pred = |j: u32| (0..g.job_count() as u32).any(|i| i != j && g.succs_of(i).contains(&j));
    assert!((0..3).all(|t| !has_pred(job_with(Step::Process(t)))), "鍵を受けないトラックは最初から走れる");
}

/// `reset` → `finish` の順に、手元の待ち行列で `blocks` 個のブロックを重ねて流す。戻り値 = 走った順の `(ブロック, job)`。
/// `newest` = 走れる物のうち一番新しい物を選ぶ (先のブロックをできるだけ先に走らせる意地悪な順)。
fn run_blocks(g: &RenderGraph, blocks: usize, newest: bool) -> Vec<(usize, u32)> {
    let jobs = g.job_count() as u32;
    let mut ready = Vec::new();
    for b in 0..blocks {
        g.reset(b, b == 0);
    }
    for b in 0..blocks {
        ready.extend((0..jobs).filter(|&j| g.release(b, j)).map(|j| (b, j)));
    }
    let mut order = Vec::new();
    while !ready.is_empty() {
        let at = if newest { ready.len() - 1 } else { 0 };
        let (b, j) = ready.remove(at);
        order.push((b, j));
        g.finish(b, j, (b + 1 < blocks).then_some(b + 1), |slot, k| ready.push((slot, k)));
    }
    order
}

/// 重ねて流しても、全 job が 1 回ずつ、ブロックの中と次のブロックへの辺の順で走る。
#[test]
fn 重ねて流しても全_job_を辺の順に_1_回ずつ流す() {
    const BLOCKS: usize = 5;
    let (song, lat) = busy_song();
    let sched = compile_schedule(&song, &lat, &LoadingDevices::new(), 48_000, RenderScope::Mix).expect("compile");
    let g = &sched.graph;
    for newest in [false, true] {
        let order = run_blocks(g, BLOCKS, newest);
        assert_eq!(order.len(), BLOCKS * g.job_count(), "走らない job か 2 回走った job がある");
        let at: HashMap<(usize, u32), usize> = order.iter().enumerate().map(|(i, x)| (*x, i)).collect();
        assert_eq!(at.len(), order.len(), "同じ job が 2 回");
        for (&(b, j), &i) in &at {
            assert!(g.succs_of(j).iter().all(|&k| i < at[&(b, k)]), "job {j} がブロック内の後続より後に走った");
            assert!(
                b + 1 == BLOCKS || g.next_succs_of(j).iter().all(|&k| i < at[&(b + 1, k)]),
                "job {j} が次のブロックの後続より後に走った"
            );
        }
        if newest {
            let last_of_first = at.iter().filter(|((b, _), _)| *b == 0).map(|(_, i)| *i).max().unwrap();
            assert!(order[..last_of_first].iter().any(|(b, _)| *b >= 1), "先のブロックがまったく先行しない");
        }
    }
}

/// **ブロックをまたぐ正しさの根拠**: 2 ブロック続けた直列トレースで、前のブロックの手と次のブロックの手が同じ走行状態
/// (ブロックごとの器でない物) を奪い合うなら、グラフでも必ず前のブロックが先。同じトラックの `Process` で確かめる。
#[test]
fn 同じトラックの処理はブロックをまたいで順に走る() {
    let (song, lat) = busy_song();
    let sched = compile_schedule(&song, &lat, &LoadingDevices::new(), 48_000, RenderScope::Mix).expect("compile");
    let g = &sched.graph;
    let order = run_blocks(g, 4, true);
    for t in 0..song.tracks.len() as u32 {
        let Some(job) = g.process_job(t) else { continue };
        let blocks: Vec<usize> = order.iter().filter(|(_, j)| *j == job).map(|(b, _)| *b).collect();
        assert_eq!(blocks, vec![0, 1, 2, 3], "track {t}");
    }
}
