//! 描画の依存グラフ (`docs/plan_parallel_graph.md`、ブロックを重ねる形は `docs/plan_anticipative_render.md` §2)。
//!
//! 基準の順序は **直列トレース** `T = [Process(0..n)] ++ [nodes (ProcessTrack 以外)] ++ [Master]`。
//! T の上で同じ資源を読み書きする手の相対順だけを辺にするので、辺を守る任意の順で実行した結果は T の順と
//! bit 一致する。ブロックを跨ぐ辺も同じ規則 — T を 2 ブロック分つなぎ、ブロックごとに別の器を持つ資源
//! (トラックの出力 / master バス) だけを改名して、同じ衝突の数え方をする。
//!
//! compile 時 (off-thread) に [`RenderGraph::build`] で組む。RT は待ちの数 (`pending`) だけを書く。走らせるのは
//! `crate::audio_worker`。参照実装: Ardour `libs/ardour/graph.cc` (`Graph::trigger` / `Graph::run_one`)。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use common::model::{Device, Song, plugins};

use crate::graph::schedule::{BufRef, MASTER_OWNER, NodeOp};

/// 同時に器を持てるブロックの数。描き溜めは高々 `BLOCK_SLOTS - 1` ブロック (流すブロックの次の slot の待ちを先に
/// 戻しておくので、1 つはいつも空いている — [`RenderGraph::reset`])。
pub const BLOCK_SLOTS: usize = 17;

/// 直列トレースの 1 手。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Step {
    /// track `i` の `process_track_owned` (旧 pass 1)。
    Process(u32),
    /// `Schedule::nodes[k]` (旧 pass 2)。
    Node(u32),
    /// master の段 (fx chain → 音量 → Limiter)。
    Master,
}

/// job の中身と後続 (`RenderGraph::steps` / `succs` の範囲)。
#[derive(Debug, Clone, Copy)]
struct Job {
    steps: (u32, u32),
    /// 同じブロックの後続。
    succs: (u32, u32),
    /// 次のブロックの後続。
    next_succs: (u32, u32),
    /// 同じブロックの前駆の数。
    preds: u32,
    /// 前のブロックの前駆の数。
    prev_preds: u32,
}

/// 描画の依存グラフ。構造は compile 時に固まり、RT は `pending` だけを書く。
#[derive(Debug, Default)]
pub struct RenderGraph {
    /// 直列トレース T (pool が無いときはこの順に回す)。
    pub trace: Vec<Step>,
    /// job ごとに連続した手 (job の中は T の順)。
    steps: Vec<Step>,
    jobs: Vec<Job>,
    succs: Vec<u32>,
    /// track index → その `Process` の job (無効トラックは `u32::MAX`)。
    process_job: Vec<u32>,
    /// `pending[slot * jobs + j]` = slot のブロックの job `j` がまだ待っている数 (前駆 + 計画の札 1 枚)。
    pending: Vec<AtomicU32>,
}

/// 資源の番号。`Out(i) = i` と master バス `n` はブロックごとに別の器 ([`Resources::per_block`])。残りはブロックを
/// 跨いで持ち越す: `Program(i) = n + 1 + i` (発音台帳・遅延線などトラックの走行状態 `TrackScratch` も、触るのは
/// 必ず同じ手なのでここに含む)、master の program `2n + 1`、持ち主の分からない device `2n + 2` (直列化するだけの
/// 受け皿)、手そのものの状態 (PDC の遅延線 / follower) `2n + 3 + s`。
struct Resources {
    n: usize,
    /// device id → 持ち主の program の資源番号。
    device_owner: HashMap<u64, usize>,
}

impl Resources {
    fn new(song: &Song) -> Self {
        let n = song.tracks.len();
        let mut device_owner = HashMap::new();
        let mut add = |devices: &[Device], res: usize| {
            for p in plugins(devices) {
                device_owner.insert(p.id, res);
            }
        };
        for (i, t) in song.tracks.iter().enumerate() {
            add(&t.devices, n + 1 + i);
        }
        add(&song.master_fx_chain, 2 * n + 1);
        Self { n, device_owner }
    }

    fn step_state(&self, s: usize) -> usize {
        2 * self.n + 3 + s
    }

    /// ブロックごとに別の器を持つ資源か。
    fn per_block(&self, r: usize) -> bool {
        r <= self.n
    }

    fn scratch(&self, i: u32) -> Option<usize> {
        ((i as usize) < self.n).then_some(i as usize)
    }

