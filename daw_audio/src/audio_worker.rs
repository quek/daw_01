//! Audio-engine worker pool. Pairs 1:1 with the plugin host's worker
//! pool: each audio worker `i` dispatches plugin work to plugin-host
//! worker `i` via `SyncSlot[i]`.
//!
//! 描画の依存グラフ ([`RenderGraph`]) を **複数ブロック重ねて** 流す (`docs/plan_anticipative_render.md`)。流れの単位は
//! 「lane (= project か書き出し) の slot (= ブロックの器)」。runner (callback スレッド = 0 と worker) は、出す時刻の
//! 早いブロックの job から取る ([`DispatchShared::queues`])。
//!
//! **進行役** (live は callback、書き出しはそのスレッド) だけがブロックを流し ([`AudioWorkerPool::submit`])、終わりを
//! 待つ ([`AudioWorkerPool::help`])。進行役は今出すブロックの job だけを手伝う — 先のブロックの重い job を抱えると
//! 出す時刻に間に合わない。
//!
//! **完了の勘定**: `Lane::left[slot]` は、そのブロックのまだ終わっていない job の数。runner は job の後始末
//! (後続の待ちを減らす = グラフのメモリに触る) を全部終えた**最後に**減らす。だから 0 を見た進行役は、そのブロックの
//! 文脈が指す物を解放・再利用してよい。
//!
//! **寝起きは runner ごとの event と、寝ている runner の bit 列 (`idle`)**: 仕事が無くなった runner は自分の bit を
//! 立ててから待ち行列を見直し、何も無ければ自分の event で寝る。起こす側は job を積んでから bit を読み、**自分で
//! 下ろせた bit** の runner の event だけを signal する — 取りこぼしも余分な起こしも無い。
//!
//! **stall と窓**: どの runner も [`POOL_WAIT_TIMEOUT_MS`] 進まなければ (dispatch は 1 回ずつ期限で切れるので、生きて
//! いれば必ず進む) pool を見捨てる ([`AudioWorkerPool::is_stalled`])。残りの job は中身を走らせずに通過させるので、
//! `left` が 0 にならずに残るのは OS に止められた runner が持つ job のぶんだけ。その間 (= 窓、
//! [`AudioWorkerPool::lane_open`]) 進行役は文脈が指す物 (曲 / schedule / scratch / 器 / plugin の表 / rig …) を解放も
//! 再利用もしない。進行役は窓が閉じる前に戻りうるので、**文脈が指す物は進行役のスレッドのスタックに置かない** —
//! heap の持ち主の中に置く (live は `Box<ProjectRt>` と `Arc`、書き出しは `export::WalkOwner`)。閉じないまま諦めて
//! leak するときは、その持ち主 (`Box` / `Arc`) を忘れる形でだけ行う。debug build は流すたびに番地を見る ([`off_stack`])。

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use common::audio_bridge::MAX_PROJECTS;
use common::os_event::{Event, WaitOutcome};
use common::plugin_ref::DISPATCH_TIMEOUT_MS;

use crate::graph::render_graph::BLOCK_SLOTS;
use crate::graph::step::{RenderCtx, run_step};

mod queue;
use queue::{Entry, ReadyQueue};

/// 進みが止まったとみなす間隔 (plan §4)。生きて走る runner は手か plugin の dispatch を終えるたびに進む
/// (dispatch は 1 回ずつ `DISPATCH_TIMEOUT_MS` で bounded) ので、どの runner もこれだけ進まなければ OS に止められたか
/// 死んだ thread とみなす。止められた runner は後で動き出しうる — 窓の扱いは module doc。
const POOL_WAIT_TIMEOUT_MS: u32 = DISPATCH_TIMEOUT_MS * 2;
/// 進行役がこれより長く来なかったら、進みの時計を始め直す (どのデバイスの周期よりも長い)。
const ABSENT_MS: u64 = 250;

