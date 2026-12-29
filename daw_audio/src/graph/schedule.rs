//! Schedule + NodeOp + BufRef.
//!
//! A `Schedule` is the compiled execution plan that the audio thread
//! steps through every buffer. It owns its delay lines and the device
//! programs' scratch so the RT path never allocates.
//!
//! v29 (`docs/plan_arch_refactor.md` §1): plugin を参照する op は
//! `(track, device_index)` の positional key ではなく **安定 device id**
//! (`PluginInstance::id`) を compile 時に焼き込む。engine はそれで
//! `plugin_refs` (device_id → shmem) を直接引く。

use std::collections::HashMap;

use common::model::SendMode;

use super::delay_line::{Delay, DelayLine};
use super::late_values::LateValues;
use crate::engine_shared::RecordingLanes;
use super::program::{ChainProgram, KeyTo, TrackRole};
use super::render_graph::BLOCK_SLOTS;

/// Reference to a stereo audio buffer.
///
/// `BufRef` is the only way `NodeOp` describes inputs and outputs; the
/// schedule executor resolves it to a concrete buffer (per-track scratch,
/// the master bus, or a snapshot inside a `ChainProgram`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BufRef {
    /// A track's post-fader buffer (`mixer::TrackOut::track_l/r`).
    /// Indexed by song-track index.
    TrackScratch(u32),
    /// The master bus output.
    Master,
    /// A track's **pre-fader** scratch (after its fx chain, before the
    /// volume / pan strip). Written by `ProcessTrack` / `ProcessGroupFx`
    /// and read by a pre-fader `MixSend` and by keys / followers tapping
    /// `TapPoint::PostFx`. Indexed by song-track index.
    PreFaderScratch(u32),
    /// A track's **pre-FX** scratch (after the instrument, before the
    /// first FX: `ChainProgram::pre_fx_op`). Captured by `ProcessTrack` /
    /// `ProcessGroupFx` (`execute::run_track_chain`), and read by a key / `EnvelopeFollow` whose tap
    /// point is `TapPoint::PreFx`. Indexed by song-track index, parallel to
    /// `TrackScratch`. docs/plan_modulation_followups.md §1.
    PreFxScratch(u32),
    /// r.md #110 Parallel: `owner` (song-track index、master は [`MASTER_OWNER`]) の
    /// program の chain `slot` の **PostFx** snapshot (device 通過後・gain/pan 前)。
    ChainPostFx { owner: u32, slot: u32 },
    /// 同 chain の **PostFader** snapshot (gain/pan/mute 後)。
    ChainPostFader { owner: u32, slot: u32 },
    /// 同 program の Parallel `slot` の入力 (= その Parallel の全 chain の `PreFx`)。
    ParallelInput { owner: u32, slot: u32 },
    /// r.md #112: 同 program の Parallel `slot` の `Split` 出力 `output` (= その chain の `PreFx`)。
    ParallelOutput { owner: u32, slot: u32, output: u8 },
}

/// `BufRef::Chain* { owner }` / `ParallelInput { owner }` で master program を指す sentinel。
pub const MASTER_OWNER: u32 = u32::MAX;

/// A unit of work in a `Schedule`。`Schedule::nodes` は依存の順に並んでいて、その順に回せば 1 ブロックが描ける
/// (並列実行は [`super::render_graph`] が同じ並びから辺を作る)。
///
/// 音を合流させる / 届ける op の `delay` = 一番遅い相手に揃えるために、読んだ音を遅らせる量
/// (`compile::wires` が位置から決める)。読み元の器そのものは書き換えない。
#[derive(Debug, Clone)]
pub enum NodeOp {
    /// トラックの頭の区間 (`docs/plan_parallel_graph.md` §1): シーケンサ → クリップの音 → device 列
    /// `[..ChainProgram::head_end]`。leaf はフェーダーまで、楽器兼 group は楽器の段まで。
    ProcessTrack { track_idx: u32 },

    /// 後ろの区間 (group / return / パラアウト先 / 楽器兼 group): 合流した音に device 列
    /// `[ChainProgram::head_end..]` とフェーダーを掛ける。
    ProcessGroupFx { track_idx: u32 },

    /// トラックの出口 `srcs` を `dst` (トラックの器か master のバス) へ足し合わせる。器は先に空にする。
    Mix { srcs: Vec<(u32, Option<Delay>)>, dst: BufRef },

