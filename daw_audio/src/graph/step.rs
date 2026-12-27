//! 直列トレースの 1 手 ([`Step`]) の実行と、その資源の引き口 ([`RenderCtx`])
//! (`docs/plan_parallel_graph.md` §3)。
//!
//! 直列実行 (pool 無し / 書き出しで rig 無し) も worker pool の並列実行も、手の実行は [`run_step`] 1 本。
//! 並列実行では複数の runner が同じ `RenderCtx` を共有し、各手は **自分が読み書きする資源だけ** を引く。
//! 同じ資源に触る手は [`RenderGraph`] の辺で直列化されているので、ある手が引いた参照が生きている間に
//! 別の runner が同じ資源へ書くことはない (これが下の `unsafe` 引き口の安全性の根拠)。
//!
//! RT 規約: 確保・ロック・I/O なし。

use std::cell::UnsafeCell;
use std::collections::HashSet;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};

use common::model::{AutomationTarget, LoopRegion, Song, TapPoint};
use common::mod_plane::ModTickPlaneRef;
use common::song_index::SongIndex;

use crate::audio_clip_renderer::AudioClipRenderer;
use crate::engine::{PairLease, PluginRefs, WorkerRig};
use crate::graph::execute::{advance_follower, process_track_owned, run_group_fx_chain, run_master_stage};
use crate::graph::mix::{mix_into, mix_into_master, mix_send_into, program_tap_owner, resolve_program_tap, resolve_tap};
use crate::graph::native::{NativeIo, stage_into};
use crate::graph::render_graph::{RenderGraph, Step};
use crate::graph::schedule::MASTER_OWNER;
use crate::graph::{BufRef, ChainProgram, DelayLine, FollowerHist, FollowerSlot, NodeOp, Schedule};
use crate::launcher::RowSourceTable;
use crate::mixer::{TrackOut, TrackScratch};
use crate::mod_tick::FollowerDrive;
use crate::native_dsp::MasterLimiterState;
use crate::sequencer::{NoteTransition, TimedNoteEvent};

/// 1 buffer の間不変な描画の条件 (live と書き出しが同じ形で渡す)。
#[derive(Clone, Copy)]
pub struct BufferParams<'a> {
    pub sample_rate: u32,
    pub frames: u32,
    pub playing: bool,
    pub any_solo: bool,
    pub recording_lanes: &'a HashSet<(u32, AutomationTarget)>,
    pub current_bpm: f32,
    pub playhead_beats: f64,
    pub loop_region: LoopRegion,
    pub mod_plane: ModTickPlaneRef<'a>,
    pub follower_drive: FollowerDrive<'a>,
    pub rows: &'a RowSourceTable,
    pub native_io: NativeIo<'a>,
    /// r.md #130: この buffer の曲の移調量 (半音、`crate::automation::resolve_song_transpose`)。追従しない
    /// トラックへは `process_track_owned` が 0 にして渡す。
    pub transpose: i32,
    pub master_gain: f32,
}

/// 流した後に進行役が書き足す、生で弾くトラックのノート (`(track index, ノート)`)。札を取る前 (`AudioWorkerPool::
/// release` の前) にだけ書き、読むのは札で留めた `Process` の手だけ。
#[derive(Default)]
pub struct LiveNotes(UnsafeCell<Vec<(u32, NoteTransition)>>);

// SAFETY: 書くのは進行役だけで、読む手の札を取る前に終わる (待ちの数の atomic が順序を付ける)。
unsafe impl Sync for LiveNotes {}

impl LiveNotes {
    #[must_use]
    pub fn with_capacity(n: usize) -> Self {
        Self(UnsafeCell::new(Vec::with_capacity(n)))
    }

    pub fn notes(&self) -> &[(u32, NoteTransition)] {
        // SAFETY: 型の doc。
        unsafe { &*self.0.get() }
    }

