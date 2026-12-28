//! r.md #89: クロス変調の評価計画 (`ModPlan`) と位相表 (`ModPhaseTable`) を
//! **off-thread で作って RT へ配送する**側。
//!
//! 設計正本 `docs/plan_rmd_88_89_cross_modulation.md` §2.4 / §4-6。
//!
//! 2 つを分けてあるのは構築コストが 3 桁違うから:
//!
//! - [`ModPlanPublisher`] — plan は `Song::mod_sources` の DFS なので μs オーダー。
//!   IPC スレッドで同期に作ってよい。ただし **内容が変わったときだけ**配送する
//!   (毎便載せると RT が毎 buffer 位相を捨てて張り直すことになる)。
//! - [`ModPhaseTableBuilder`] — 表は曲頭から曲末まで 64 サンプル刻みでループを
//!   回す (5 分の曲で 20 万刻み)。IPC スレッドで同期に張るとツマミを動かすたびに
//!   パイプが詰まるので、**最新の要求だけ残す郵便受け + 専用スレッド**にする。
//!   構築中は旧表 + 閉形式シードで凌ぐ。

use std::sync::Arc;

use common::mod_graph::{ModPhaseTable, ModPlan, ModRuntime, PhaseInputs, build_plan};
use common::model::Song;
use common::protocol::ProjectKey;

use crate::graph::render_graph::BLOCK_SLOTS;
use crate::mod_tick::{ModBlock, ModTickBuffers};

/// RT へ配送する 1 組 (評価計画と、それに合わせて確保済みの RT 状態と器)。
///
/// `ModRuntime::install` は `Vec::resize` し、器 ([`ModTickBuffers`]) は plan の大きさで確保するので
/// **必ず off-thread で**作る ([`Self::new`])。RT の差し替え ([`crate::mod_tick::ModTickRunner::install`])
/// は旧い 1 組を同じ型で返す (recycle で off-thread に落とす)。
#[derive(Debug)]
pub struct ModPlanDelivery {
    pub plan: Arc<ModPlan>,
    pub rt: ModRuntime,
    pub bufs: ModTickBuffers,
    /// 描き溜めるブロックごとの値面の器 (書き出しは使わない)。
    pub blocks: Vec<ModBlock>,
}

impl ModPlanDelivery {
    /// `plan` を走らせる RT 状態と器を確保する (off-thread)。
    #[must_use]
    pub fn new(plan: Arc<ModPlan>) -> Self {
        Self::with_room(plan, (0, 0))
    }

    /// [`Self::new`] の、GUI へ出す面の器を `(ソース, 深さ)` の数 `room` 以上にする版 ([`ModBlock::for_plan`])。
    fn with_room(plan: Arc<ModPlan>, room: (usize, usize)) -> Self {
        let room = (room.0.max(plan.nodes.len()), room.1.max(plan.depth_groups.len()));
        let mut rt = ModRuntime::default();
        rt.install(&plan);
        let bufs = ModTickBuffers::for_plan(&plan);
        let blocks = (0..BLOCK_SLOTS).map(|_| ModBlock::for_plan(&plan, room)).collect();
        Self { plan, rt, bufs, blocks }
    }
}

/// 評価計画を作り、前回と違うときだけ配送物を返す。
#[derive(Debug, Default)]
pub struct ModPlanPublisher {
    last: Option<Arc<ModPlan>>,
    generation: u64,
    /// これまでに配送した計画の、`(ソース, 深さ)` の数の最大。
    room: (usize, usize),
    /// 直近に計画を作った song と sample rate。同じ song (同じ `Arc`) の再配送は作るまでもなく同じ計画なので作らない
    /// (`Weak` なので中身は延命しないが、確保は残るのでアドレスが別の song に再利用されることもない)。
    built_from: Option<(std::sync::Weak<Song>, u32)>,
    /// 直近に要求した位相表の長さ [秒] と材料 ([`Self::stale_table`])。
    table: Option<(f64, PhaseInputs)>,
}

