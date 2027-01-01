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

use common::model::{AutomationTarget, LoopRegion, MASTER_TRACK_ID, ParamStoreAt, Song, TapPoint};
use common::mod_plane::ModTickPlaneRef;
use common::song_index::SongIndex;

use crate::audio_clip_renderer::AudioClipRenderer;
use crate::engine::{PairLease, PluginRefs, WorkerRig};
use crate::graph::execute::{advance_follower, process_track_owned, run_group_fx_chain, run_master_stage};
use crate::graph::delay_line::Delay;
use crate::graph::late_values::{BlockValues, LateValues, ValuePlane};
use crate::graph::program::TrackRole;
use crate::graph::mix::{deliver_key, mix_send_into, mix_tracks, pour_into, program_tap_owner, resolve_program_tap, resolve_tap};
use crate::graph::native::NativeIo;
use crate::graph::render_graph::{RenderGraph, Step};
use crate::graph::schedule::MASTER_OWNER;
use crate::buffer_tempo::BufferTempo;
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
    /// buffer の頭の bpm。
    pub current_bpm: f32,
    /// buffer の中のテンポ (`ModTickRunner::buffer_tempo`)。クリップの音は、続きの buffer と切れ目なくつながるようこれで進める。
    pub tempo: BufferTempo,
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

/// 流した後に進行役が書き足す、生で弾くトラックのノート (`(トラックの id, ノート)`)。札を取る前 (`AudioWorkerPool::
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
    pub unsafe fn push(&self, track_id: u32, event: NoteTransition) {
        let v = unsafe { &mut *self.0.get() };
        if v.len() < v.capacity() {
            v.push((track_id, event));
        }
    }

    pub fn clear(&mut self) {
        self.0.get_mut().clear();
    }
}

/// ブロックの頭で、鳴っている note をどこまで止めるか。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum FlushNotes {
    #[default]
    Keep,
    /// ループの折返し: 曲の拍で鳴っている音だけ。セルは折返しをまたいで続くので、止めない (止めると鳴り直す)。
    Wrapped,
    /// Stop / seek / 描き溜めの取り消し: 全部。
    All,
}