    /// 容量まで書き足す (溢れたら捨てる)。
    ///
    /// # Safety
    /// このノートを読む手がまだ札で留まっていること (型の doc)。
    pub unsafe fn push(&self, track: u32, event: NoteTransition) {
        let v = unsafe { &mut *self.0.get() };
        if v.len() < v.capacity() {
            v.push((track, event));
        }
    }

    pub fn clear(&mut self) {
        self.0.get_mut().clear();
    }
}

/// ブロックの頭で起きること。書き出しは既定値 (何も起きない)。
#[derive(Clone, Copy, Default)]
pub struct BlockEvents<'a> {
    /// 鳴っている全 note を止める (Stop / seek / ループの折返しの次のブロック)。
    pub flush_notes: bool,
    /// 発音台帳だけを空にする (Play)。
    pub clear_ledger: bool,
    /// 鍵盤プレビューのノート (`(track index, ノート)`)。
    pub previews: &'a [(u32, NoteTransition)],
    pub live: Option<&'a LiveNotes>,
    /// デバイス入力をチェーンの入口へ足すトラック。
    pub monitored: &'a [u32],
    /// Global Sampler の録音源が track の tap のとき、その track と点 (snapshot を取らせる)。
    pub sampler_tap: Option<(u32, TapPoint)>,
}

/// master の段が残す表示用の値。
#[derive(Default)]
pub struct MasterMeters {
    pub limiter_gr_db: f32,
    pub readouts: Vec<(u64, common::audio_bridge::NativeReadout)>,
}

impl MasterMeters {
    #[must_use]
    pub fn new() -> Self {
        Self { limiter_gr_db: 0.0, readouts: Vec::with_capacity(crate::mixer::MAX_TRACK_METERS) }
    }

    /// 全トラックと master の内蔵 device の `(device id, 表示用の値)`。
    pub fn device_readouts<'a>(&'a self, outs: &'a [TrackOut]) -> impl Iterator<Item = (u64, common::audio_bridge::NativeReadout)> + 'a {
        outs.iter().flat_map(|o| &o.readouts).chain(&self.readouts).copied()
    }
}

/// 1 ブロックの出力の器と、流れの中の位置。
pub struct BlockIo<'a> {
    pub outs: &'a mut [TrackOut],
    pub master_l: &'a mut [f32],
    pub master_r: &'a mut [f32],
    pub meters: &'a mut MasterMeters,
    pub events: BlockEvents<'a>,
    /// 立つと、残りの job は何もせず通過する (Stop / seek で捨てた描き溜め)。
    pub cancelled: Option<&'a AtomicBool>,
    /// 出す時刻の順番 (待ち行列を選ぶ)。
    pub due: u32,
    /// 続けて流すブロックの slot (`None` = 1 ブロックだけの描画)。
    pub next_slot: Option<usize>,
}

/// master の段が触る物。
pub(super) struct MasterParts<'a> {
    pub enabled: bool,
    pub program: &'a mut ChainProgram,
    pub midi_a: &'a mut Vec<TimedNoteEvent>,
    pub midi_b: &'a mut Vec<TimedNoteEvent>,
    pub l: &'a mut [f32],
    pub r: &'a mut [f32],
    pub limiter: &'a mut MasterLimiterState,
    pub limiter_latency: bool,
    pub meters: &'a mut MasterMeters,
}