impl ModPlanPublisher {
    /// `song` から評価計画を作る。**世代以外が前回と同じなら `None`** (据え置き)。
    pub fn build(&mut self, song: &Arc<Song>, sample_rate: u32) -> Option<ModPlanDelivery> {
        if self.built_from.as_ref().is_some_and(|(s, sr)| std::ptr::eq(s.as_ptr(), Arc::as_ptr(song)) && *sr == sample_rate) {
            return None;
        }
        self.built_from = Some((Arc::downgrade(song), sample_rate));
        let sr = f64::from(sample_rate.max(1));
        // `FromBeat` の anchor を秒へ換算する (テンポマップが要るので呼び側の仕事)。
        #[allow(clippy::cast_precision_loss)]
        // 前回と同じ世代で作り、まるごと比べる (深さの群だけの編集も、track の並べ替えで lane の置き場が変わったのも載せる)。
        let mut plan = build_plan(song, self.generation, |beat| {
            common::automation::beats_to_samples(song, sample_rate, beat) as f64 / sr
        });
        if self.last.as_deref() == Some(&plan) {
            return None;
        }
        self.generation += 1;
        plan.generation = self.generation;
        let plan = Arc::new(plan);
        self.last = Some(Arc::clone(&plan));
        self.room = (self.room.0.max(plan.nodes.len()), self.room.1.max(plan.depth_groups.len()));
        Some(ModPlanDelivery::with_room(plan, self.room))
    }

    /// 直近に配送した評価計画 (まだ無ければ `None`)。[`crate::mod_tick::FollowerMaps`] を
    /// schedule の差し替えに合わせて作り直すときに使う。
    #[must_use]
    pub fn latest(&self) -> Option<&Arc<ModPlan>> {
        self.last.as_ref()
    }

    /// 位相表を張り直すなら、その材料。`song` は直近に [`Self::build`] へ渡したもの、`length_secs` はその曲末。
    ///
    /// - 表が読むもの (計画・テンポ・速さや深さのカーブ) が変わったとき。古い表のままだと、シークした後の位相が、通しの再生や
    ///   書き出し (毎回その時点の曲で張る) と食い違う。
    /// - 曲が表より長くなったとき。足りないまま曲末の先へシークすると閉形式シードへ落ちる。短くなったときは張り直さない
    ///   (余った表は読まれないだけで、クリップを動かすたびに張らずに済む)。
    pub fn stale_table(&mut self, song: &Song, sample_rate: u32, length_secs: f64) -> Option<PhaseInputs> {
        let inputs = PhaseInputs::of(self.last.as_deref()?, song, sample_rate);
        if self.table.as_ref().is_some_and(|(len, prev)| length_secs <= *len && *prev == inputs) {
            return None;
        }
        self.table = Some((length_secs, inputs.clone()));
        Some(inputs)
    }
}

/// 位相表を張る専用スレッドと、その郵便受け。
pub struct ModPhaseTableBuilder {
    request: Arc<Mailbox>,
    done_rx: std::sync::mpsc::Receiver<(ProjectKey, Arc<ModPhaseTable>)>,
}

/// project ごとに最新の要求だけ残す郵便受け (古い要求は捨てる — 途中の形は誰も要らない)。
/// 複数 project (`docs/plan_project_tabs.md`) でも 1 スレッドで順に張る。
type Mailbox = (
    std::sync::Mutex<std::collections::VecDeque<Request>>,
    std::sync::Condvar,
);

struct Request {
    project: ProjectKey,
    plan: Arc<ModPlan>,
    inputs: PhaseInputs,
    length_secs: f64,
}

impl ModPhaseTableBuilder {
    #[must_use]
    pub fn spawn() -> Self {
        let request: Arc<Mailbox> = Arc::new((
            std::sync::Mutex::new(std::collections::VecDeque::new()),
            std::sync::Condvar::new(),
        ));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let mailbox = Arc::clone(&request);
        // spawn 失敗 (スレッド枯渇) は「表が張られない」= 閉形式シードに倒れる
        // だけで、音は出続ける。起動を止める理由にはしない。
        if std::thread::Builder::new()
            .name("mod-phase-table".into())
            .spawn(move || worker_loop(&mailbox, &done_tx))
            .is_err()
        {
            tracing::warn!("位相表スレッドを起こせませんでした (閉形式シードに倒れます)");
        }
        Self { request, done_rx }
    }

    /// 表の張り直しを要求する。
    ///
    /// 積分が要らない plan (= rate を変調していない曲) では何もしない —
    /// **既存曲のコストはゼロ**。
    pub fn request(
        &self,
        project: ProjectKey,
        plan: Arc<ModPlan>,
        inputs: PhaseInputs,
        length_secs: f64,
    ) {
        let (lock, cv) = &*self.request;
        if let Ok(mut queue) = lock.lock() {
            // 同じ project の古い要求は捨てる (最新だけ残す)。
            queue.retain(|r| r.project != project);
            queue.push_back(Request {
                project,
                plan,
                inputs,
                length_secs,
            });
            cv.notify_one();
        }
    }

