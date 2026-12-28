//! バス合流と tap の解決 — `execute` から切り出した「信号をどこへ足すか」の層
//! (`docs/plan_arch_refactor.md` §5 の続き)。
//!
//! `execute.rs` は 1,000 実コード行の budget (不変条件 9) に迫っていたので、
//! **足す前に分割**した。ここに集めたのは「schedule の 1 op を実行するのに要る
//! 純粋な合流・走査」だけで、schedule の走り方 (順序 / plugin dispatch) は
//! `execute.rs` に残る。
//!
//! RT 規約: 全関数が audio callback / worker / export freewheel から呼ばれる。
//! ヒープ確保・ロック・I/O を行わない。Song の配線を歩く判定は RT には置かず、compile 時に
//! program / schedule へ焼く (`ChainProgram::snapshot_*` r.md #129 §18-B / `SoloTables`)。

use std::sync::atomic::Ordering;

use common::model::{Send, Song, Track};
use common::process_data::MAX_AUX_IN;

use crate::engine::PluginRefs;
use crate::graph::BufRef;
use crate::graph::delay_line::{Delay, DelayLine};
use crate::graph::native::NativeScratch;
use crate::graph::program::{ChainProgram, ChainScratch, KeyTo, ParallelScratch};
use crate::mixer::TrackOut;

/// `get(i)` の音を、遅らせてから `put(i, l, r)` へ `n` 個渡す。
fn pour_from(
    delay: Option<&mut DelayLine>,
    n: usize,
    mut get: impl FnMut(usize) -> (f32, f32),
    mut put: impl FnMut(usize, f32, f32),
) {
    match delay {
        Some(line) => (0..n).for_each(|i| {
            let (l, r) = get(i);
            let (l, r) = line.tick(l, r);
            put(i, l, r);
        }),
        None => (0..n).for_each(|i| {
            let (l, r) = get(i);
            put(i, l, r);
        }),
    }
}

/// 読んだ音 `src` を、遅らせてから `put(i, l, r)` へ `n` 個渡す。音が無い (`None`) 間は、無音が来たものとして遅延線を
/// 進める (止めると、次に鳴らすときに古い音が出る)。
pub(super) fn pour(
    src: Option<(&[f32], &[f32])>,
    delay: Option<&mut DelayLine>,
    n: usize,
    put: impl FnMut(usize, f32, f32),
) {
    match (src, delay) {
        (Some((l, r)), delay) => {
            let n = n.min(l.len()).min(r.len());
            let (l, r) = (&l[..n], &r[..n]);
            pour_from(delay, n, |i| (l[i], r[i]), put);
        }
        (None, Some(line)) => pour_from(Some(line), n, |_| (0.0, 0.0), put),
        (None, None) => {}
    }
}

/// `src` を、遅らせてから `(dst_l, dst_r)` へ足す。
pub(super) fn pour_into((dst_l, dst_r): (&mut [f32], &mut [f32]), src: Option<(&[f32], &[f32])>, delay: Option<&mut DelayLine>) {
    pour(src, delay, dst_l.len().min(dst_r.len()), |i, l, r| {
        dst_l[i] += l;
        dst_r[i] += r;
    });
}

/// 鍵 (サイドチェイン) `src` を、遅らせてから device の受け口へ届ける。quarantine 中の plugin の pd には触らない
/// (process が走ったままの可能性がある — poisoning contract) が、遅延線は進める。
pub(super) fn deliver_key(
    to: KeyTo,
    plugin_refs: &PluginRefs,
    natives: &mut [NativeScratch],
    src: Option<(&[f32], &[f32])>,
    delay: Option<&mut DelayLine>,
    n: usize,
) {
    match to {
        KeyTo::Native { slot } => {
            if let Some(stage) = natives.get_mut(slot as usize).and_then(|ns| ns.sc.as_mut()) {
                stage.stage(src, delay, n);
            }
        }
        KeyTo::Plugin { device_id, port } => {
            let port = usize::from(port);
            let entry = plugin_refs.get(&device_id).filter(|e| port < MAX_AUX_IN && !e.quarantined.load(Ordering::Acquire));
            let Some(entry) = entry else { return pour(src, delay, n, |_, _, _| {}) };
            let pd = entry.plugin_ref.data_mut();
            let [l, r] = &mut pd.buffer_aux_in[port];
            pour(src, delay, n.min(l.len()), |i, a, b| (l[i], r[i]) = (a, b));
            pd.aux_in_active[port] = 1;
        }
    }
}