    fn program(&self, owner: u32) -> Option<usize> {
        if owner == MASTER_OWNER {
            return Some(2 * self.n + 1);
        }
        ((owner as usize) < self.n).then_some(self.n + 1 + owner as usize)
    }

    fn master_bus(&self) -> usize {
        self.n
    }

    fn device(&self, id: u64) -> usize {
        self.device_owner.get(&id).copied().unwrap_or(2 * self.n + 2)
    }

    /// tap / 合流の読み元の資源。
    fn buf(&self, b: BufRef) -> Option<usize> {
        match b {
            BufRef::TrackScratch(i) | BufRef::PreFaderScratch(i) | BufRef::PreFxScratch(i) => self.scratch(i),
            BufRef::ChainPostFx { owner, .. }
            | BufRef::ChainPostFader { owner, .. }
            | BufRef::ParallelInput { owner, .. }
            | BufRef::ParallelOutput { owner, .. } => self.program(owner),
            BufRef::Master => Some(self.master_bus()),
        }
    }

    /// 手 `step` が読む資源と書く資源 (`docs/plan_parallel_graph.md` §2.1 の表。手そのものの状態は [`step_preds`] が足す)。
    fn access(&self, step: Step, nodes: &[NodeOp], reads: &mut Vec<usize>, writes: &mut Vec<usize>) {
        reads.clear();
        writes.clear();
        let node = match step {
            Step::Process(i) => {
                writes.extend(self.scratch(i).into_iter().chain(self.program(i)));
                return;
            }
            Step::Master => {
                writes.extend([self.master_bus(), 2 * self.n + 1]);
                return;
            }
            Step::Node(k) => &nodes[k as usize],
        };
        match node {
            NodeOp::ProcessTrack { .. } => {}
            NodeOp::Mix { srcs, dst } | NodeOp::MixAdditive { srcs, dst } => {
                let dst = match *dst {
                    BufRef::TrackScratch(t) => self.scratch(t),
                    BufRef::Master => Some(self.master_bus()),
                    _ => None,
                };
                if dst.is_some() {
                    reads.extend(srcs.iter().filter_map(|&(b, _)| match b {
                        BufRef::TrackScratch(s) => self.scratch(s),
                        _ => None,
                    }));
                    writes.extend(dst);
                }
            }
            NodeOp::ProcessGroupFx { track_idx, .. } => {
                writes.extend(self.scratch(*track_idx).into_iter().chain(self.program(*track_idx)));
            }
            NodeOp::ApplyDelay { buf, .. } => {
                if let BufRef::TrackScratch(i) = *buf {
                    writes.extend(self.scratch(i));
                }
            }
            NodeOp::SidechainTap { src, device_id, .. } => {
                reads.extend(self.buf(*src));
                writes.push(self.device(*device_id));
            }
            NodeOp::NativeSidechainTap { src, owner, .. } => {
                reads.extend(self.buf(*src));
                writes.extend(self.program(*owner));
            }
            NodeOp::ParallelOutTap { device_id, dst_track, .. } => {
                reads.push(self.device(*device_id));
                writes.extend(self.scratch(*dst_track));
            }
            // solo の表 (`SoloTables`) は program の外にある読むだけの表なので資源にしない。
            NodeOp::MixSend { src, dst, .. } => {
                reads.extend(self.buf(*src));
                if let BufRef::TrackScratch(d) = *dst {
                    writes.extend(self.scratch(d));
                }
            }
            NodeOp::EnvelopeFollow { src, .. } | NodeOp::ScopeTap { src, .. } => reads.extend(self.buf(*src)),
        }
        // 読んで書く資源は「書く」として数える (自分自身への辺を張らない)。
        reads.retain(|r| !writes.contains(r));
    }
}

/// 手ごとの前駆 (T 上の手の番号、昇順・重複なし)。
struct StepPreds {
    /// 同じブロックの前駆。
    same: Vec<Vec<u32>>,
    /// 前のブロックの前駆。
    prev: Vec<Vec<u32>>,
}