/// ブロックの頭で起きること。書き出しは既定値 (何も起きない)。
#[derive(Clone, Copy, Default)]
pub struct BlockEvents<'a> {
    pub flush_notes: FlushNotes,
    /// 発音台帳だけを空にする (Play)。
    pub clear_ledger: bool,
    /// 鍵盤プレビューのノート (`(トラックの id, ノート)`)。
    pub previews: &'a [(u32, NoteTransition)],
    pub live: Option<&'a LiveNotes>,
    /// デバイス入力をチェーンの入口へ足すトラック。
    pub monitored: &'a [u32],
    /// Global Sampler の録音源が track の tap のとき、その track と点 (snapshot を取らせる)。
    pub sampler_tap: Option<(u32, TapPoint)>,
    /// ブロックの番号 (先に集めたノートがこのブロックの物かを見分ける。[`super::notes::Collected`])。
    pub number: u64,
    /// 曲の続きを描かない拍 (ループの端 / 書き出す範囲の終わり)。そこ以降に書いたノートは、早く鳴るずれがあっても手前で
    /// 鳴り出さない。
    pub ends_at: Option<f64>,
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
    /// 出す時刻の順番 = デバイスの回 (待ち行列を選ぶ)。同じ回に出すブロックは同じ値。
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
    send_gains: *mut LateValues,
    n_send_gains: usize,
    follower_slots: *mut FollowerSlot,
    n_followers: usize,
    follower_hists: &'a [FollowerHist],
    nodes: &'a [NodeOp],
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
            let send_gains = &mut (*schedule).send_gains;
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
                n_send_gains: send_gains.len(),
                send_gains: send_gains.as_mut_ptr(),
                n_followers: follower_slots.len(),
                follower_slots: follower_slots.as_mut_ptr(),
                follower_hists: &(*schedule).follower_hists,
                nodes: &(*schedule).nodes,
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
    pub fn referents(&self) -> [(&'static str, usize); 44] {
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
            send_gains,
            n_send_gains: _,
            follower_slots,
            n_followers: _,
            follower_hists,
            nodes,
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
        let BlockEvents { flush_notes: _, clear_ledger: _, previews, live, monitored, sampler_tap: _, number: _, ends_at: _ } = events;
        let BufferParams {
            sample_rate: _,
            frames: _,
            playing: _,
            any_solo: _,
            recording_lanes,
            current_bpm: _,
            tempo: _,
            playhead_beats: _,
            loop_region: _,
            mod_plane,
            follower_drive,
            rows,
            native_io,
            transpose: _,
            master_gain: _,
        } = params;
        let ModTickPlaneRef { ids, col_of, values, depth_ids, depth_col_of, depths, depth_bases, note_cols, note_params, lead: _, first_sample: _, wrapped: _, nodes: mod_nodes } =
            mod_plane;
        let FollowerDrive { spans, first_sample: _, col_of_slot, eff, n_cols: _ } = follower_drive;
        let NativeIo { sc_listen: _, scopes, delta: _, input, chord_audition, rings_bypassed: _ } = native_io;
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
            ("send_gains", *send_gains as usize),
            ("follower_slots", *follower_slots as usize),
            ("follower_hists", at(*follower_hists)),
            ("nodes", at(*nodes)),
            ("graph", at(*graph)),
            ("rig", rig.map_or(0, at)),
            ("plugin_refs", at(*plugin_refs)),
            ("audio_renderer", audio_renderer.map_or(0, at)),
            ("recording_lanes", at(*recording_lanes)),
            ("mod_plane.ids", at(*ids)),
            ("mod_plane.col_of", at(*col_of)),
            ("mod_plane.values", at(*values)),
            ("mod_plane.note_cols", at(*note_cols)),
            ("mod_plane.note_params", at(*note_params)),
            ("mod_plane.depth_ids", at(*depth_ids)),
            ("mod_plane.depth_col_of", at(*depth_col_of)),
            ("mod_plane.depths", at(*depths)),
            ("mod_plane.depth_bases", at(*depth_bases)),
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

    /// op の遅延線。遅延線 / 送りの線 / follower は 1 つの手だけが持つ (資源にしない)。
    unsafe fn delay_mut(&self, delay: Option<Delay>) -> Option<&'a mut DelayLine> {
        let line = delay?.line as usize;
        (line < self.n_delay_lines).then(|| unsafe { &mut *self.delay_lines.add(line) })
    }

    unsafe fn send_gain_mut(&self, k: Option<u32>) -> Option<&'a mut LateValues> {
        let k = k? as usize;
        (k < self.n_send_gains).then(|| unsafe { &mut *self.send_gains.add(k) })
    }

    unsafe fn follower_mut(&self, k: u32) -> Option<&'a mut FollowerSlot> {
        ((k as usize) < self.n_followers).then(|| unsafe { &mut *self.follower_slots.add(k as usize) })
    }

    /// `dst` へ合流するトラック `i` の出口。`dst` 自身は返さない (書いている器を読まない)。
    unsafe fn source(&self, i: u32, dst: BufRef) -> Option<&'a TrackOut> {
        if dst == BufRef::TrackScratch(i) { None } else { unsafe { self.out(i) } }
    }

    /// tap の読み元 (scratch 系か program 系)。
    unsafe fn tap(&self, src: BufRef) -> Option<(&'a [f32], &'a [f32])> {
        unsafe { resolve_tap(src, |i| self.out(i), |o| self.program(o)) }
    }
}

impl RenderCtx<'_> {
    /// つまみの値の線を進めるのに使う、このブロックの曲の側。
    fn block_values(&self) -> BlockValues<'_> {
        let p = &self.params;
        BlockValues {
            song: self.song,
            index: self.index,
            rows: p.rows,
            plane: p.mod_plane,
            recording_lanes: p.recording_lanes,
            playing: p.playing,
            playhead_beats: p.playhead_beats,
            bpm: p.current_bpm,
            loop_region: p.loop_region,
            sample_rate: p.sample_rate,
            frames: p.frames,
        }
    }

    /// `program` のつまみの値の線を 1 ブロックぶん進めて取り出す (走らせる間は program と別に借りる。終えたら戻す)。
    pub(super) fn advance_late(&self, program: &mut ChainProgram, at: ParamStoreAt) -> LateValues {
        let mut late = std::mem::take(&mut program.late);
        late.advance(at, &self.block_values());
        late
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
                let out_ancestor_soloed = out.ancestor_soloed;
                let late = ctx.advance_late(program, ParamStoreAt::Track(i));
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
                    p.recording_lanes,
                    p.current_bpm,
                    p.tempo,
                    p.playhead_beats,
                    p.loop_region,
                    ValuePlane::new(p.mod_plane, &late),
                    p.rows.track_rows(i as usize),
                    p.native_io,
                    p.transpose,
                    ctx.events,
                );
                program.late = late;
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