/// 1 ブロックの描画の文脈。そのブロックが終わるまで生きる (直列実行では呼び側のスタック上、並列実行では pool の器へ
/// 移して worker へポインタで渡す — 進行役は先に戻る)。可変な資源は生ポインタで持ち、手ごとに `unsafe` 引き口で借りる。
///
/// 文脈が指す物 ([`Self::referents`]) は、呼び側のスレッドのスタックに置かない — 呼び側は窓が閉じる前に戻りうる
/// (同じ module doc の規則。`AudioWorkerPool::submit` が debug build で番地を見る)。
pub struct RenderCtx<'a> {
    pub song: &'a Song,
    /// `song` と同じ snapshot の索引。
    pub index: &'a SongIndex,
    scratch: *mut TrackScratch,
    n_scratch: usize,
    outs: *mut TrackOut,
    n_outs: usize,
    programs: *mut ChainProgram,
    n_programs: usize,
    master_program: *mut ChainProgram,
    master_midi_a: *mut Vec<TimedNoteEvent>,
    master_midi_b: *mut Vec<TimedNoteEvent>,
    master_limiter: *mut MasterLimiterState,
    master_limiter_latency: bool,
    master_stage: bool,
    meters: *mut MasterMeters,
    master_l: *mut f32,
    master_r: *mut f32,
    n: usize,
    delay_lines: *mut DelayLine,
    n_delay_lines: usize,
    follower_slots: *mut FollowerSlot,
    n_followers: usize,
    follower_hists: &'a [FollowerHist],
    nodes: &'a [NodeOp],
    input_delays: &'a [u32],
    pub graph: &'a RenderGraph,
    /// plugin を依頼する pair の束 (runner ごとの借り口、`WorkerRig::lease`)。無ければ plugin は素通し。
    pub rig: Option<&'a WorkerRig>,
    pub plugin_refs: &'a PluginRefs,
    audio_renderer: Option<&'a AudioClipRenderer>,
    pub params: BufferParams<'a>,
    events: BlockEvents<'a>,
    cancelled: Option<&'a AtomicBool>,
    pub due: u32,
    pub next_slot: Option<usize>,
    _borrow: PhantomData<&'a mut Schedule>,
}

// SAFETY: 可変な資源は手ごとに排他 (module doc)。共有参照の中身 (Song / plugin_refs / 変調面 …) は buffer の間不変。
unsafe impl Send for RenderCtx<'_> {}
unsafe impl Sync for RenderCtx<'_> {}