    /// 楽器兼 group (`docs/plan_paraout.md`) の合流: 器にある自分の音 (楽器の段の出口) を `own` だけ遅らせ、その上に
    /// `srcs` を足す。
    MixAdditive { srcs: Vec<(u32, Option<Delay>)>, dst: u32, own: Option<Delay> },

    /// 鍵 (サイドチェイン) を、別の program の device へ届ける (同じ program の中は `ChainOp::Key`)。`owner` = 受ける
    /// device の持ち主 (song-track index、master は [`MASTER_OWNER`])。受ける区間の手前に積む。読み元が後に鳴る
    /// (循環する配線・master を読む鍵) ときだけ、前のブロックの音を届ける形に積む (`compile::wires`)。
    Key { src: BufRef, owner: u32, to: KeyTo, delay: Option<Delay> },

    /// PR4 aux send: accumulate the source track's post- or pre-fader
    /// buffer (`mode`) into the destination return / bus track `dst` scaled by the **live, per-sample-ramped** send gain of
    /// the send with stable id `send_id` on `song.tracks[src_track_idx]`.
    /// Emitted **after** the dst's clearing `Mix` (so it accumulates on top
    /// of any children) and **before** the dst's `ProcessGroupFx`. The gain
    /// is read live (not baked into the schedule) so knob drags / `SendGain`
    /// automation apply without recompiling, and a disabled send contributes
    /// silence. v29: `send_id` は `Send::id` (安定 id)。
    ///
    /// `gain` = 送り元の音が遅れているときの、`SendGain` のカーブの線 ([`Schedule::send_gains`] の index)。
    MixSend { src_track_idx: u32, mode: SendMode, dst: u32, send_id: u32, delay: Option<Delay>, gain: Option<u32> },

    /// パラアウト (`docs/plan_paraout.md`): `owner` (song-track index か [`MASTER_OWNER`]) の plugin `device_id` が
    /// aux 出力 `port` (`pd.buffer_aux_out[port]`) に書いた音を、`dst_track` の合流へ足す。plugin が合流より後に
    /// 鳴る (循環する配線・master の plugin) なら、読むのは前のブロックの音。
    ParallelOutTap { owner: u32, device_id: u64, port: u8, dst_track: u32, delay: Option<Delay> },

    /// docs/plan_modulation.md §3: advance the envelope follower for
    /// `ModSource` at `slot` over `src`'s final scratch. Emitted at the end
    /// of the schedule (all scratches are settled) since the follower only
    /// produces a control-rate scalar — it never feeds back into the audio
    /// graph. `slot` は `Schedule::follower_slots` / `follower_keys`
    /// の index。**この slot 番号は schedule の内部表現であって、
    /// 外へ出るときは必ず `follower_keys[slot]` (= `ModSource::id`) に変換する**
    /// (`common/src/mod_plane.rs`、アーキ不変条件 1)。
    EnvelopeFollow { src: BufRef, slot: u32 },
    /// `docs/plan_daw_screen_mv.md` P4: 可視化 device `device_id` が映す音 (`src` = トラックの post-fader /
    /// master のバス) を device scope の slot へ書く。schedule の末尾 (全部の音が確定した後) に積む。
    ScopeTap { src: BufRef, device_id: u64 },
}

impl NodeOp {
    /// 途中の音を読む op の読み元 (合流するトラックの出口は除く)。
    #[must_use]
    pub fn tap(&self) -> Option<BufRef> {
        match *self {
            Self::Key { src, .. } | Self::EnvelopeFollow { src, .. } | Self::ScopeTap { src, .. } => Some(src),
            Self::MixSend { src_track_idx, mode: SendMode::PostFader, .. } => Some(BufRef::TrackScratch(src_track_idx)),
            Self::MixSend { src_track_idx, mode: SendMode::PreFader, .. } => Some(BufRef::PreFaderScratch(src_track_idx)),
            Self::ProcessTrack { .. }
            | Self::ProcessGroupFx { .. }
            | Self::Mix { .. }
            | Self::MixAdditive { .. }
            | Self::ParallelOutTap { .. } => None,
        }
    }
}