/// T を 2 ブロック分つないで衝突を数える (module doc)。
fn step_preds(trace: &[Step], nodes: &[NodeOp], res: &Resources) -> StepPreds {
    const NONE: u32 = u32::MAX;
    let len = trace.len();
    let count = res.step_state(len);
    // 2 ブロック目の改名した資源は後ろに置く。
    let mut last_writer = vec![NONE; count + res.n + 1];
    let mut readers: Vec<Vec<u32>> = vec![Vec::new(); count + res.n + 1];
    let (mut reads, mut writes) = (Vec::new(), Vec::new());
    let mut out = StepPreds { same: Vec::with_capacity(len), prev: Vec::with_capacity(len) };
    for at in 0..2 * len {
        let (block, s) = (at / len, at % len);
        res.access(trace[s], nodes, &mut reads, &mut writes);
        writes.push(res.step_state(s));
        let rename = |r: usize| if block == 1 && res.per_block(r) { count + r } else { r };
        let mut p: Vec<u32> = Vec::new();
        for r in reads.iter().map(|&r| rename(r)) {
            if last_writer[r] != NONE {
                p.push(last_writer[r]);
            }
            readers[r].push(at as u32);
        }
        for w in writes.iter().map(|&w| rename(w)) {
            if last_writer[w] != NONE {
                p.push(last_writer[w]);
            }
            p.extend(readers[w].drain(..).filter(|&r| r != at as u32));
            last_writer[w] = at as u32;
        }
        p.sort_unstable();
        p.dedup();
        if block == 0 {
            out.same.push(p);
        } else {
            // 2 ブロック目の同じブロックの前駆は 1 ブロック目と同じ。跨ぐ辺だけを採る。
            p.retain(|&q| (q as usize) < len);
            out.prev.push(p);
        }
    }
    out
}

/// 重い手 (plugin を走らせうる手)。**1 つの job に 2 つ以上畳まない** — 畳むと、その job は前のブロックの全部が
/// 終わるまで次へ進めず、鎖の段を別のブロックで重ねられない。
fn is_heavy(step: Step, nodes: &[NodeOp]) -> bool {
    match step {
        Step::Process(_) | Step::Master => true,
        Step::Node(k) => matches!(nodes[k as usize], NodeOp::ProcessGroupFx { .. }),
    }
}

/// `edges` (job, job) を整列・重複除去し、(始点ごとの範囲, 終点の列, 終点ごとの前駆の数) にする。
fn index_edges(mut edges: Vec<(u32, u32)>, n_jobs: usize, succs: &mut Vec<u32>) -> (Vec<(u32, u32)>, Vec<u32>) {
    edges.sort_unstable();
    edges.dedup();
    let mut preds = vec![0u32; n_jobs];
    let mut ranges = Vec::with_capacity(n_jobs);
    let mut e = 0;
    for j in 0..n_jobs {
        let from = succs.len() as u32;
        while e < edges.len() && edges[e].0 as usize == j {
            succs.push(edges[e].1);
            preds[edges[e].1 as usize] += 1;
            e += 1;
        }
        ranges.push((from, succs.len() as u32));
    }
    (ranges, preds)
}