/// Resolve a tap `BufRef` (PostFader / PostFx / PreFx / chain / Parallel) to its
/// `(L, R)` buffers. Returns `None` for a non-tap `BufRef` or out-of-range
/// track. docs/plan_modulation_followups.md §1. RT-safe (pure slicing).
///
/// 読み元は `scratch(track index)` / `program(owner、master は `MASTER_OWNER`)` で引く (並列実行器は手ごとに
/// 読む資源だけを借りる — `graph::step::RenderCtx`)。
pub(super) fn resolve_tap<'a>(
    src: BufRef,
    scratch: impl FnOnce(u32) -> Option<&'a TrackOut>,
    // r.md #110: chain / Parallel 入力の tap は program の scratch から引く。
    program: impl FnOnce(u32) -> Option<&'a ChainProgram>,
) -> Option<(&'a [f32], &'a [f32])> {
    match program_tap_owner(src) {
        None => resolve_scratch_tap(scratch(scratch_tap_track(src)?)?, src),
        Some(owner) => {
            let p = program(owner)?;
            resolve_program_tap(&p.chains, &p.parallels, src)
        }
    }
}

/// scratch 系の tap (PostFader / PostFx / PreFx) の track index。
pub(super) fn scratch_tap_track(src: BufRef) -> Option<u32> {
    match src {
        BufRef::TrackScratch(i) | BufRef::PreFaderScratch(i) | BufRef::PreFxScratch(i) => Some(i),
        _ => None,
    }
}

/// tap の読み元が program の scratch (chain / Parallel) なら、その program の持ち主
/// (song-track index か `MASTER_OWNER`)。scratch 系 / tap でない `BufRef` は `None`。
pub(super) fn program_tap_owner(src: BufRef) -> Option<u32> {
    match src {
        BufRef::ChainPostFx { owner, .. }
        | BufRef::ChainPostFader { owner, .. }
        | BufRef::ParallelInput { owner, .. }
        | BufRef::ParallelOutput { owner, .. } => Some(owner),
        BufRef::TrackScratch(_)
        | BufRef::PreFaderScratch(_)
        | BufRef::PreFxScratch(_)
        | BufRef::Master => None,
    }
}

/// track scratch 系の tap (PostFader / PostFx / PreFx) の信号 (`s` = その track の scratch)。
pub(super) fn resolve_scratch_tap(s: &TrackOut, src: BufRef) -> Option<(&[f32], &[f32])> {
    Some(match src {
        BufRef::TrackScratch(_) => (s.track_l.as_slice(), s.track_r.as_slice()),
        BufRef::PreFaderScratch(_) => (s.pre_fader_l.as_slice(), s.pre_fader_r.as_slice()),
        BufRef::PreFxScratch(_) => (s.pre_fx_l.as_slice(), s.pre_fx_r.as_slice()),
        _ => return None,
    })
}