impl<'a> RenderCtx<'a> {
    /// 文脈を組む。`io.master_l` / `io.master_r` は `params.frames` 以上。
    ///
    /// # Safety
    /// `schedule` / `scratch` / `limiter` はこのブロックが終わるまで生きて動かないこと。先に流したブロックが同じ物を
    /// 使っていてよい (触る手は辺でブロックの順に直列化される) が、それ以外から可変に触らないこと。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn new(
        song: &'a Song,
        index: &'a SongIndex,
        schedule: *mut Schedule,
        scratch: (*mut TrackScratch, usize),
        io: BlockIo<'a>,
        limiter: *mut MasterLimiterState,
        plugin_refs: &'a PluginRefs,
        audio_renderer: Option<&'a AudioClipRenderer>,
        rig: Option<&'a WorkerRig>,
        params: BufferParams<'a>,
    ) -> Self {
        let n = (params.frames as usize).min(io.master_l.len()).min(io.master_r.len());
        // SAFETY: 呼び側の契約。field の番地と `Vec` の頭 (長さ・先頭の番地) だけを読む — 中身の参照は作らない。
        unsafe {
            let programs = &mut (*schedule).track_programs;
            let delay_lines = &mut (*schedule).delay_lines;
            let follower_slots = &mut (*schedule).follower_slots;
            Self {
                song,
                index,
                scratch: scratch.0,
                n_scratch: scratch.1,
                n_outs: io.outs.len(),
                outs: io.outs.as_mut_ptr(),
                n_programs: programs.len(),
                programs: programs.as_mut_ptr(),
                master_program: &raw mut (*schedule).master_program,
                master_midi_a: &raw mut (*schedule).master_midi_a,
                master_midi_b: &raw mut (*schedule).master_midi_b,
                master_limiter: limiter,
                master_limiter_latency: (*schedule).master_limiter_latency,
                master_stage: (*schedule).master_stage,
                meters: std::ptr::from_mut(io.meters),
                master_l: io.master_l.as_mut_ptr(),
                master_r: io.master_r.as_mut_ptr(),
                n,
                n_delay_lines: delay_lines.len(),
                delay_lines: delay_lines.as_mut_ptr(),
                n_followers: follower_slots.len(),
                follower_slots: follower_slots.as_mut_ptr(),
                follower_hists: &(*schedule).follower_hists,
                nodes: &(*schedule).nodes,
                input_delays: &(*schedule).input_delay_per_track,
                graph: &(*schedule).graph,
                rig,
                plugin_refs,
                audio_renderer,
                params: BufferParams { frames: n as u32, ..params },
                events: io.events,
                cancelled: io.cancelled,
                due: io.due,
                next_slot: io.next_slot,
                _borrow: PhantomData,
            }
        }
    }

    /// このブロックは捨てられた (残りの手は何もしない)。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.is_some_and(|c| c.load(Ordering::Acquire))
    }

    /// この文脈が番地で指す物 (名前と番地) の全部。窓の規則 (器は呼び側のスレッドのスタックの値を指さない) を手の
    /// 列挙でなく機械で見るための列で、field を残らず分解する — 指す物を足すと、ここに足さない限り組めない。
    /// 空の slice の番地は dangling (どのスタックにも無い)。読むのは debug build の `audio_worker::off_stack` だけ。
    #[cfg(debug_assertions)]
    pub fn referents(&self) -> [(&'static str, usize); 41] {
        fn at<T: ?Sized>(r: &T) -> usize {
            std::ptr::from_ref(r).cast::<u8>() as usize
        }
        let Self {
            song,
            index,
            scratch,
            n_scratch: _,
            outs,
            n_outs: _,
            programs,
            n_programs: _,
            master_program,
            master_midi_a,
            master_midi_b,
            master_limiter,
            master_limiter_latency: _,
            master_stage: _,
            meters,
            master_l,
            master_r,
            n: _,
            delay_lines,
            n_delay_lines: _,
            follower_slots,
            n_followers: _,
            follower_hists,
            nodes,
            input_delays,
            graph,
            rig,
            plugin_refs,
            audio_renderer,
            params,
            events,
            cancelled,
            due: _,
            next_slot: _,
            _borrow: _,
        } = self;
        let BlockEvents { flush_notes: _, clear_ledger: _, previews, live, monitored, sampler_tap: _ } = events;
        let BufferParams {
            sample_rate: _,
            frames: _,
            playing: _,
            any_solo: _,
            recording_lanes,
            current_bpm: _,
            playhead_beats: _,
            loop_region: _,
            mod_plane,
            follower_drive,
            rows,
            native_io,
            transpose: _,
            master_gain: _,
        } = params;
        let ModTickPlaneRef { ids, col_of, values, depth_ids, depth_col_of, depths, lead: _, first_sample: _, nodes: mod_nodes } =
            mod_plane;
        let FollowerDrive { spans, first_sample: _, col_of_slot, eff, n_cols: _ } = follower_drive;
        let NativeIo { sc_listen: _, scopes, delta: _, input, chord_audition } = native_io;
        [
            ("song", at(*song)),
            ("index", at(*index)),
            ("scratch", *scratch as usize),
            ("outs", *outs as usize),
            ("master_midi_a", *master_midi_a as usize),
            ("master_midi_b", *master_midi_b as usize),
            ("master_limiter", *master_limiter as usize),
            ("meters", *meters as usize),
            ("events.previews", at(*previews)),
            ("events.live", live.map_or(0, at)),
            ("events.monitored", at(*monitored)),
            ("cancelled", cancelled.map_or(0, at)),
            ("track_programs", *programs as usize),
            ("master_program", *master_program as usize),
            ("master_l", *master_l as usize),
            ("master_r", *master_r as usize),
            ("delay_lines", *delay_lines as usize),
            ("follower_slots", *follower_slots as usize),
            ("follower_hists", at(*follower_hists)),
            ("nodes", at(*nodes)),
            ("input_delays", at(*input_delays)),
            ("graph", at(*graph)),
            ("rig", rig.map_or(0, at)),
            ("plugin_refs", at(*plugin_refs)),
            ("audio_renderer", audio_renderer.map_or(0, at)),
            ("recording_lanes", at(*recording_lanes)),
            ("mod_plane.ids", at(*ids)),
            ("mod_plane.col_of", at(*col_of)),
            ("mod_plane.values", at(*values)),
            ("mod_plane.depth_ids", at(*depth_ids)),
            ("mod_plane.depth_col_of", at(*depth_col_of)),
            ("mod_plane.depths", at(*depths)),
            ("mod_plane.nodes", at(*mod_nodes)),
            ("follower_drive.spans", at(*spans)),
            ("follower_drive.col_of_slot", at(*col_of_slot)),
            ("follower_drive.eff", at(*eff)),
            ("rows", at(*rows)),
            ("native_io.scopes.sink", scopes.map_or(0, |s| at(s.sink))),
            ("native_io.scopes.watch", scopes.map_or(0, |s| s.watch.as_ptr() as usize)),
            ("native_io.input", input.map_or(0, at)),
            ("native_io.chord_audition", chord_audition.map_or(0, at)),
        ]
    }

    // ---- 資源の引き口 ----
    // SAFETY (全部共通): 呼ぶ手が `render_graph::Resources::access` の表でその資源を書く (`_mut`) /
    // 読む手であること。同じ資源に触る手は辺で直列化されるので、返した参照が生きている間に別の runner が
    // 同じ資源へ書くことはない。

    unsafe fn scratch_mut(&self, i: u32) -> Option<&'a mut TrackScratch> {
        ((i as usize) < self.n_scratch).then(|| unsafe { &mut *self.scratch.add(i as usize) })
    }

    unsafe fn out_mut(&self, i: u32) -> Option<&'a mut TrackOut> {
        ((i as usize) < self.n_outs).then(|| unsafe { &mut *self.outs.add(i as usize) })
    }

    unsafe fn out(&self, i: u32) -> Option<&'a TrackOut> {
        ((i as usize) < self.n_outs).then(|| unsafe { &*self.outs.add(i as usize) })
    }

    unsafe fn program_mut(&self, owner: u32) -> Option<&'a mut ChainProgram> {
        if owner == MASTER_OWNER {
            return Some(unsafe { &mut *self.master_program });
        }
        ((owner as usize) < self.n_programs).then(|| unsafe { &mut *self.programs.add(owner as usize) })
    }

    unsafe fn program(&self, owner: u32) -> Option<&'a ChainProgram> {
        if owner == MASTER_OWNER {
            return Some(unsafe { &*self.master_program });
        }
        ((owner as usize) < self.n_programs).then(|| unsafe { &*self.programs.add(owner as usize) })
    }

    /// master のバスを読む (`Resources::access` で master を読む手だけ)。
    unsafe fn master(&self) -> (&'a [f32], &'a [f32]) {
        unsafe { (std::slice::from_raw_parts(self.master_l, self.n), std::slice::from_raw_parts(self.master_r, self.n)) }
    }

    unsafe fn master_mut(&self) -> (&'a mut [f32], &'a mut [f32]) {
        unsafe { (std::slice::from_raw_parts_mut(self.master_l, self.n), std::slice::from_raw_parts_mut(self.master_r, self.n)) }
    }

    /// delay line / follower は 1 つの手だけが持つ (資源にしない)。
    unsafe fn delay_line_mut(&self, k: u32) -> Option<&'a mut DelayLine> {
        ((k as usize) < self.n_delay_lines).then(|| unsafe { &mut *self.delay_lines.add(k as usize) })
    }

    unsafe fn follower_mut(&self, k: u32) -> Option<&'a mut FollowerSlot> {
        ((k as usize) < self.n_followers).then(|| unsafe { &mut *self.follower_slots.add(k as usize) })
    }

    /// tap の読み元 (scratch 系か program 系)。
    unsafe fn tap(&self, src: BufRef) -> Option<(&'a [f32], &'a [f32])> {
        unsafe { resolve_tap(src, |i| self.out(i), |o| self.program(o)) }
    }
}