/// [`Schedule::delay_lines`] の安定した鍵 (`docs/plan_arch_refactor.md` §5 D: 再 compile を跨ぐ状態移送)。
/// トラック / 送り / device は Song 上の安定 id。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DelayKey {
    /// 合流するトラックの出口 (1 トラックが流れ込む group か master は 1 つ)。
    MixSrc { track_id: u32 },
    /// 楽器兼 group の合流での自分の音。
    MixDst { track_id: u32 },
    Send { track_id: u32, send_id: u32 },
    ParallelOut { device_id: u64, port: u8 },
    /// 別の program から届く鍵 (受ける device と port。内蔵 device の port は 0)。
    Key { device_id: u64, port: u8 },
}

/// 測る場所ごとの、曲の位置からの遅れ (samples)。
#[derive(Debug, Clone, Default)]
pub struct TapLatency {
    /// `song.tracks` と同じ並びの、トラックの出口。
    pub tracks: Vec<u32>,
    /// 音を通す device の id → その処理位置、可視化 device id → 映す音の読み元 (`NodeOp::ScopeTap::src`)。
    pub devices: HashMap<u64, u32>,
    /// master の出口 (= `Schedule::master_latency_samples`)。
    pub master: u32,
}

/// 1 ブロックの、内蔵 device の `(device id, 表示用の値)`。
pub type MeterBuf = Vec<(u64, common::audio_bridge::NativeReadout)>;

/// Compiled, immutable execution plan. Compiled **off the RT thread**
/// (`main.rs` の publish 経路 / export) and delivered to the audio thread
/// inside an `RtBundle` via a wait-free SPSC ring; the RT thread swaps it
/// in with zero allocation and ships the superseded one back for
/// off-thread disposal.
pub struct Schedule {
    /// [`Self::reserve_meter_bufs`] (`(program の持ち主, ブロックごとの器)`)。
    pub meter_bufs: Vec<(u32, Vec<MeterBuf>)>,
    /// Ordered list of node ops to execute this buffer.
    pub nodes: Vec<NodeOp>,
    /// PDC delay-line pool (PR3). `nodes` の op の [`Delay::line`] が指す。
    pub delay_lines: Vec<DelayLine>,
    /// `delay_lines` と平行な stable key (§5 D 状態移送用)。
    pub delay_keys: Vec<DelayKey>,
    /// 遅れのある送り元の `SendGain` の線。送りの手は送り元の program を読めない (次のブロックの手が先に進めうる) ので、
    /// 送りごとに持つ。
    pub send_gains: Vec<LateValues>,
    /// `send_gains` と平行な `(送り元の track id, send id)`。
    pub send_gain_keys: Vec<(u32, u32)>,
    /// docs/plan_modulation.md §3: per-`ModSource` envelope follower state +
    /// baked coefficients, indexed by slot。`NodeOp::EnvelopeFollow { slot, .. }`
    /// advances `follower_slots[slot].env` each buffer; engine はそれを
    /// `follower_keys[slot]` (= `ModSource::id`) と組にして変調値面へ載せる
    /// (`crate::mod_tick::eval_plane`)。再 compile 時は `adopt_state_from` が
    /// 同じ stable id で走行状態を移送する。
    pub follower_slots: Vec<super::follower::FollowerSlot>,
    /// `follower_slots` と平行な、変調が読む envelope の記録。
    pub follower_hists: Vec<super::follower::FollowerHist>,
    /// `follower_slots` と平行な stable `ModSource::id` (§5 D 状態移送用)。
    /// `0` は未採番 sentinel (移送対象外)。
    pub follower_keys: Vec<u32>,
    /// master **出力** に現れる PDC 遅延量 (samples) = master の合流 → fx chain → Limiter の先読みを通った後の位置。
    ///
    /// 言い換えると `master_buffer[P]` に載っているのは曲位置 `P - master_latency_samples`
    /// の音、という写像の遅延量。
    ///
    /// r.md #39 の消費者は 2 つ:
    /// - metronome click は `render_master_buffer` の **後** (= master fx を通さずに) 重ねる
    ///   ので、この値だけ参照位置を戻して他の音と同じ時間軸に揃える
    ///   (REAPER / Ardour もメトロノームを遅延補償の対象にする)。
    /// - WAV 書き出しはこの値だけ書き始めを後ろへずらす (= 先頭の遅延ぶんを捨てる)。
    ///   でないと書き出した wav が丸ごと後ろへずれ、stem を貼り戻すとダブる。
    pub master_latency_samples: u32,
    /// 書き出しが記録を WAV に揃えるための、測る場所ごとの遅れ。
    pub tap_latency: TapLatency,
    /// r.md #129: master のフェーダー後 Limiter の先読み遅延を焼いたか
    /// (= `Song::master_limiter_latency_active`: 静的 ON または On レーン / 変調)。
    /// `MasterLimiterState::process` はこの値で遅延を通すかを決めるので、PDC の会計
    /// (`master_latency_samples` の limiter 項) と実際の遅延が食い違わない (§18-G)。
    pub master_limiter_latency: bool,
    /// master の段 (fx chain → SC Listen の置換 → master 音量 → Limiter) を通すか
    /// (`RenderScope::master`、compile 時に焼く)。`false` は全 track の合流をそのまま出力にする (bounce)。
    pub master_stage: bool,
    /// r.md #110 Parallel: track index 順の展開済み device 列 (`docs/plan_parallel.md` §4.1)。
    /// `ProcessTrack` / `ProcessGroupFx` の両方がこれを走らせる。
    /// scratch (Parallel / chain slot、device 列の中の delay line) も program が所有する。
    pub track_programs: Vec<ChainProgram>,
    /// master fx chain の program (`track_id = MASTER_TRACK_ID`)。
    pub master_program: ChainProgram,
    /// master program を走らせるときの MIDI バス (master は note を持たないので常に
    /// 空だが、walker の契約上バスが要る)。容量 `MAX_EVENTS` で確保済み。
    pub master_midi_a: Vec<crate::sequencer::TimedNoteEvent>,
    pub master_midi_b: Vec<crate::sequencer::TimedNoteEvent>,
    /// 1 buffer の処理 (track 本体と `nodes`) の依存グラフと、その RT 作業領域
    /// (`docs/plan_parallel_graph.md`)。`nodes` と同じ compile で組む。
    pub graph: super::render_graph::RenderGraph,
    /// solo の透過規則の表 (track index 順)。**render の間は読むだけ** — program (走行状態) とは別に持つので、
    /// 並列実行で ある program を書いている手と、表を読む手 (`MixSend`) が同じ資源を奪い合わない。
    pub solo: SoloTables,
    /// 再 compile 跨ぎの状態移送で、この schedule が「旧」になったときに引く鍵の索引 ([`Self::index_state_keys`])。
    pub state_keys: ScheduleKeys,
}