/// lane の数: project ごとに 1 つと、書き出し。
const LANES: usize = MAX_PROJECTS + 1;
/// 書き出しの lane (live の lane は project の telemetry slot)。
pub const EXPORT_LANE: usize = MAX_PROJECTS;

/// 待ち行列の数 (出す時刻 `due` ごとに 1 本、周回)。同時に流れる回は `BLOCK_SLOTS` 未満なので重ならない
/// (lane ごとの音切れでずれても、並びが近い順でなくなるだけで失くさない)。
const QUEUES: u32 = 32;
/// 1 本に同時に積まれうる job の数。溢れたら空くまで回って待つ ([`DispatchShared::push`])。
const QUEUE_CAPACITY: usize = 4096;

/// 1 ブロックだけの描画 ([`AudioWorkerPool::run`]) の結果。
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolRun {
    /// 描き切った。文脈を持つ runner は居ない。
    Finished,
    /// stall: このブロックを描き切っていない (pool は以後 dispatch しない)。文脈を持った runner は居ない — 渡した物は
    /// もう呼び側の物。
    Stalled,
    /// stall し、文脈を持ったまま走る runner (生き残り) が居る。呼び側は [`AudioWorkerPool::lane_open`] が false に
    /// なるまで、文脈が指す物を解放も再利用もしない (module doc の「窓」)。
    InFlight,
}

/// [`AudioWorkerPool::help`] の結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waited {
    Done,
    /// 期限までに終わらなかった (job はまだ流れている)。
    Late,
    /// 進みが止まった。pool は見捨てた。
    Stalled,
}

/// 進行役が時計と進みを見る間隔 (回る回数)。
const SPINS_PER_CHECK: u32 = 32;

/// runner の数の上限 (`idle` の bit 数)。
const MAX_RUNNERS: u32 = u64::BITS;

/// 進行役の runner 番号 (= sync slot 0)。
const MASTER: usize = 0;

struct Lane {
    /// slot ごとの文脈の器。書くのは進行役だけで、`left[slot]` が 0 の間だけ。
    ctx: [UnsafeCell<MaybeUninit<RenderCtx<'static>>>; BLOCK_SLOTS],
    /// slot ごとの、終わっていない job の数 (module doc の「完了の勘定」)。
    left: [Padded<AtomicU32>; BLOCK_SLOTS],
}

/// 進行役と worker が共有する dispatch の状態。
struct DispatchShared {
    lanes: Box<[Lane]>,
    /// `due % QUEUES` ごとの、走れるようになった job。
    queues: Box<[ReadyQueue]>,
    /// 今出しているブロックの `due`。runner はここから後ろへ順に探す。
    now: AtomicU32,
    /// 寝ている (寝ようとしている) runner の bit (bit i = runner i、進行役 = bit 0)。立てるのは本人、下ろすのは
    /// 起こす側 (下ろせたらその runner の event を signal する) か、見直しで仕事を見つけた本人。
    idle: Padded<AtomicU64>,
    /// runner ごとの起こし (auto-reset event、index = runner 番号)。
    events: Vec<Event>,
    /// runner ごとの「終えた手と plugin の dispatch」の数 (index = sync slot)。stall の判定は **進みが止まったか** で
    /// 行う ([`AudioWorkerPool::stuck`]) — 待ちの時刻だけで打ち切ると、bounded な dispatch が順に積み重なるだけの
    /// 生きた runner を置いて戻ってしまう。
    progress: Vec<Padded<AtomicU64>>,
    /// 進みが止まったのを進行役が観測した = 流れていた物を見捨てた。以後 job は中身を走らせずに通過し、pool は
    /// 何も流さない。pool 再構築 (`OpenWorkerPool` 再送 = 新 `WorkerRig`) で復旧。
    stalled: AtomicBool,
}

// SAFETY: 器 (`Lane::ctx`) 以外は atomic / OS の event / Sync な待ち行列。器は `left` の規約で守る (module doc)。
// `RenderCtx` 自身は Send + Sync (手ごとの排他、`graph::step` の module doc)。
unsafe impl Sync for DispatchShared {}
unsafe impl Send for DispatchShared {}

/// cache line を独り占めする値 (書き手の違う隣の値と取り合わない)。
#[derive(Default)]
#[repr(align(64))]
struct Padded<T>(T);

impl<T> std::ops::Deref for Padded<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl DispatchShared {
    /// runner `r` の bit を下ろせたら (= 寝ていた / 寝ようとしていた) その event を signal する。
    fn claim(&self, r: usize) -> bool {
        let bit = 1u64 << r;
        if self.idle.fetch_and(!bit, Ordering::SeqCst) & bit == 0 {
            return false;
        }
        if let Some(ev) = self.events.get(r) {
            ev.set();
        }
        true
    }