/// 手 `step` を runner `slot` (callback スレッド = 0、worker i = i + 1) で実行する。
pub fn run_step(ctx: &RenderCtx<'_>, step: Step, slot: usize) {
    let sync = ctx.rig.map(|rig| rig.lease(slot));
    let p = ctx.params;
    // SAFETY: 各分岐は `Resources::access` の表どおりの資源だけを引く (module doc)。
    unsafe {
        match step {
            Step::Process(i) => {
                let (Some(track), Some(scratch), Some(out), Some(program)) =
                    (ctx.song.tracks.get(i as usize), ctx.scratch_mut(i), ctx.out_mut(i), ctx.program_mut(i))
                else {
                    return;
                };
                let input_delay = ctx.input_delays.get(i as usize).copied().unwrap_or(0);
                let out_ancestor_soloed = out.ancestor_soloed;
                process_track_owned(
                    i,
                    track,
                    scratch,
                    out,
                    program,
                    ctx.plugin_refs,
                    ctx.audio_renderer,
                    sync,
                    p.sample_rate,
                    p.frames,
                    p.playing,
                    Some(ctx.song),
                    ctx.index,
                    p.any_solo,
                    out_ancestor_soloed,
                    input_delay,
                    p.recording_lanes,
                    p.current_bpm,
                    p.playhead_beats,
                    p.loop_region,
                    p.mod_plane,
                    p.rows.track_rows(i as usize),
                    p.native_io,
                    p.transpose,
                    ctx.events,
                );
                out.capture_meters(program);
            }
            Step::Node(k) => {
                if let Some(op) = ctx.nodes.get(k as usize) {
                    run_node(ctx, op, sync);
                }
            }
            Step::Master => {
                let (l, r) = ctx.master_mut();
                let parts = MasterParts {
                    enabled: ctx.master_stage,
                    program: &mut *ctx.master_program,
                    midi_a: &mut *ctx.master_midi_a,
                    midi_b: &mut *ctx.master_midi_b,
                    l,
                    r,
                    limiter: &mut *ctx.master_limiter,
                    limiter_latency: ctx.master_limiter_latency,
                    meters: &mut *ctx.meters,
                };
                run_master_stage(ctx, parts, sync);
            }
        }
    }
}