/// program の scratch 系の tap (chain の PostFx / PostFader、Parallel の入力 / 分割出力)。
/// `owner` は見ない (呼び側がその program の `chains` / `parallels` を渡す — 同じ program の
/// `natives` へ書くときにフィールドで借用を分けるため)。
pub(super) fn resolve_program_tap<'a>(
    chains: &'a [ChainScratch],
    parallels: &'a [ParallelScratch],
    src: BufRef,
) -> Option<(&'a [f32], &'a [f32])> {
    Some(match src {
        BufRef::ChainPostFx { slot, .. } => {
            let c = chains.get(slot as usize)?;
            (c.post_fx_l.as_slice(), c.post_fx_r.as_slice())
        }
        BufRef::ChainPostFader { slot, .. } => {
            let c = chains.get(slot as usize)?;
            (c.post_fader_l.as_slice(), c.post_fader_r.as_slice())
        }
        BufRef::ParallelInput { slot, .. } => {
            let r = parallels.get(slot as usize)?;
            (r.in_l.as_slice(), r.in_r.as_slice())
        }
        BufRef::ParallelOutput { slot, output, .. } => {
            let r = parallels.get(slot as usize)?;
            r.split.as_ref()?.output(output)?
        }
        _ => return None,
    })
}

/// 合流: トラックの出口 `srcs` を、それぞれ遅らせてから `(dst_l, dst_r)` へ足す。ミュートも、フェーダーと同じく
/// 遅らせる前の音に掛かる。
pub(super) fn mix_tracks<'a>(
    srcs: &[(u32, Option<Delay>)],
    (dst_l, dst_r): (&mut [f32], &mut [f32]),
    out: impl Fn(u32) -> Option<&'a TrackOut>,
    line: impl Fn(Option<Delay>) -> Option<&'a mut DelayLine>,
) {
    for &(track, delay) in srcs {
        let Some(s) = out(track) else { continue };
        let src = (!s.effective_mute).then_some((s.track_l.as_slice(), s.track_r.as_slice()));
        pour_into((&mut *dst_l, &mut *dst_r), src, line(delay));
    }
}

/// この buffer で鳴らす送り (`song.tracks[src_track_idx]` の安定 id `send_id`) と、その送り元のトラック。
fn audible_send<'a>(
    song: &'a Song,
    index: &common::song_index::SongIndex,
    (src_track_idx, send_id): (u32, u32),
    dst_idx: u32,
    any_solo: bool,
    src_contributor_soloed: bool,
) -> Option<(&'a Track, &'a Send)> {
    let track = song.tracks.get(src_track_idx as usize)?;
    // v29: stable `Send::id` で live lookup (song と同じ便の索引で引く)。 positional index は schedule に
    // 焼き込まれない。An explicit mute on the source always silences its sends.
    let send = index.send(song, src_track_idx as usize, send_id).filter(|s| s.enabled && !track.muted)?;
    // Solo handling. Soloing a track should let you hear ONLY it and its
    // sends — other tracks' sends must NOT leak into a shared return. So
    // under solo a send flows only if its SOURCE is solo-audible (soloed,
    // or kept alive by a soloed child / send), OR the DESTINATION return is
    // itself explicitly soloed (you soloed the return to audition
    // everything routed to it). The source keeps its signal (see
    // process_track_owned), so the soloed-return audition still works.
    let dest_soloed = || song.tracks.get(dst_idx as usize).is_some_and(|d| d.solo);
    (!any_solo || track.solo || src_contributor_soloed || dest_soloed()).then_some((track, send))
}