    /// 完成した表を受け取る (無ければ空)。同じ project で溜まっていたら最新の 1 枚だけ。
    #[must_use]
    pub fn take_finished(&self) -> Vec<(ProjectKey, Arc<ModPhaseTable>)> {
        let mut latest: Vec<(ProjectKey, Arc<ModPhaseTable>)> = Vec::new();
        while let Ok((key, t)) = self.done_rx.try_recv() {
            latest.retain(|(k, _)| *k != key);
            latest.push((key, t));
        }
        latest
    }
}

/// 郵便受けを待って表を張り続ける。`done_tx` が閉じたら (= recv loop が畳まれたら)
/// 終わる。
fn worker_loop(
    mailbox: &Mailbox,
    done_tx: &std::sync::mpsc::Sender<(ProjectKey, Arc<ModPhaseTable>)>,
) {
    while let Some(job) = wait_for_request(mailbox) {
        let table = ModPhaseTable::build(&job.plan, &job.inputs, job.length_secs);
        if done_tx.send((job.project, Arc::new(table))).is_err() {
            return;
        }
    }
}

/// 要求が入るまで待つ。lock が毒されたら `None` (= スレッドを畳む)。
fn wait_for_request(mailbox: &Mailbox) -> Option<Request> {
    let (lock, cv) = mailbox;
    let mut queue = lock.lock().ok()?;
    while queue.is_empty() {
        queue = cv.wait(queue).ok()?;
    }
    queue.pop_front()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::{curve_clip, lfo};
    use common::model::{AutomationLane, AutomationTarget, ClipContent, ModParam, ModRouting, Polarity, Track};

    /// 位相表は、表が読むものが変わった編集でだけ張り直す。計画が同じでも、速さのカーブやテンポを変えれば位相は変わる。
    #[test]
    fn 位相表は_読むものが変わったときだけ張り直す() {
        const SR: u32 = 48_000;
        let mut song = Song {
            tracks: vec![Track { id: 1, ..Track::default() }],
            mod_sources: vec![lfo(1, 1, 2.0)],
            ..Song::default()
        };
        let mut lane = AutomationLane::new(AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate }, 2.0);
        lane.clips.push(curve_clip(&mut song, 1, 8.0, &[(0.0, 1.0), (8.0, 9.0)]));
        song.push_lane(1, lane);
        let mut tempo = AutomationLane::new(AutomationTarget::SongTempo, 120.0);
        tempo.clips.push(curve_clip(&mut song, 1, 8.0, &[(0.0, 120.0), (8.0, 90.0)]));
        song.song_lanes.push(tempo);
        song.song_mod_routings.push(ModRouting {
            id: 1,
            source_id: 1,
            target: AutomationTarget::SongTempo,
            depth: 0.2,
            polarity: Polarity::Bipolar,
            enabled: true,
        });

        let mut publisher = ModPlanPublisher::default();
        let mut stale = |song: &Song, length_secs: f64| {
            let song = Arc::new(song.clone());
            let _ = publisher.build(&song, SR);
            publisher.stale_table(&song, SR, length_secs).is_some()
        };
        assert!(stale(&song, 8.0), "最初の表");
        assert!(!stale(&song, 8.0), "同じ曲");
        assert!(!stale(&song, 4.0), "短くなった");
        assert!(stale(&song, 9.0), "表より長くなった");
        type Edit = fn(&mut Song);
        let edits: [(&str, bool, Edit); 8] = [
            ("カーブの点", true, |s| {
                let id = s.tracks[0].automation_lanes[0].clips[0].content_id;
                let Some(ClipContent::Automation(curve)) = s.clip_contents.get_mut(&id) else { panic!("カーブ") };
                curve.points[1].value = 4.0;
            }),
            ("カーブのクリップの位置", true, |s| s.tracks[0].automation_lanes[0].clips[0].start_beat = 1.0),
            ("テンポ", true, |s| s.bpm = 90.0),
            ("テンポのカーブ", true, |s| s.song_lanes[0].clips[0].start_beat = 1.0),
            ("テンポに掛けた変調", true, |s| s.song_mod_routings[0].depth = 0.3),
            ("LFO の速さ (計画)", true, |s| s.mod_sources = vec![lfo(1, 1, 3.0)]),
            ("カーブのクリップの色", false, |s| s.tracks[0].automation_lanes[0].clips[0].color = Some([1.0, 0.0, 0.0])),
            ("音量", false, |s| s.tracks[0].volume = 0.5),
        ];
        for (name, want, edit) in edits {
            edit(&mut song);
            assert_eq!(stale(&song, 9.0), want, "{name}");
            assert!(!stale(&song, 9.0), "{name} の後、同じ曲をもう一度");
        }
    }
}