/// `Schedule::nodes` の 1 op (旧 `execute_schedule_post_dispatch` の 1 arm)。
///
/// SAFETY: [`run_step`] と同じ (op ごとの資源は `Resources::access` の表)。
unsafe fn run_node(ctx: &RenderCtx<'_>, op: &NodeOp, sync: Option<PairLease<'_>>) {
    let (n, p, song) = (ctx.n, ctx.params, ctx.song);
    unsafe {
        match op {
            // pass 1 の手 (`Step::Process`) が担う。
            NodeOp::ProcessTrack { .. } => {}
            // clearing `Mix` (group / return の入力) と、パラアウト楽器兼バスの `MixAdditive` (pass 1 の
            // prefix が置いた自分の main の上に子を足す)。
            NodeOp::Mix { srcs, dst: BufRef::TrackScratch(t) } | NodeOp::MixAdditive { srcs, dst: BufRef::TrackScratch(t) } => {
                let clear = matches!(op, NodeOp::Mix { .. });
                if let Some(target) = ctx.out_mut(*t) {
                    mix_into(target, *t, srcs, n, clear, |s| ctx.out(s));
                }
            }
            NodeOp::Mix { srcs, dst: BufRef::Master } => {
                let (l, r) = ctx.master_mut();
                mix_into_master(srcs, l, r, n, |s| ctx.out(s));
            }
            // Pre* / chain 系の dst は emit されない (match を網羅するための arm)。
            NodeOp::Mix { .. } | NodeOp::MixAdditive { .. } => {}
            NodeOp::ProcessGroupFx { track_idx, start_op } => {
                let (Some(track), Some(scratch), Some(out), Some(program)) = (
                    song.tracks.get(*track_idx as usize),
                    ctx.scratch_mut(*track_idx),
                    ctx.out_mut(*track_idx),
                    ctx.program_mut(*track_idx),
                )
                else {
                    return;
                };
                let soloed = (out.contributor_soloed, out.ancestor_soloed);
                run_group_fx_chain(
                    *track_idx,
                    track,
                    song,
                    ctx.index,
                    scratch,
                    out,
                    program,
                    ctx.plugin_refs,
                    sync,
                    p.sample_rate,
                    p.frames,
                    p.playing,
                    p.any_solo,
                    soloed,
                    p.recording_lanes,
                    p.current_bpm,
                    p.playhead_beats,
                    p.loop_region,
                    p.mod_plane,
                    *start_op as usize,
                    p.rows.track_rows(*track_idx as usize),
                    p.native_io,
                    ctx.events,
                );
                out.capture_meters(program);
            }
            // PR3: `buf` の scratch を in-place で `delay_frames` だけ遅らせる (compile は小さい path latency の側の
            // `TrackScratch` だけを指す)。
            NodeOp::ApplyDelay { buf: BufRef::TrackScratch(i), line_idx, frames: delay } => {
                let (Some(s), Some(line)) = (ctx.out_mut(*i), ctx.delay_line_mut(*line_idx)) else {
                    return;
                };
                let n = n.min(s.track_l.len()).min(s.track_r.len());
                line.step_in_place(&mut s.track_l[..n], &mut s.track_r[..n], *delay as usize);
            }
            NodeOp::ApplyDelay { .. } => {}
            // PR4 sidechain: 読み元 (PostFader / PostFx / PreFx / chain) を plugin `device_id` の
            // `buffer_aux_in[port]` へ写し、次の `process()` で aux bus として渡させる。quarantine 中の device の
            // pd には触らない (process が走ったままの可能性がある — poisoning contract)。
            NodeOp::SidechainTap { src, device_id, aux_in_port } => {
                let port = *aux_in_port as usize;
                if port >= common::process_data::MAX_AUX_IN {
                    return;
                }
                let (Some((src_l, src_r)), Some(entry)) = (ctx.tap(*src), ctx.plugin_refs.get(device_id)) else {
                    return;
                };
                if entry.quarantined.load(Ordering::Acquire) {
                    return;
                }
                let pd = entry.plugin_ref.data_mut();
                let copy_n = n.min(src_l.len()).min(src_r.len());
                pd.buffer_aux_in[port][0][..copy_n].copy_from_slice(&src_l[..copy_n]);
                pd.buffer_aux_in[port][1][..copy_n].copy_from_slice(&src_r[..copy_n]);
                pd.aux_in_active[port] = 1;
            }
            // r.md #129: 内蔵 device (Comp / Bus Comp) の外部サイドチェインの staging。
            NodeOp::NativeSidechainTap { src, owner, native_slot } => {
                stage_native_sidechain(ctx, *src, *owner, *native_slot, n);
            }
            // パラアウト (docs/plan_paraout.md): source plugin の aux 出力 `port` (pass 1 の process が書いた
            // `buffer_aux_out`) を dst track の入力 scratch へ足す。宣言して書いた port だけが active。
            NodeOp::ParallelOutTap { device_id, port, dst_track } => {
                let port = *port as usize;
                if port >= common::process_data::MAX_AUX_OUT {
                    return;
                }
                let (Some(entry), Some(target)) = (ctx.plugin_refs.get(device_id), ctx.out_mut(*dst_track)) else {
                    return;
                };
                if entry.quarantined.load(Ordering::Acquire) {
                    return;
                }
                let pd = entry.plugin_ref.data();
                if pd.aux_out_active[port] == 0 {
                    return;
                }
                let copy_n = n.min(target.track_l.len()).min(target.track_r.len());
                for i in 0..copy_n {
                    target.track_l[i] += pd.buffer_aux_out[port][0][i];
                    target.track_r[i] += pd.buffer_aux_out[port][1][i];
                }
            }
            // PR4 aux send: 送り元の post / pre fader を、live (オートメーション込み) の send gain で return /
            // bus の scratch へ足す。
            NodeOp::MixSend { src, dst: BufRef::TrackScratch(dst_idx), src_track_idx, send_id } => {
                let (src_idx, pre_fader) = match *src {
                    BufRef::TrackScratch(i) => (i, false),
                    BufRef::PreFaderScratch(i) => (i, true),
                    _ => return,
                };
                if src_idx == *dst_idx {
                    return;
                }
                let (Some(dst), Some(src_s)) = (ctx.out_mut(*dst_idx), ctx.out(src_idx)) else {
                    return;
                };
                let contributor_soloed = src_s.contributor_soloed;
                mix_send_into(
                    dst,
                    *dst_idx,
                    src_s,
                    pre_fader,
                    song,
                    ctx.index,
                    *src_track_idx,
                    *send_id,
                    p.sample_rate,
                    p.current_bpm,
                    p.playhead_beats,
                    p.any_solo,
                    p.recording_lanes,
                    n,
                    p.rows.track_rows(*src_track_idx as usize),
                    contributor_soloed,
                );
            }
            NodeOp::MixSend { .. } => {}
            // docs/plan_modulation.md §3/§6: この source の envelope follower を確定した信号で進める。
            NodeOp::EnvelopeFollow { src, slot } => {
                let (Some((src_l, src_r)), Some(fs), Some(hist)) =
                    (ctx.tap(*src), ctx.follower_mut(*slot), ctx.follower_hists.get(*slot as usize))
                else {
                    return;
                };
                advance_follower(fs, hist, (src_l, src_r), n, *slot, p.follower_drive, p.sample_rate);
            }
            // `docs/plan_daw_screen_mv.md` P4: 可視化 device が映す音を scope (live) / 記録 (書き出し) へ。
            NodeOp::ScopeTap { src, device_id } => {
                let Some(scopes) = p.native_io.scopes else { return };
                let (l, r) = match src {
                    BufRef::Master => ctx.master(),
                    _ => match ctx.tap(*src) {
                        Some(lr) => lr,
                        None => return,
                    },
                };
                crate::graph::native::write_scope_tap(Some(scopes), *device_id, l, r, n);
            }
        }
    }
}