/// Accumulate one aux send into a return / bus scratch.
///
/// Takes `src` (the source track's post- or pre-fader buffer), scales it by the **live** send gain of
/// the send with stable id `send_id` on `song.tracks[src_track_idx]` —
/// sampled per-sample from a `SendGain` automation lane when present (and
/// not being recorded), otherwise the constant `send.gain` — and adds it
/// into `dst_scratch.track_l/r` (`+=`, no clear; `dst_idx` = その track index). A disabled send or a
/// muted source contributes nothing (Ableton: mute silences sends、[`audible_send`]). The
/// gain is read live, never baked into the schedule, so knob drags and
/// `SendGain` automation apply without recompiling. gain は送り元の音に掛けてから `delay` で遅らせる (遅らせた後に
/// 掛けると、カーブが音より先に動く)。
#[allow(clippy::too_many_arguments)]
pub(super) fn mix_send_into(
    dst_scratch: &mut TrackOut,
    dst_idx: u32,
    src: (&[f32], &[f32]),
    delay: Option<&mut DelayLine>,
    song: &Song,
    // `song` と同じ snapshot の索引 (send と SendGain の lane を引く)。
    index: &common::song_index::SongIndex,
    src_track_idx: u32,
    send_id: u32,
    sample_rate: u32,
    bpm: f32,
    // 積分済み拍位置 (buffer 先頭)。 SendGain lane は beat-domain で読む
    // (M5 の beat-domain 統一)。
    playhead_beats: f64,
    any_solo: bool,
    recording_lanes: &std::collections::HashSet<(u32, common::model::AutomationTarget)>,
    n: usize,
    // r.md #87: 送り元トラックの行の供給元。SendGain レーン行をランチャーで
    // 撃っていたら、アレンジのカーブではなく **セルのカーブ**を使う
    // (Volume / Pan / PluginParam は既にそうなっていて、ここだけ抜けていた)。
    rows: crate::launcher::TrackRows<'_>,
    // 送り元トラックへ流れ込む track に solo があるか (`SoloTables::of`)。
    src_contributor_soloed: bool,
) {
    use common::model::{AutomationTarget, TrackBuiltinParam};

    let src = (&src.0[..n], &src.1[..n]);
    let (dst_l, dst_r) = (&mut dst_scratch.track_l[..n], &mut dst_scratch.track_r[..n]);
    let send = audible_send(song, index, (src_track_idx, send_id), dst_idx, any_solo, src_contributor_soloed);
    let Some((track, send)) = send else {
        return pour_into((dst_l, dst_r), None, delay);
    };
    let mut add = |i: usize, l: f32, r: f32| {
        dst_l[i] += l;
        dst_r[i] += r;
    };

    // Pick this send's `SendGain` automation lane, unless it is currently
    // being recorded (then the live knob value is heard, mirroring the
    // volume / pan recording bypass). v29: lane target は stable send id で
    // 一致させる (`legacy_send_idx` は load 時の remap で常に None)。
    let target = AutomationTarget::TrackBuiltin(TrackBuiltinParam::SendGain {
        send_id,
        legacy_send_idx: None,
    });
    let lane = if recording_lanes.contains(&(track.id, target.clone())) {
        None
    } else {
        index.track_store(song, src_track_idx as usize).enabled_lane(&target)
    };
    let beats_per_frame = if bpm > 0.0 && sample_rate > 0 {
        f64::from(bpm) / (60.0 * f64::from(sample_rate))
    } else {
        0.0
    };
    let const_gain = send.gain;

    if let (Some(lane), true) = (lane, beats_per_frame > 0.0) {
        // この行の供給元 (アレンジ / セル / 停止) を 1 度だけ解く。行はその lane id の (並びで先頭の) lane の席。
        let lane_row = index
            .track_store(song, src_track_idx as usize)
            .lane_by_id(lane.lane.id)
            .map_or(crate::launcher::RowTimeSource::default(), |view| rows.lane(view.pos));
        let mut reader = common::automation::LaneReader::new(lane.lane, &song.clip_contents);
        let gained = |i: usize| {
            // `fill_track_param_ramps` / `fill_pd_param_events` と同じ積分済み
            // anchor + per-frame 増分 (M5 の beat-domain 統一)。
            let beat = playhead_beats + i as f64 * beats_per_frame;
            #[allow(clippy::cast_possible_truncation)]
            let phase = crate::launcher::render::phase_at_frame(lane_row, i as u32);
            let g = crate::launcher::render::read_lane(&mut reader, lane, phase, beat) as f32;
            (src.0[i] * g, src.1[i] * g)
        };
        pour_from(delay, n, gained, &mut add);
    } else {
        pour_from(delay, n, |i| (src.0[i] * const_gain, src.1[i] * const_gain), &mut add);
    }
}