/// solo の透過規則 (index = song-track index)。配線は compile 時に辺の表へ焼き、どの track が透過するかは
/// **buffer ごとに** その buffer の `solo` から 1 回だけ解く ([`Self::resolve`]、トラック数 + 辺数に比例)。RT で Song の
/// 配線を歩かず、track ごとに推移閉包を舐めもしない (`docs/plan_unbounded_tracks.md` §2.3)。
///
/// 規則は 2 つ:
/// - その track へ **流れ込む** track (子 → group、send 元 → return、send の有効 / 無効を問わない) のどれかが solo なら、
///   solo でない bus も透過する — 「あるトラックを solo すると、そのトラックが送っている reverb / delay の **リターン** も
///   生かす」Ableton 準拠の挙動。
/// - 祖先 group (`parent_group_id` を辿る) のどれかが solo なら透過する — folder solo。
///
/// r.md #131: 実効的に無効なトラックは solo の判定に数えない (`solo_counts`、`Song::solo_counts` と同じ規則)。
/// 流れ込む辺も有効なトラック同士だけ (compile の `Topology` がそう組む)。
#[derive(Debug, Default)]
pub struct SoloTables {
    /// 辺 (流れ込む側 → 受け取る側) を流れ込む側の順に: `flows_to[flows_start[i]..flows_start[i + 1]]`。
    flows_start: Vec<u32>,
    flows_to: Vec<u32>,
    /// song-track index → その track の `solo` を数えるか (= 実効的に有効)。
    solo_counts: Vec<bool>,
    /// 親 group (`u32::MAX` = 無し)。
    parent: Vec<u32>,
    /// 親が子より先に来る並び (祖先の solo を 1 周で子へ降ろす)。
    parent_first: Vec<u32>,
    /// 直近の [`Self::resolve`] の解 (流れ込む track に solo がある / 祖先 group に solo がある)。
    contributor_soloed: Vec<bool>,
    ancestor_soloed: Vec<bool>,
    /// [`Self::resolve`] の作業領域 (容量 2 × トラック数)。
    stack: Vec<u32>,
}