/// `Schedule::nodes` の 1 op。
///
/// SAFETY: [`run_step`] と同じ (op ごとの資源は `Resources::access` の表)。
unsafe fn run_node(ctx: &RenderCtx<'_>, op: &NodeOp, sync: Option<PairLease<'_>>) {
    let (n, p, song) = (ctx.n, ctx.params, ctx.song);
    unsafe {
        match op {
            // `Step::Process` が担う。
            NodeOp::ProcessTrack { .. } => {}
            NodeOp::Mix { srcs, dst } => {
                let (l, r) = match *dst {
                    BufRef::TrackScratch(t) => match ctx.out_mut(t) {
                        Some(out) => (&mut out.track_l[..n], &mut out.track_r[..n]),
                        None => return,
                    },
                    _ => ctx.master_mut(),
                };
                l.fill(0.0);
                r.fill(0.0);
                mix_tracks(srcs, (l, r), |s| ctx.source(s, *dst), |d| ctx.delay_mut(d));
            }
            NodeOp::MixAdditive { srcs, dst, own } => {
                let Some(out) = ctx.out_mut(*dst) else { return };
                let (l, r) = (&mut out.track_l[..n], &mut out.track_r[..n]);
                if let Some(line) = ctx.delay_mut(*own) {
                    line.step_in_place(l, r);
                }
                mix_tracks(srcs, (l, r), |s| ctx.source(s, BufRef::TrackScratch(*dst)), |d| ctx.delay_mut(d));
            }
            NodeOp::ProcessGroupFx { track_idx } => {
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
                // 楽器兼 group は、頭の区間がもう進めている。
                let late = match program.role {
                    TrackRole::Bus => ctx.advance_late(program, ParamStoreAt::Track(*track_idx)),
                    _ => std::mem::take(&mut program.late),
                };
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
                    ValuePlane::new(p.mod_plane, &late),
                    p.rows.track_rows(*track_idx as usize),
                    p.native_io,
                    ctx.events,
                );
                program.late = late;
                out.capture_meters(program);
            }
            NodeOp::Key { src, owner, to, delay } => {
                // 読み元が同じ program なら、フィールドで借用を分ける。
                let (key, program) = match program_tap_owner(*src) {
                    Some(o) if o == *owner => {
                        let Some(ChainProgram { chains, parallels, natives, .. }) = ctx.program_mut(*owner) else { return };
                        (resolve_program_tap(chains, parallels, *src), Some(natives))
                    }
                    _ => (ctx.tap(*src), ctx.program_mut(*owner).map(|p| &mut p.natives)),
                };
                let Some(natives) = program else { return };
                deliver_key(*to, ctx.plugin_refs, natives, key, ctx.delay_mut(*delay), n);
            }
            // パラアウト (docs/plan_paraout.md): 書いた port だけが active。quarantine 中の device の pd は読まない。
            NodeOp::ParallelOutTap { device_id, port, dst_track, delay, .. } => {
                let Some(target) = ctx.out_mut(*dst_track) else { return };
                let port = *port as usize;
                let entry = ctx.plugin_refs.get(device_id).filter(|e| !e.quarantined.load(Ordering::Acquire));
                let src = entry.map(|e| e.plugin_ref.data()).and_then(|pd| {
                    let [l, r] = pd.buffer_aux_out.get(port).filter(|_| pd.aux_out_active[port] != 0)?;
                    Some((&l[..], &r[..]))
                });
                pour_into((&mut target.track_l[..n], &mut target.track_r[..n]), src, ctx.delay_mut(*delay));
            }
            // PR4 aux send: 送り元の post / pre fader を、live (オートメーション込み) の send gain で return /
            // bus の scratch へ足す。
            NodeOp::MixSend { src_track_idx, dst: dst_idx, send_id, delay, gain, .. } => {
                if src_track_idx == dst_idx {
                    return;
                }
                let src = op.tap().and_then(|src| ctx.tap(src));
                let (Some(dst), Some(src), Some(src_s)) = (ctx.out_mut(*dst_idx), src, ctx.out(*src_track_idx)) else {
                    return;
                };
                let contributor_soloed = src_s.contributor_soloed;
                // 聞こえない間も進める (鳴り始めたときに古い値を出さない)。
                let mut late = ctx.send_gain_mut(*gain);
                if let Some(late) = &mut late {
                    late.advance(ParamStoreAt::Track(*src_track_idx), &ctx.block_values());
                }
                let values = late.map_or(p.mod_plane.into(), |late| ValuePlane::new(p.mod_plane, late));
                mix_send_into(
                    dst,
                    *dst_idx,
                    src,
                    ctx.delay_mut(*delay),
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
                    values,
                );
            }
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