    /// 寝ている runner を最大 `n` 人起こす (worker を先に。進行役は今出すブロックの job だけを手伝う)。
    fn wake(&self, n: u32) {
        let mut left = n;
        while left > 0 {
            let m = self.idle.load(Ordering::SeqCst);
            if m == 0 {
                return;
            }
            let workers = m & !(1u64 << MASTER);
            let r = if workers != 0 { workers.trailing_zeros() } else { MASTER as u32 };
            if self.claim(r as usize) {
                left -= 1;
            }
        }
    }

    /// 全 runner の進み (終えた手と dispatch) の合計。
    fn progress(&self) -> u64 {
        self.progress.iter().map(|c| c.load(Ordering::Relaxed)).sum()
    }

    /// runner `r` の進みを 1 つ数える (書き手は runner `r` 自身だけ)。
    fn note_progress(&self, r: usize) {
        if let Some(c) = self.progress.get(r) {
            c.store(c.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
        }
    }

    /// 寝ている runner `r` の見直しの後始末: 自分の bit を下ろす。起こす側に先に下ろされていたら、その signal
    /// (もう打たれたか、次の命令で打たれる) を `timeout_ms` まで待って消費する — 残すと次に寝るときに空振りする。
    fn unregister(&self, r: usize, signaled: bool, timeout_ms: u32) {
        let bit = 1u64 << r;
        if self.idle.fetch_and(!bit, Ordering::SeqCst) & bit == 0
            && !signaled
            && let Some(ev) = self.events.get(r)
        {
            let _ = ev.wait(timeout_ms);
        }
    }

    fn queue(&self, due: u32) -> &ReadyQueue {
        &self.queues[(due % QUEUES) as usize]
    }

    fn push(&self, due: u32, entry: Entry) {
        // 容量は 1 ブロックで同時に走れる job の数より十分大きい。それでも溢れたら、空くまで回って待つ (全員が待てば
        // 進みが止まり、stall として見捨てられる — 黙って失くさない)。
        while !self.queue(due).push(entry) {
            std::hint::spin_loop();
        }
    }

    /// 出す時刻の早い順に 1 つ取る。
    fn pop(&self) -> Option<Entry> {
        let now = self.now.load(Ordering::Relaxed);
        (0..QUEUES).find_map(|k| self.queue(now.wrapping_add(k)).pop())
    }

    fn has_work(&self) -> bool {
        self.queues.iter().any(ReadyQueue::has_work)
    }

    /// `entry` と、それが走れるようにした同じブロックの後続を続けて実行する (残りは積んで、その数だけ起こす)。
    fn run_chain(&self, entry: Entry, runner: usize) {
        let lane = &self.lanes[usize::from(entry.lane)];
        let slot = usize::from(entry.slot);
        let mut job = entry.job;
        loop {
            // SAFETY: この job はまだ終わっていない (`left[slot] > 0`) ので、進行役は器も指す先も動かさない。
            let ctx: &RenderCtx<'_> = unsafe { (*lane.ctx[slot].get()).assume_init_ref() };
            // 自分のブロックで続ける job と、積んだ数。
            let (mut next, mut pushed) = (None, 0u32);
            self.run_steps(ctx, job, runner);
            ctx.graph.finish(slot, job, ctx.next_slot, |at, j| {
                if at == slot && next.is_none() {
                    next = Some(j);
                } else {
                    // SAFETY: 札を取り終えた job だけが走れるようになるので、器はもう書いてあり、まだ終わっていない。
                    // 次のブロックの順番は同じ回か次の回で、待つ側 (`help`) はそのブロック自身の順番を見る。
                    let due = unsafe { (*lane.ctx[at].get()).assume_init_ref() }.due;
                    self.push(due, Entry { slot: at as u8, job: j, ..entry });
                    pushed += 1;
                }
            });
            // ここから先は (次の job が無ければ) 文脈に触らない。
            if lane.left[slot].fetch_sub(1, Ordering::SeqCst) == 1 && runner != MASTER {
                self.claim(MASTER);
            }
            if pushed > 0 {
                self.wake(pushed);
            }
            match next {
                Some(j) => job = j,
                None => return,
            }
        }
    }

    /// job の手を順に実行する (runner の `SyncSlot` で plugin を dispatch)。見捨てた / 取り消したブロックは素通り。
    fn run_steps(&self, ctx: &RenderCtx<'_>, job: u32, runner: usize) {
        let profile = ctx.rig.map(|rig| &rig.profile);
        for &step in ctx.graph.steps(job) {
            if self.stalled.load(Ordering::Acquire) || ctx.is_cancelled() {
                return;
            }
            // 1 手ごとの所要を内訳へ (`crate::graph::profile`)。`dispatch_bounded` が中で
            // 「待ち」を別に数えるので、差が「グラフ自身の仕事」になる。
            let started = Instant::now();
            run_step(ctx, step, runner);
            if let Some(pf) = profile {
                pf.add_step(runner, started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
            }
            self.note_progress(runner);
        }
    }
}

pub struct AudioWorkerPool {
    workers: Vec<JoinHandle<()>>,
    shutdown: Arc<AtomicBool>,
    shared: Arc<DispatchShared>,
    /// 直近に見た進みの合計と、それが最後に変わった時刻 (`epoch` からの ms)。進行役だけが触る。
    seen_progress: AtomicU64,
    seen_at_ms: AtomicU64,
    /// 進行役が最後に [`Self::help`] を抜けた時刻。
    helped_at_ms: AtomicU64,
    epoch: Instant,
}

impl AudioWorkerPool {
    /// Create a pool sized to `n_sync_slots` (= the number of
    /// handshake pairs with the plugin host). Each
    /// concurrent runner owns exactly one sync slot:
    /// the master (進行役) owns slot 0,
    /// worker thread `i` owns slot `i + 1` — so `n_sync_slots - 1` worker threads are spawned.
    /// Sharing a slot between two concurrent runners is not allowed:
    /// the wake/done events are auto-reset, so overlapping `dispatch()`
    /// calls on one slot collapse `set` pairs and either deadlock the
    /// audio callback or feed a plugin stale buffers.
    ///
    /// v29: 呼び出しは recv loop (off-thread)。 spawn / join が RT を塞がない。
    pub fn new(n_sync_slots: u32) -> Result<Self> {
        let n_runners = n_sync_slots.clamp(1, MAX_RUNNERS);
        let mut events = Vec::with_capacity(n_runners as usize);
        for _ in 0..n_runners {
            events.push(Event::new()?);
        }
        let shared = Arc::new(DispatchShared {
            lanes: (0..LANES)
                .map(|_| Lane {
                    ctx: std::array::from_fn(|_| UnsafeCell::new(MaybeUninit::uninit())),
                    left: std::array::from_fn(|_| Padded::default()),
                })
                .collect(),
            queues: (0..QUEUES).map(|_| ReadyQueue::new(QUEUE_CAPACITY)).collect(),
            now: AtomicU32::new(0),
            idle: Padded::default(),
            events,
            progress: (0..n_runners).map(|_| Padded::default()).collect(),
            stalled: AtomicBool::new(false),
        });
        let shutdown = Arc::new(AtomicBool::new(false));

        let mut workers = Vec::with_capacity(n_runners as usize - 1);
        for runner in 1..n_runners as usize {
            let shared_w = Arc::clone(&shared);
            let shutdown_w = Arc::clone(&shutdown);
            let handle = std::thread::Builder::new()
                .name(format!("audio-worker-{}", runner - 1))
                .spawn(move || run_worker(&shared_w, &shutdown_w, runner))?;
            workers.push(handle);
        }

        Ok(Self {
            workers,
            shutdown,
            shared,
            seen_progress: AtomicU64::new(0),
            seen_at_ms: AtomicU64::new(0),
            helped_at_ms: AtomicU64::new(0),
            epoch: Instant::now(),
        })
    }

    /// pool が stalled (= 進みが止まったのを観測して dispatch 停止中) か。
    /// notify thread が poll して `WorkerPoolStalled` を GUI へ送る。
    pub fn is_stalled(&self) -> bool {
        self.shared.stalled.load(Ordering::Acquire)
    }

    /// 今出しているブロックの `due` を知らせる (runner はここから後ろへ順に job を探す)。
    pub fn set_now(&self, due: u32) {
        self.shared.now.store(due, Ordering::Relaxed);
    }

    /// ブロック 1 つを流す (進行役だけが呼ぶ)。`first` = 前のブロックが流れていない。`held(job)` が真の job は札を
    /// 取らずに置く — [`Self::release`] するまで走らない。`false` = stall した pool なので流さなかった。
    ///
    /// 契約: `left[slot]` が 0 で、`ctx` が指す物はこのブロックが終わる (`Self::is_done`) まで動かさない・スタックに
    /// 置かない (module doc)。続けて流す lane では、次の slot も空いていること (その待ちをここで戻す)。
    pub fn submit(&self, lane: usize, slot: usize, ctx: RenderCtx<'_>, first: bool, held: impl Fn(u32) -> bool) -> bool {
        if self.is_stalled() {
            return false;
        }
        let shared = &*self.shared;
        let at = &shared.lanes[lane];
        debug_assert_eq!(at.left[slot].load(Ordering::SeqCst), 0, "流れているブロックの器を使い回した");
        let jobs = ctx.graph.job_count() as u32;
        if jobs == 0 {
            return true;
        }
        off_stack(&ctx);
        if !(0..LANES).any(|l| self.lane_open(l)) {
            // 何も流れていなかった間は進まなくて当たり前: 時計をここから始める。
            self.mark_progress();
        }
        // SAFETY: `left` が 0 なので器を読む runner は居ない。`RenderCtx` は Drop を持たないので上書きしてよい。寿命は
        // 契約 (上の doc) が守る。
        let ctx: &RenderCtx<'_> = unsafe {
            let cell = at.ctx[slot].get().cast::<RenderCtx<'_>>();
            cell.write(ctx);
            &*cell
        };
        let (graph, due) = (ctx.graph, ctx.due);
        if first {
            graph.reset(slot, true);
        }
        if let Some(next) = ctx.next_slot {
            graph.reset(next, false);
        }
        // 札を取り終わるまでに終わる job があっても、数え終わりを早まらせない (+1)。
        at.left[slot].store(jobs + 1, Ordering::SeqCst);
        let mut pushed = 0;
        for job in 0..jobs {
            if !held(job) && graph.release(slot, job) {
                shared.push(due, Entry { lane: lane as u8, slot: slot as u8, job });
                pushed += 1;
            }
        }
        shared.wake(pushed);
        at.left[slot].fetch_sub(1, Ordering::SeqCst);
        true
    }

    /// 流したとき `held` だった job の札を取る (進行役だけが、job ごとに 1 回)。
    pub fn release(&self, lane: usize, slot: usize, job: u32) {
        let shared = &*self.shared;
        // SAFETY: 札を取っていない job が残っている (`left[slot] > 0`) ので器は生きている。
        let ctx: &RenderCtx<'_> = unsafe { (*shared.lanes[lane].ctx[slot].get()).assume_init_ref() };
        if ctx.graph.release(slot, job) {
            shared.push(ctx.due, Entry { lane: lane as u8, slot: slot as u8, job });
            shared.wake(1);
        }
    }

    /// `slot` のブロックが終わった (流していないときも真)。
    #[must_use]
    pub fn is_done(&self, lane: usize, slot: usize) -> bool {
        self.shared.lanes[lane].left[slot].load(Ordering::SeqCst) == 0
    }

    /// `lane` に終わっていないブロックがある = 文脈が指す物に runner が触っているかもしれない。
    #[must_use]
    pub fn lane_open(&self, lane: usize) -> bool {
        self.shared.lanes[lane].left.iter().any(|n| n.load(Ordering::SeqCst) != 0)
    }

    /// 書き出し以外の lane に終わっていないブロックがある。
    #[must_use]
    pub fn live_open(&self) -> bool {
        (0..EXPORT_LANE).any(|lane| self.lane_open(lane))
    }

    /// `slot` のブロック (`due`) が終わるのを、そのブロックの job を手伝いながら `until` まで待つ (進行役だけが呼ぶ)。
    /// `spin` = 寝る前に回ってよい時間。
    pub fn help(&self, lane: usize, slot: usize, due: u32, spin: Duration, until: Option<Instant>) -> Waited {
        // 進行役がしばらく来なかった (デバイスが止まっていた) 間は、留めた job があると誰も進まなくて当たり前:
        // 時計をここから始める。
        let now = self.epoch.elapsed().as_millis() as u64;
        if now > self.helped_at_ms.load(Ordering::Relaxed) + ABSENT_MS {
            self.mark_progress();
        }
        let waited = self.help_until(lane, slot, due, spin, until);
        self.helped_at_ms.store(self.epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
        waited
    }

    fn help_until(&self, lane: usize, slot: usize, due: u32, spin: Duration, until: Option<Instant>) -> Waited {
        let shared = &*self.shared;
        let mut spin_until = Instant::now() + spin;
        let mut spins = 0u32;
        loop {
            if self.is_done(lane, slot) {
                return Waited::Done;
            }
            if let Some(entry) = shared.queue(due).pop() {
                shared.run_chain(entry, MASTER);
                spin_until = Instant::now() + spin;
                continue;
            }
            // 回っている間は終わりと待ち行列だけを見る (進みの合計は全 runner の cache line を読む)。
            spins = spins.wrapping_add(1);
            if !spins.is_multiple_of(SPINS_PER_CHECK) {
                std::hint::spin_loop();
                continue;
            }
            let now = Instant::now();
            if self.stuck() {
                self.abandon();
                return if self.is_done(lane, slot) { Waited::Done } else { Waited::Stalled };
            }
            if until.is_some_and(|t| now >= t) {
                return Waited::Late;
            }
            if now < spin_until {
                std::hint::spin_loop();
                continue;
            }
            // 登録してから見直す: 積む側 / 終える側は「積んで (終えて) から bit を読む」ので、どちらかが必ず相手を見る。
            let limit = until.map_or(POOL_WAIT_TIMEOUT_MS, |t| {
                // event の待ちは ms 刻み: 残りが 1 ms 未満なら回って待つ。
                u32::try_from((t - now).as_millis()).unwrap_or(POOL_WAIT_TIMEOUT_MS).min(POOL_WAIT_TIMEOUT_MS)
            });
            if limit == 0 {
                std::hint::spin_loop();
                continue;
            }
            shared.idle.fetch_or(1u64 << MASTER, Ordering::SeqCst);
            let mut signaled = false;
            if !(shared.queue(due).has_work() || self.is_done(lane, slot))
                && let Some(ev) = shared.events.get(MASTER)
            {
                signaled = ev.wait(limit) == WaitOutcome::Signaled;
            }
            shared.unregister(MASTER, signaled, POOL_WAIT_TIMEOUT_MS);
        }
    }

    /// 進みを今の値で覚え直す。
    fn mark_progress(&self) {
        self.seen_progress.store(self.shared.progress(), Ordering::Relaxed);
        self.seen_at_ms.store(self.epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// `POOL_WAIT_TIMEOUT_MS` の間、どの runner も進んでいない (手も plugin の dispatch も終えていない)。
    fn stuck(&self) -> bool {
        if self.shared.progress() != self.seen_progress.load(Ordering::Relaxed) {
            self.mark_progress();
            return false;
        }
        let since = self.seen_at_ms.load(Ordering::Relaxed);
        self.epoch.elapsed().as_millis() as u64 >= since + u64::from(POOL_WAIT_TIMEOUT_MS)
    }

    /// 流れている物を見捨てる: 以後 job は中身を走らせずに通過する。積まれている job はここで通過させ切るので、残るのは
    /// 止まった runner が持つ job (とその後続) だけ。通知 (WorkerPoolStalled) は notify thread が `is_stalled` を
    /// poll して送る — RT からは atomic store のみ (tracing / IPC 禁止)。
    fn abandon(&self) {
        self.shared.stalled.store(true, Ordering::SeqCst);
        while let Some(entry) = self.shared.pop() {
            self.shared.run_chain(entry, MASTER);
        }
    }

    /// 1 ブロックだけを流して終わりまで待つ (書き出し)。契約は [`Self::submit`] と同じで、[`PoolRun::InFlight`] が
    /// 返ったら [`Self::lane_open`] ([`EXPORT_LANE`]) が false になるまで続く。
    pub fn run(&self, ctx: RenderCtx<'_>) -> PoolRun {
        let due = ctx.due;
        self.set_now(due);
        let spin = spin_budget(ctx.params.frames, ctx.params.sample_rate);
        if !self.submit(EXPORT_LANE, 0, ctx, true, |_| false) {
            return PoolRun::Stalled;
        }
        match self.help(EXPORT_LANE, 0, due, spin, None) {
            Waited::Done if self.is_stalled() => PoolRun::Stalled,
            Waited::Done => PoolRun::Finished,
            Waited::Late | Waited::Stalled => PoolRun::InFlight,
        }
    }

    /// runner `runner` が plugin の dispatch を 1 回終えた (完了でも期限切れでも)。stall の判定の進みに数える
    /// (`DispatchShared::progress`)。書き手はその runner 自身だけ。
    #[inline]
    pub fn note_progress(&self, runner: usize) {
        self.shared.note_progress(runner);
    }
}

impl Drop for AudioWorkerPool {
    /// Tear the pool down: flag shutdown, wake every worker out of its event wait (INFINITE), join the
    /// threads **bounded**.
    ///
    /// v29 (plan §4): Drop は recycle ring 経由の off-thread (recv loop) で
    /// 走るが、 stuck worker を無限 join すると respawn 経路が二次ハングする
    /// ので有界化する。 pool (を持つ rig) が落ちるのは窓が閉じた後
    /// (進行役は流れているブロックがある間 rig を持つ — module doc) なので、
    /// worker は文脈を持っておらず、 block しうるのは event 待ち (INFINITE —
    /// ここで叩き起こす) だけ。 期限は 2×DISPATCH。 それでも抜けない worker
    /// (OS に止められたまま) は detach (leak) する。 detach した worker が後で動き出しても、
    /// `shared` (event を含む) は自分の `Arc` で生きていて、 待ち行列は空なので rig に触らない。
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        for ev in self.shared.events.iter().skip(1) {
            ev.set();
        }
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(u64::from(DISPATCH_TIMEOUT_MS) * 2);
        for h in std::mem::take(&mut self.workers) {
            // JoinHandle に timeout 付き join は無いので is_finished を poll
            // する (off-thread なので短い sleep は許容)。
            while !h.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if h.is_finished() {
                if h.join().is_err() {
                    tracing::error!("audio worker thread panicked");
                }
            } else {
                tracing::warn!(
                    "audio worker did not exit within the bounded join; detaching"
                );
            }
        }
        // event は `shared` が持ち、`shared` の最後の `Arc` と一緒に閉じる — detach した worker がまだ待っていても、
        // その worker が持つ `Arc` が event を生かす。
    }
}

/// 流す文脈が指す物が進行役のスレッドのスタックに無いこと (module doc の「窓」の規則) を debug build で見る。手の
/// 列挙で済ませない — `RenderCtx::referents` が field を残らず分解する。
fn off_stack(_ctx: &RenderCtx<'_>) {
    #[cfg(debug_assertions)]
    {
        let (low, high) = common::rt_thread::current_thread_stack();
        let on_stack = |(_, at): &(&str, usize)| (low..high).contains(at);
        let referents = _ctx.referents();
        assert!(
            !referents.iter().any(on_stack),
            "描画の文脈の {:?} が進行役のスレッドのスタック [0x{low:x}, 0x{high:x}) に居る — 進行役が戻ると、\
             流れている job が解放済み・再利用中のスタックを読み書きする",
            referents.iter().filter(|r| on_stack(r)).map(|(name, _)| *name).collect::<Vec<_>>()
        );
    }
}

/// 進行役が寝る前に回ってよい時間 = buffer 周期の 1/50。
///
/// 進行役は今出すブロックが終わるまで他にすることが無い。worker が job を終えた瞬間に寝て起こされると、その
/// 起床遅延 (実測 ~5 µs) が buffer ごとに乗る。一方で回り続けると plugin host の worker から core を奪うので、
/// 締め切りに比例した短い時間だけ回ってから寝る (256 frame @ 48 kHz で ~107 µs)。
pub fn spin_budget(frames: u32, sample_rate: u32) -> Duration {
    buffer_period(frames, sample_rate) / 50
}

/// buffer 1 つの長さ。
pub fn buffer_period(frames: u32, sample_rate: u32) -> Duration {
    Duration::from_micros(u64::from(frames) * 1_000_000 / u64::from(sample_rate.max(1)))
}

/// worker `runner` (= sync slot、slot 0 は進行役)。
fn run_worker(shared: &DispatchShared, shutdown: &AtomicBool, runner: usize) {
    let Some(wake) = shared.events.get(runner) else { return };
    // RT スケジューリング (`common::rt_thread`)。
    // worker が `run_worker` を抜けるまで持ち、抜けたら戻す。
    let _rt = common::rt_thread::promote("audio worker");
    common::cpu_topology::spare_one_cpu();
    let bit = 1u64 << runner;
    loop {
        // 登録してから見直す: 積む側は「積んでから bit を読む」ので、この後に積まれた job では必ず起こされる。
        shared.idle.fetch_or(bit, Ordering::SeqCst);
        if shared.has_work() {
            shared.unregister(runner, false, POOL_WAIT_TIMEOUT_MS);
            // 予約済みで未書き込みの席 (書き手が次の命令で書く) を待つ間だけ回る。
            std::hint::spin_loop();
        } else {
            // 仕事が積まれるまで寝る (bit は起こした側が下ろしている)。不変条件 4 が禁じているのは「**他プロセスの完了
            // 待ち**を無限にすること」で、この event は同一プロセスの runner が起こす。RT deadline を握らない (起きなけ
            // れば何も走らないだけ) ので INFINITE でよい。完了待ちの側 (進行役) は bounded。
            let _ = wake.wait_forever(); // arch-lint: allow-infinite
        }
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        while let Some(entry) = shared.pop() {
            shared.run_chain(entry, runner);
        }
    }
}

/// 止まった runner (生き残り) を、worker の thread を外から止めて作る検査 (止め方は `tests::suspend`)。
#[cfg(test)]
mod tests;