/// track `i` の solo を数えるか。表の外 (compile 前の空の表) は数える (= 無効化を知らない既定)。
fn counts(solo_counts: &[bool], i: usize) -> bool {
    solo_counts.get(i).copied().unwrap_or(true)
}

impl SoloTables {
    /// `flows` = 辺 (流れ込む側, 受け取る側)、`parent[i]` = track `i` の親 group、`enabled[i]` = track `i` が
    /// 実効的に有効か (off-thread)。
    #[must_use]
    pub fn build(flows: impl Iterator<Item = (u32, u32)>, parent: Vec<Option<u32>>, enabled: Vec<bool>) -> Self {
        let n = parent.len();
        let mut edges: Vec<(u32, u32)> = flows.filter(|&(from, to)| (from as usize) < n && (to as usize) < n).collect();
        edges.sort_unstable();
        edges.dedup();
        let mut flows_start = vec![0u32; n + 1];
        for &(from, _) in &edges {
            flows_start[from as usize + 1] += 1;
        }
        for i in 0..n {
            flows_start[i + 1] += flows_start[i];
        }
        let parent: Vec<u32> = parent.into_iter().map(|p| p.filter(|&p| (p as usize) < n).unwrap_or(u32::MAX)).collect();
        let mut kids: Vec<Vec<u32>> = vec![Vec::new(); n];
        for (i, &p) in parent.iter().enumerate() {
            if p != u32::MAX {
                kids[p as usize].push(i as u32);
            }
        }
        // 根から幅優先 (親の循環は compile が弾くので、全 track が並ぶ)。
        let mut parent_first: Vec<u32> = (0..n as u32).filter(|&i| parent[i as usize] == u32::MAX).collect();
        let mut at = 0;
        while at < parent_first.len() {
            let p = parent_first[at] as usize;
            parent_first.extend_from_slice(&kids[p]);
            at += 1;
        }
        Self {
            flows_start,
            flows_to: edges.into_iter().map(|(_, to)| to).collect(),
            solo_counts: (0..n).map(|i| enabled.get(i).copied().unwrap_or(true)).collect(),
            parent,
            parent_first,
            contributor_soloed: vec![false; n],
            ancestor_soloed: vec![false; n],
            stack: Vec::with_capacity(2 * n),
        }
    }

    /// この buffer の `solo` から透過を解く。dispatch の前 (callback スレッド、表を読む手が走る前) に呼ぶ。
    /// RT 安全: 確保済みの表の書き換えのみ。
    pub fn resolve(&mut self, song: &common::model::Song) {
        let Self { flows_start, flows_to, solo_counts, parent, parent_first, contributor_soloed, ancestor_soloed, stack } =
            self;
        let soloed = |i: usize| counts(solo_counts, i) && song.tracks.get(i).is_some_and(|t| t.solo);
        // 流れ込む側: solo の track から辺を前へ辿って届く track に印を付ける。
        contributor_soloed.fill(false);
        stack.clear();
        stack.extend((0..contributor_soloed.len() as u32).filter(|&i| soloed(i as usize)));
        while let Some(from) = stack.pop() {
            let (a, b) = (flows_start[from as usize] as usize, flows_start[from as usize + 1] as usize);
            for &to in &flows_to[a..b] {
                if !std::mem::replace(&mut contributor_soloed[to as usize], true) {
                    stack.push(to);
                }
            }
        }
        // 祖先: 親が先に解けている並びで、親の solo か親の祖先の solo を子へ降ろす。
        ancestor_soloed.fill(false);
        for &i in parent_first.iter() {
            let p = parent[i as usize];
            if p != u32::MAX {
                ancestor_soloed[i as usize] = soloed(p as usize) || ancestor_soloed[p as usize];
            }
        }
    }

    /// この buffer に数える solo が 1 つでもあるか (無効トラックの solo は数えない)。RT 安全: 走査のみ。
    #[must_use]
    pub fn any_solo(&self, song: &common::model::Song) -> bool {
        song.tracks.iter().enumerate().any(|(i, t)| t.solo && counts(&self.solo_counts, i))
    }

    /// track `i` の (流れ込む track に solo がある, 祖先 group に solo がある) — 直近の [`Self::resolve`] の解。範囲外は無し。
    #[must_use]
    pub fn of(&self, i: u32) -> (bool, bool) {
        let i = i as usize;
        (self.contributor_soloed.get(i).copied().unwrap_or(false), self.ancestor_soloed.get(i).copied().unwrap_or(false))
    }
}