impl RenderGraph {
    /// `nodes` (compile 済みの op 列) と `song` から組む (off-thread)。`enabled[i]` = track `i` が実効的に有効か —
    /// r.md #131: 無効トラックの `Process` は直列トレースに載せない (job にならない = worker を起こさない)。
    #[must_use]
    pub fn build(song: &Song, nodes: &[NodeOp], enabled: &[bool]) -> Self {
        let res = Resources::new(song);
        let trace: Vec<Step> = (0..song.tracks.len() as u32)
            .filter(|&i| enabled.get(i as usize).copied().unwrap_or(true))
            .map(Step::Process)
            .chain(
                nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, op)| !matches!(op, NodeOp::ProcessTrack { .. }))
                    .map(|(k, _)| Step::Node(k as u32)),
            )
            .chain(std::iter::once(Step::Master))
            .collect();
        let preds = step_preds(&trace, nodes, &res);
        let mut succ_count = vec![0u32; trace.len()];
        for p in preds.same.iter().flatten() {
            succ_count[*p as usize] += 1;
        }
        // 鎖の縮約: 前駆がちょうど 1 つで、その前駆の後続もちょうど 1 つなら前駆の job に畳む
        // (前駆はその job の末尾に居る — 前駆の後続は自分だけなので)。重い手は 1 job に 1 つまで。
        let mut job_of = vec![0u32; trace.len()];
        let mut job_steps: Vec<(Vec<Step>, bool)> = Vec::new();
        for (s, p) in preds.same.iter().enumerate() {
            let heavy = is_heavy(trace[s], nodes);
            if let [only] = p[..]
                && succ_count[only as usize] == 1
                && let (steps, job_heavy) = &mut job_steps[job_of[only as usize] as usize]
                && !(heavy && *job_heavy)
            {
                job_of[s] = job_of[only as usize];
                steps.push(trace[s]);
                *job_heavy |= heavy;
            } else {
                job_of[s] = job_steps.len() as u32;
                job_steps.push((vec![trace[s]], heavy));
            }
        }
        let to_jobs = |preds: &[Vec<u32>]| -> Vec<(u32, u32)> {
            preds
                .iter()
                .enumerate()
                .flat_map(|(s, p)| p.iter().map(move |&q| (q, s)))
                .map(|(q, s)| (job_of[q as usize], job_of[s]))
                .collect()
        };
        let mut same = to_jobs(&preds.same);
        same.retain(|(a, b)| a != b);
        let n_jobs = job_steps.len();
        let mut succs = Vec::new();
        let (same_ranges, same_preds) = index_edges(same, n_jobs, &mut succs);
        let (next_ranges, prev_preds) = index_edges(to_jobs(&preds.prev), n_jobs, &mut succs);
        let mut process_job = vec![u32::MAX; song.tracks.len()];
        for (s, step) in trace.iter().enumerate() {
            if let Step::Process(i) = *step {
                process_job[i as usize] = job_of[s];
            }
        }
        let mut steps = Vec::with_capacity(trace.len());
        let jobs = job_steps
            .into_iter()
            .enumerate()
            .map(|(j, (js, _))| {
                let from = steps.len() as u32;
                steps.extend(js);
                Job {
                    steps: (from, steps.len() as u32),
                    succs: same_ranges[j],
                    next_succs: next_ranges[j],
                    preds: same_preds[j],
                    prev_preds: prev_preds[j],
                }
            })
            .collect();
        let pending = (0..n_jobs * BLOCK_SLOTS).map(|_| AtomicU32::new(0)).collect();
        Self { trace, steps, jobs, succs, process_job, pending }
    }

    #[must_use]
    pub fn job_count(&self) -> usize {
        self.jobs.len()
    }

    /// track `i` の `Process` の job (無効トラック / 範囲外は `None`)。
    #[must_use]
    pub fn process_job(&self, track: u32) -> Option<u32> {
        self.process_job.get(track as usize).copied().filter(|&j| j != u32::MAX)
    }

    /// job `j` の手 (T の順)。
    #[must_use]
    pub fn steps(&self, j: u32) -> &[Step] {
        let (a, b) = self.jobs[j as usize].steps;
        &self.steps[a as usize..b as usize]
    }

    #[cfg(test)]
    fn succs_of(&self, j: u32) -> &[u32] {
        let (a, b) = self.jobs[j as usize].succs;
        &self.succs[a as usize..b as usize]
    }

    #[cfg(test)]
    fn next_succs_of(&self, j: u32) -> &[u32] {
        let (a, b) = self.jobs[j as usize].next_succs;
        &self.succs[a as usize..b as usize]
    }

    // ---- RT ----

    /// `slot` の待ちを「前駆の数 + 計画の札 1 枚」へ戻す。`first` = 前のブロックが流れていない (前のブロックの前駆を
    /// 待たない)。**前のブロックを流す前に** 呼ぶ — 流した後だと、終わった job が減らした分を消してしまう。
    /// RT 安全: 確保なし (atomic の store だけ)。
    pub fn reset(&self, slot: usize, first: bool) {
        let n = self.jobs.len();
        for (p, job) in self.pending[slot * n..(slot + 1) * n].iter().zip(&self.jobs) {
            p.store(job.preds + if first { 0 } else { job.prev_preds } + 1, Ordering::SeqCst);
        }
    }

    /// `slot` の job `j` の待ちを 1 つ減らす (前駆が終わった / 計画の札を取った)。`true` = 走れるようになった。
    pub fn release(&self, slot: usize, j: u32) -> bool {
        self.pending[slot * self.jobs.len() + j as usize].fetch_sub(1, Ordering::SeqCst) == 1
    }

    /// `slot` の job `j` を終えた: 走れるようになった後続を `ready(slot, job)` へ渡す。`next_slot` = 次のブロックの
    /// slot (`None` = 1 ブロックだけの描画)。
    pub fn finish(&self, slot: usize, j: u32, next_slot: Option<usize>, mut ready: impl FnMut(usize, u32)) {
        let job = self.jobs[j as usize];
        let mut release = |slot: usize, (a, b): (u32, u32)| {
            for &s in &self.succs[a as usize..b as usize] {
                if self.release(slot, s) {
                    ready(slot, s);
                }
            }
        };
        release(slot, job.succs);
        if let Some(next) = next_slot {
            release(next, job.next_succs);
        }
    }
}

#[cfg(test)]
mod tests;