/// r.md #129: 内蔵 device の外部サイドチェインを `owner` の program の `natives[native_slot]` の受け皿へ写す。
/// 読み元が同じ program の chain / Parallel ならフィールドで借用を分ける。
///
/// SAFETY: [`run_step`] と同じ (読むのは `src` の資源、書くのは `Program(owner)`)。
unsafe fn stage_native_sidechain(ctx: &RenderCtx<'_>, src: BufRef, owner: u32, native_slot: u32, n: usize) {
    let slot = native_slot as usize;
    unsafe {
        match program_tap_owner(src) {
            Some(o) if o == owner => {
                let Some(ChainProgram { chains, parallels, natives, .. }) = ctx.program_mut(owner) else { return };
                let Some((l, r)) = resolve_program_tap(chains, parallels, src) else { return };
                stage_into(natives.get_mut(slot), l, r, n);
            }
            _ => {
                let (Some((l, r)), Some(dst)) = (ctx.tap(src), ctx.program_mut(owner)) else { return };
                stage_into(dst.natives.get_mut(slot), l, r, n);
            }
        }
    }
}

/// 直列トレースの順に全部の手を実行する (pool が無いとき)。
pub fn run_serial(ctx: &RenderCtx<'_>) {
    let profile = ctx.rig.map(|rig| &rig.profile);
    for &step in &ctx.graph.trace {
        let started = std::time::Instant::now();
        run_step(ctx, step, 0);
        if let Some(pf) = profile {
            pf.add_step(0, started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
        }
    }
}

/// 直列トレース `T` の `nodes` の手のうち、`keep` に合う op を順に実行する (テスト用の直列実行)。
#[cfg(test)]
pub(crate) fn run_nodes_for_test(ctx: &RenderCtx<'_>, keep: impl Fn(&NodeOp) -> bool) {
    for &step in &ctx.graph.trace {
        if let Step::Node(k) = step
            && ctx.nodes.get(k as usize).is_some_and(&keep)
        {
            run_step(ctx, step, 0);
        }
    }
}