impl Schedule {
    /// 表示用の値を publish する内蔵 device が [`crate::mixer::MAX_TRACK_METERS`] を越える program の、描き溜めるブロックごとの
    /// 器を用意する (off-RT。差し込みが slot の器と入れ替える)。
    pub fn reserve_meter_bufs(&mut self) {
        let owners = self.track_programs.iter().enumerate().map(|(i, p)| (i as u32, p));
        self.meter_bufs = owners
            .chain([(MASTER_OWNER, &self.master_program)])
            .map(|(owner, p)| (owner, p.natives.iter().filter(|ns| ns.meter).count()))
            .filter(|&(_, n)| n > crate::mixer::MAX_TRACK_METERS)
            .map(|(owner, n)| (owner, (0..BLOCK_SLOTS).map(|_| Vec::with_capacity(n)).collect()))
            .collect();
    }

    /// 表示用の値を publish する内蔵 device の数 (track の program + master)。telemetry 面の容量の要求
    /// (`docs/plan_unbounded_tracks.md` §3)。
    #[must_use]
    pub fn native_meter_count(&self) -> usize {
        self.track_programs
            .iter()
            .chain(std::iter::once(&self.master_program))
            .flat_map(|p| p.natives.iter())
            .filter(|ns| ns.meter)
            .count()
    }

    pub fn empty() -> Self {
        Self {
            meter_bufs: Vec::new(),
            nodes: Vec::new(),
            delay_lines: Vec::new(),
            delay_keys: Vec::new(),
            send_gains: Vec::new(),
            send_gain_keys: Vec::new(),
            follower_slots: Vec::new(),
            follower_hists: Vec::new(),
            follower_keys: Vec::new(),
            master_latency_samples: 0,
            tap_latency: TapLatency::default(),
            master_limiter_latency: false,
            master_stage: true,
            track_programs: Vec::new(),
            master_program: ChainProgram::empty(common::model::MASTER_TRACK_ID),
            master_midi_a: Vec::with_capacity(crate::mixer::MAX_EVENTS),
            master_midi_b: Vec::with_capacity(crate::mixer::MAX_EVENTS),
            graph: super::render_graph::RenderGraph::default(),
            solo: SoloTables::default(),
            state_keys: ScheduleKeys::default(),
        }
    }

    /// §5 D (plan_arch_refactor): topology 再 compile 時の状態移送。旧
    /// schedule から DelayLine (PDC ring の内容) と FollowerSlot (env) を
    /// stable key で引き継ぐ。
    ///
    /// **RT thread 上で呼ばれる** (`ProjectRt::install_bundle` の install
    /// 時)。live の走行状態 (ring の音声履歴 / env) は RT だけが持つので、
    /// off-thread では移送できない — ここで行う操作は `Vec` の `mem::swap`
    /// (ポインタ交換) と f32 コピーだけで、alloc / free / lock は無い。
    /// 突き合わせは旧 schedule の鍵の索引 ([`KeyIndex`]、compile 時に作ってある) — 本数に上限が無いので、鍵が
    /// 入れ替わった / 消えた要素があっても二乗にしない。
    pub fn adopt_state_from(&mut self, old: &mut Schedule) {
        let mut hint = 0;
        for (i, key) in self.delay_keys.iter().enumerate() {
            if let Some(j) = old.state_keys.delay.find_near(&old.delay_keys, *key, hint) {
                // 補償 delay 長が変わっていても手元の過去は引き継ぐ (`DelayLine::adopt`)。
                self.delay_lines[i].adopt(&mut old.delay_lines[j]);
                hint = j + 1;
            }
        }
        hint = 0;
        for (i, key) in self.send_gain_keys.iter().enumerate() {
            if let Some(j) = old.state_keys.send_gains.find_near(&old.send_gain_keys, *key, hint) {
                self.send_gains[i].adopt_state_from(&mut old.send_gains[j]);
                hint = j + 1;
            }
        }
        hint = 0;
        for (i, key) in self.follower_keys.iter().enumerate() {
            if *key == 0 {
                continue; // 未採番 sentinel は identity にならない
            }
            if let Some(j) = old.state_keys.followers.find_near(&old.follower_keys, *key, hint) {
                self.follower_slots[i].adopt_state_from(&old.follower_slots[j]);
                self.follower_hists[i].copy_from(&old.follower_hists[j]);
                hint = j + 1;
            }
        }
        // r.md #110: device 列の中の遅延線と chain の tap snapshot は所有 track id で program を引いて移送する
        // (`ChainProgram::adopt_state_from`)。
        hint = 0;
        for p in &mut self.track_programs {
            let found = old.state_keys.programs.find_near_by(p.track_id, hint, |j| old.track_programs.get(j).map(|o| o.track_id));
            if let Some(j) = found {
                p.adopt_state_from(&mut old.track_programs[j]);
                hint = j + 1;
            }
        }
        self.master_program.adopt_state_from(&mut old.master_program);
        // plugin のノートの表と内蔵 device の状態は、曲の中で一意な device id で引く (トラックを移っても付いていき、残響も移った先で
        // 続く)。遅延線とつまみの遅れは program の作りに依るので、トラックの中だけで引き継ぐ (上の `ChainProgram`)。
        for p in self.track_programs.iter_mut().chain([&mut self.master_program]) {
            // r.md #117: 鳴っているノート (捨てると、編集のたびに per-note 変調が起点を失う)。
            for input in &mut p.note_inputs {
                let Some((from, at)) = old.state_keys.note_inputs.find(input.voices.device_id) else { continue };
                let from = old.program_mut(from);
                let moved = from.track_id != p.track_id;
                let before = &mut from.note_inputs[at as usize];
                input.voices.adopt_state_from(&before.voices);
                input.life = before.life;
                if !moved && let (Some(new), Some(old)) = (&mut input.delay, &mut before.delay) {
                    new.adopt_state_from(old);
                }
                // 移ったら、元のトラックからはもう note-off が来ない。
                if moved || p.role == TrackRole::Disabled {
                    input.voices.set_away();
                }
            }
            // r.md #129: 内蔵 device の DSP 状態 (同じ種類のときだけ)。つまみのドラッグ中は編集のたびに再 compile されるので、
            // ここで引き継がないとフィルタとコンプの平滑が毎回切れる。
            for ns in &mut p.natives {
                if let Some((from, at)) = old.state_keys.natives.find(ns.device_id) {
                    ns.adopt_state_from(&mut old.program_mut(from).natives[at as usize]);
                }
            }
        }
    }

    /// `at` 番目の program (トラックの数 = マスター。[`ScheduleKeys`])。
    fn program_mut(&mut self, at: u32) -> &mut ChainProgram {
        self.track_programs.get_mut(at as usize).unwrap_or(&mut self.master_program)
    }

    /// 録音中 (`recording`) のレーンの線を、録っている間の値から始める ([`LateValues::hold_recorded`])。compile の直後に掛ける
    /// (off-RT)。もう動いている線は [`Self::adopt_state_from`] が引き継ぐ。
    pub fn hold_recorded(&mut self, recording: &RecordingLanes) {
        for (owner, target) in recording {
            let programs = self.track_programs.iter_mut().chain([&mut self.master_program]);
            for program in programs.filter(|p| p.track_id == *owner) {
                program.late.hold_recorded(target);
            }
        }
    }

    /// [`Self::adopt_state_from`] の鍵の索引を作る (off-thread、schedule を組み終えた後。program の分は
    /// `ChainProgram::finish` が作っている)。
    pub fn index_state_keys(&mut self) {
        let programs = || (0u32..).zip(self.track_programs.iter().chain([&self.master_program]));
        let note_inputs = programs().flat_map(|(p, program)| (0u32..).zip(&program.note_inputs).map(move |(at, i)| (i.voices.device_id, (p, at))));
        let natives = programs().flat_map(|(p, program)| (0u32..).zip(&program.natives).map(move |(at, n)| (n.device_id, (p, at))));
        self.state_keys = ScheduleKeys {
            delay: KeyIndex::build(self.delay_keys.iter().copied()),
            send_gains: KeyIndex::build(self.send_gain_keys.iter().copied()),
            followers: KeyIndex::build(self.follower_keys.iter().copied()),
            programs: KeyIndex::build(self.track_programs.iter().map(|p| p.track_id)),
            note_inputs: KeyIndex::from_pairs(note_inputs),
            natives: KeyIndex::from_pairs(natives),
        };
    }
}

/// [`Schedule::adopt_state_from`] の突き合わせの鍵の索引。
#[derive(Debug, Default)]
pub struct ScheduleKeys {
    delay: KeyIndex<DelayKey>,
    send_gains: KeyIndex<(u32, u32)>,
    followers: KeyIndex<u32>,
    programs: KeyIndex<u32>,
    /// device の id → `(program の位置 (トラックの数 = マスター), その中の位置)`。
    note_inputs: KeyIndex<u64, (u32, u32)>,
    natives: KeyIndex<u64, (u32, u32)>,
}

/// 再 compile を跨ぐ状態移送の、鍵 → 要素の位置の索引 (off-thread で作る)。
#[derive(Debug)]
pub struct KeyIndex<K, P = u32> {
    /// `(鍵, 位置)` を鍵 → 位置の順に。
    sorted: Vec<(K, P)>,
}

impl<K, P> Default for KeyIndex<K, P> {
    fn default() -> Self {
        Self { sorted: Vec::new() }
    }
}

impl<K: Ord + Copy, P: Ord + Copy> KeyIndex<K, P> {
    fn from_pairs(pairs: impl Iterator<Item = (K, P)>) -> Self {
        let mut sorted: Vec<(K, P)> = pairs.collect();
        sorted.sort_unstable();
        Self { sorted }
    }

    /// 鍵 `key` の要素の位置 (複数あれば最初のもの)。確保なし (RT 安全)。
    fn find(&self, key: K) -> Option<P> {
        let at = self.sorted.partition_point(|(k, _)| *k < key);
        self.sorted.get(at).filter(|(k, _)| *k == key).map(|&(_, pos)| pos)
    }
}

impl<K: Ord + Copy> KeyIndex<K> {
    #[must_use]
    pub fn build(keys: impl Iterator<Item = K>) -> Self {
        Self::from_pairs(keys.zip(0..))
    }

    /// 鍵 `key` の要素 (`keys[j] == key`) のうち、位置が `hint` 以上で最初のもの、無ければ最初のもの。新旧の並びが
    /// ほぼ同じ突き合わせで前回の一致位置の次を `hint` に渡すと、同じ鍵が複数あっても並び順に対になる。
    /// `keys` は索引を作った列 (答えは必ず `keys` で照合するので、別の列の索引から外れた位置は返らない)。
    /// 確保なし (RT 安全)。
    pub fn find_near(&self, keys: &[K], key: K, hint: usize) -> Option<usize> {
        self.find_near_by(key, hint, |j| keys.get(j).copied())
    }

    /// [`Self::find_near`] の、位置 → 鍵を関数で引く版。
    pub fn find_near_by(&self, key: K, hint: usize, key_at: impl Fn(usize) -> Option<K>) -> Option<usize> {
        let lo = self.sorted.partition_point(|(k, _)| *k < key);
        let run = &self.sorted[lo..];
        let run = &run[..run.partition_point(|(k, _)| *k == key)];
        let at = run.partition_point(|&(_, pos)| (pos as usize) < hint);
        let j = run.get(at).or_else(|| run.first())?.1 as usize;
        (key_at(j) == Some(key)).then_some(j)
    }
}

impl Default for Schedule {
    fn default() -> Self {
        Self::empty()
    }
}

#[cfg(test)]
mod tests {
    use super::KeyIndex;

    /// 鍵の索引は「`hint` から後ろで最初 → 無ければ先頭から最初」の線形探索と同じ位置を返す
    /// (同じ鍵が複数ある / 鍵が無い / `hint` が末尾を越える)。
    #[test]
    fn 鍵の索引は_hint_から探す線形探索と同じ位置を返す() {
        let keys = [5u32, 3, 5, 9, 3, 5];
        let index = KeyIndex::build(keys.iter().copied());
        let linear = |key: u32, hint: usize| {
            let hint = hint.min(keys.len());
            keys[hint..]
                .iter()
                .position(|k| *k == key)
                .map(|p| hint + p)
                .or_else(|| keys[..hint].iter().position(|k| *k == key))
        };
        for key in [3, 5, 9, 7] {
            for hint in 0..=keys.len() + 1 {
                assert_eq!(index.find_near(&keys, key, hint), linear(key, hint), "key={key} hint={hint}");
            }
        }
        assert_eq!(index.find_near(&[5, 3], 9, 0), None, "別の列の索引から外れた位置は返さない");
    }
}
