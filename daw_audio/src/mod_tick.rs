//! 変調の**制御グリッド走行体** — buffer を 64 サンプルの刻みに割り、
//! `common::mod_graph::tick` を回して刻みごとの値面を作る。
//!
//! 設計正本 `docs/plan_rmd_88_89_cross_modulation.md` §2.2 / §4-3 / §4-4。
//!
//! # なぜ 1 本なのか
//!
//! live (`engine.rs`) と書き出し (`export.rs`) は buffer 長が違う (device の
//! 実測長 vs 1024 固定)。変調を「buffer の頭で 1 回評価して buffer 定数として
//! 当てる」と、**同じ曲でも段差の位置が両者で違う** — 聴いた通りに書き出されない。
//! `render_master_buffer` を live/export で共有しているのと同じ理由 (アーキ不変条件 6)
//! で、刻みの割り方・transport の進め方・値面の作り方もここ 1 本にする。
//!
//! # 刻み境界は絶対 song サンプル位置に整列する
//!
//! 刻み `k` の境界は絶対サンプル `k * MOD_TICK_FRAMES`。buffer の切れ目ではなく
//! 曲の頭からの位置で決まるので、buffer 長が 480 だろうと 1024 だろうと **踏む刻みの
//! 列が同じ**になる。同じ sample rate なら live と WAV がビット一致する。
//!
//! # transport の進め方は `next_mark` が SSoT
//!
//! `secs` は刻み番号からの積、`beat` は累算、`bpm` は `SongTempo` カーブ + その変調。
//! [`ModPhaseTable`] の構築も `mod_graph::locate` もこの同じ漸化式を踏むので、
//! 「どこから再生しても同じ位相」が近似ではなく厳密に成立する。ここで独自に
//! `playhead_beats += frames * bpm / (60·SR)` と進めると、その一致が壊れる。
//!
//! # 1 buffer の順番
//!
//! [`ModTickRunner::mark_at`] (buffer 頭の拍とテンポ) → `LauncherRuntime::update` (どのセルが鳴るか) →
//! [`ModTickRunner::run_buffer`] (刻み)。変調のつまみと深さのレーンはランチャーのセルが鳴らすこともあるので、行の
//! 供給元が決まってから刻みを評価する。供給元は buffer 頭の拍とテンポだけで決まるので、この順番に輪は無い。
//!
//! RT 安全: 確保・ロック・I/O 無し。`ModSourceKind` を clone しない
//! (`MsegConfig.points` / `StepsConfig.values` が `Vec` なので clone は heap 確保)。

use std::sync::Arc;

use crate::buffer_tempo::BufferTempo;
use common::mod_graph::{
    LaneSlot, ModPhaseTable, ModPlan, ModRuntime, NoteAnchor, PhaseMark, PlanLane, Reseed, SlotHead, TempoSource, TickCtx,
};
use common::mod_plane::Wrapped;
use common::song_index::SongIndex;

/// 制御グリッドの刻み幅 (サンプル)。定義の SSoT は `common::mod_graph` で、
/// ここは daw_audio 側の再公開 (`crate::automation` の automation サブバッファ刻みが
/// これを引く — automation の段と変調の段は **同じ格子でなければならない**)。
pub use common::mod_graph::MOD_TICK_FRAMES;
use common::mod_plane::{ModPlane, ModTickPlane, ModTickPlaneRef};
use common::model::{AutomationTarget, ModParam, Song};

use crate::automation::is_recording;
use crate::engine_shared::RecordingLanes;
use crate::graph::follower::FollowerHist;
use crate::launcher::render::{lane_value, phase_at_frame};
use crate::launcher::{RowPhase, RowSourceTable};
use crate::mixer::TrackScratch;
use crate::mod_plan_publish::ModPlanDelivery;
use crate::sequencer::NoteClock;

/// 1 buffer で踏みうる刻みの上限 (`MAX_FRAMES / MOD_TICK_FRAMES` + 前後の端数 2)。
/// 行 / mark の器はこの数で事前確保して RT で伸ばさない。
pub const MAX_TICKS_PER_BUFFER: usize =
    common::process_data::MAX_FRAMES / MOD_TICK_FRAMES as usize + 2;

/// フォロワー係数のうち変調できるもの (刻みごとに引き直す)。
pub const FOLLOWER_PARAMS: [ModParam; 5] = [
    ModParam::FollowerAttack,
    ModParam::FollowerRelease,
    ModParam::FollowerGain,
    ModParam::FollowerHpHz,
    ModParam::FollowerLpHz,
];

/// 1 刻みぶんのフォロワー実効係数 (plain 単位)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FollowerEff {
    pub attack_ms: f32,
    pub release_ms: f32,
    pub gain: f32,
    pub hp_hz: f32,
    pub lp_hz: f32,
}

/// buffer の 1 区間 (刻みに割った断片)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickSpan {
    /// 値面の行番号 (この区間の**入口**の値)。
    pub row: usize,
    /// buffer 内の frame offset。
    pub frame: u32,
    /// この区間の frame 数。
    pub frames: u32,
}

/// plan の大きさで確保した RT の器。**off-thread で作って plan と一緒に届ける**
/// ([`crate::mod_plan_publish::ModPlanDelivery`])。ソース数に上限を置かない
/// (`docs/plan_unbounded_tracks.md` §2.7) ので、器は曲が要る大きさで plan ごとに作り直す
/// — RT で伸ばすと再確保になる。
#[derive(Debug, Default)]
pub struct ModTickBuffers {
    plane: ModTickPlane,
    heads: Vec<SlotHead>,
    row: Vec<f32>,
    depth_row: Vec<f32>,
    depth_ids: Vec<u32>,
    note_cols: Vec<u32>,
    follower_eff: Vec<FollowerEff>,
    follower_cols: Vec<u16>,
    publish: ModPlane,
}

impl ModTickBuffers {
    /// `plan` を走らせるのに要る器 (off-thread)。plan から決まる列 (動くフォロワー / 動く深さ) もここで解く
    /// — ソース数に比例する走査を RT の install に持ち込まない。
    #[must_use]
    pub fn for_plan(plan: &ModPlan) -> Self {
        let (n, d) = (plan.nodes.len(), plan.depth_groups.len());
        let mut follower_cols = Vec::with_capacity(n);
        follower_cols.extend(moving_followers(plan));
        let note_cols = plan.note_slots();
        Self {
            plane: ModTickPlane::with_capacity(n, d, note_cols.len(), MAX_TICKS_PER_BUFFER),
            heads: Vec::with_capacity(n * MAX_TICKS_PER_BUFFER),
            row: Vec::with_capacity(n),
            depth_row: Vec::with_capacity(d),
            depth_ids: plan.depth_groups.iter().map(|g| g.routing_id).collect(),
            note_cols,
            follower_eff: Vec::with_capacity(n * MAX_TICKS_PER_BUFFER),
            follower_cols,
            publish: ModPlane::with_capacity(n, d),
        }
    }
}

/// 1 ブロックぶんの値面の写し ([`ModTickRunner::snapshot_into`])。ブロックを重ねて流すと、走行体の面は先のブロックの
/// 値に進んでいるので、手はブロックごとの写しを読む。
#[derive(Debug, Default)]
pub struct ModBlock {
    plane: ModTickPlane,
    eff: Vec<FollowerEff>,
    n_cols: usize,
    spans: Vec<TickSpan>,
    /// GUI へ出す 1 点の面 (ブロックの頭の値)。聞こえる頃には plan が替わっているかもしれないので、描いた plan の id で
    /// 先に解いておく。
    shown: ModPlane,
}

impl ModBlock {
    /// `plan` を走らせるのに要る器 (off-thread)。`room` = GUI へ出す面の器の大きさ (`(ソース, 深さ)` の数。
    /// [`Self::keep_shown`] で前の plan の値を引き継ぐので、これまでに配送したどの plan も入ること)。
    #[must_use]
    pub fn for_plan(plan: &ModPlan, room: (usize, usize)) -> Self {
        let (n, d) = (plan.nodes.len(), plan.depth_groups.len());
        Self {
            plane: ModTickPlane::with_capacity(n, d, plan.note_slots().len(), MAX_TICKS_PER_BUFFER),
            eff: Vec::with_capacity(n * MAX_TICKS_PER_BUFFER),
            n_cols: 0,
            spans: Vec::with_capacity(MAX_TICKS_PER_BUFFER),
            shown: ModPlane::with_capacity(room.0, room.1),
        }
    }

    #[must_use]
    pub fn plane<'a>(&'a self, plan: &'a ModPlan) -> ModTickPlaneRef<'a> {
        self.plane.as_ref().with_nodes(&plan.nodes)
    }

    #[must_use]
    pub fn follower_drive<'a>(&'a self, col_of_slot: &'a [u16], first_sample: u64) -> FollowerDrive<'a> {
        FollowerDrive { spans: &self.spans, first_sample, col_of_slot, eff: &self.eff, n_cols: self.n_cols }
    }

    /// GUI へ出す 1 点の面 (ブロックの頭の値)。
    #[must_use]
    pub fn shown(&self) -> &ModPlane {
        &self.shown
    }

    /// まだ聞こえていないブロックの器を差し替えた: 前の器 `old` から、GUI へ出す値だけを引き継ぐ (RT 安全: [`Self::for_plan`])。
    pub fn keep_shown(&mut self, old: &Self) {
        self.shown.copy_from(&old.shown);
    }
}

/// 値面の頭の行と位相を、id つきの 1 点の面へ写す。
fn publish_plane(plane: &ModTickPlane, plan: &ModPlan, (tick, phases): (i64, &[f64]), dst: &mut ModPlane) {
    dst.clear();
    let row = plane.as_ref().row(0);
    for (i, id) in plan.slot_ids.iter().enumerate() {
        dst.push(*id, row.values.get(i).copied().unwrap_or(0.0));
    }
    dst.set_phases(tick, phases.iter().copied());
    // r.md #89 Q9: 深さの実効値も一緒に出す — GUI の深さリング / 到達値表示が
    // 「動いている深さ」を見られないと、ラックの表示と音が食い違う。
    for (i, g) in plan.depth_groups.iter().enumerate() {
        dst.push_depth(g.routing_id, row.depths.get(i).copied().unwrap_or(g.base_depth));
    }
}

/// 係数が **動く** フォロワーの plan slot (plan 順)。動かす経路は変調の辺と automation lane の
/// 2 つ (r.md #89 Q4)。lane を数えないと「レーンで Attack を描いたのに compile 時の係数のまま
/// 鳴る」になる。
fn moving_followers(plan: &ModPlan) -> impl Iterator<Item = u16> + '_ {
    plan.nodes.iter().enumerate().filter_map(|(slot, node)| {
        let s = u16::try_from(slot).ok()?;
        let by_edge = node.in_edges.iter().any(|e| FOLLOWER_PARAMS.contains(&e.param));
        let by_lane = plan.lanes.iter().any(|l| matches!(l.to, LaneSlot::Param { slot, param } if slot == s && FOLLOWER_PARAMS.contains(&param)));
        (by_edge || by_lane).then_some(s)
    })
}

/// [`Schedule::follower_keys`](crate::graph::Schedule) と plan の対応表 (off-thread で作り、plan か
/// schedule を載せる便に同梱する。RT は差し替えるだけ)。
#[derive(Debug, Default)]
pub struct FollowerMaps {
    /// schedule slot → 係数表の列 ([`FollowerDrive::col_of_slot`])。変調されていないフォロワーは `u16::MAX`。
    pub cols: Vec<u16>,
    /// plan slot → schedule の follower index。`u16::MAX` = 対応なし。`mod_graph::tick` は envelope
    /// follower の値を `ModRuntime::set_follower` 経由でしか受け取らない (slot 取り違えを型で防ぐ設計)
    /// ので、engine は毎刻みこの写像で `Schedule::follower_slots[i].env` を引く。
    pub env_of_slot: Vec<u16>,
}

impl FollowerMaps {
    /// `plan` と `follower_keys` (schedule slot → `ModSource::id`) から作る。**plan / schedule の
    /// どちらかが変わったら作り直す** (毎刻み線形探索しないための表)。
    #[must_use]
    pub fn build(plan: &ModPlan, follower_keys: &[u32]) -> Self {
        let moving: Vec<u16> = moving_followers(plan).collect();
        let cols = follower_keys
            .iter()
            .map(|id| {
                plan.slot_of(*id)
                    .and_then(|s| moving.iter().position(|c| *c == s))
                    .and_then(|c| u16::try_from(c).ok())
                    .unwrap_or(u16::MAX)
            })
            .collect();
        let mut env_of_slot = vec![u16::MAX; plan.nodes.len()];
        for (i, id) in follower_keys.iter().enumerate() {
            if let Some(slot) = plan.slot_of(*id)
                && let Ok(idx) = u16::try_from(i)
                && let Some(cell) = env_of_slot.get_mut(usize::from(slot))
            {
                *cell = idx;
            }
        }
        Self { cols, env_of_slot }
    }
}

/// 制御グリッドを走る本体。engine (`LocalState`) と export (`render_loop`) が
/// 1 つずつ持つ。
#[derive(Debug, Default)]
pub struct ModTickRunner {
    /// off-RT で作られた評価計画 (RT は読むだけ)。
    pub plan: Arc<ModPlan>,
    /// 積分 tier の位相表 (off-thread build)。無ければ閉形式シードに倒れる。
    pub table: Option<Arc<ModPhaseTable>>,
    /// 走行中に届いた位相表に、まだ位相を合わせていない ([`Self::set_table`])。
    table_arrived: bool,
    /// 位相 / 値 / base を持つ RT 状態 (plan と対で差し替える)。
    pub rt: ModRuntime,

    /// 値面の行 0 が指す刻み番号。`i64::MIN` = 未着地 (次の buffer で張り直す)。
    first_tick: i64,
    /// `marks[i]` = 刻み `first_tick + i` の入口の transport 状態。
    /// 行と 1:1 で、行を捨てるときに同じだけ捨てる。
    marks: Vec<PhaseMark>,
    /// 同じ行の、刻みの頭での各ソースの走行状態 (列 = plan の slot)。計画を差し替えたとき、鳴っている所から続けるため。
    heads: Vec<SlotHead>,
    /// 次に評価する刻み (= `first_tick + marks.len()`) の transport 状態。
    next_mark: PhaseMark,

    /// 刻みごとの値面 (この buffer が参照する範囲)。
    plane: ModTickPlane,
    /// 1 行ぶんの scratch。
    row: Vec<f32>,
    /// r.md #89 Q9: 深さの 1 行ぶん scratch (列 = `plan.depth_groups`)。
    depth_row: Vec<f32>,
    /// 同上の列 id (`plane.reset` に渡す。plan 差し替え時にだけ作り直す)。
    depth_ids: Vec<u32>,
    /// ノート起点のソースの列 ([`ModPlan::note_slots`]。plan と一緒に届く)。
    note_cols: Vec<u32>,
    /// フォロワー係数の刻みごとの表 (行 = 刻み、列 = `follower_cols`)。
    /// 係数が変調されているフォロワーが 1 つも無ければ空 = ゼロコスト。
    follower_eff: Vec<FollowerEff>,
    /// `follower_eff` の列に対応する plan slot。
    follower_cols: Vec<u16>,
    /// GUI / sidecar へ出す 1 点の面。
    publish: ModPlane,
    /// この buffer の区間割り。
    spans: Vec<TickSpan>,
    /// ここまでの折返しで戻った量。
    pub wrapped: Wrapped,
}

impl ModTickRunner {
    #[must_use]
    pub fn new() -> Self {
        // 器は空の plan の大きさ (= 0)。実際の器は plan と一緒に届く ([`Self::install`])。
        let plan = Arc::new(ModPlan::default());
        let ModTickBuffers { plane, heads, row, depth_row, depth_ids, note_cols, follower_eff, follower_cols, publish } =
            ModTickBuffers::for_plan(&plan);
        Self {
            plan,
            table: None,
            table_arrived: false,
            rt: ModRuntime::default(),
            first_tick: i64::MIN,
            marks: Vec::with_capacity(MAX_TICKS_PER_BUFFER),
            heads,
            next_mark: PhaseMark::default(),
            plane,
            row,
            depth_row,
            depth_ids,
            note_cols,
            follower_eff,
            follower_cols,
            publish,
            spans: Vec::with_capacity(MAX_TICKS_PER_BUFFER),
            wrapped: Wrapped::default(),
        }
    }

    /// 絶対サンプル位置 `sample` の transport。評価済みの刻みと、次に評価する刻みの中だけ解ける (外と、着地する前は
    /// `None` = [`Self::locate`] が要る)。刻みの中は bpm 一定で進める (`next_mark` と同じ規則)。
    ///
    /// buffer の頭は、前の buffer が評価し終えているか、次に評価する刻みそのものなので、その buffer の刻みを評価する前に
    /// 決まる。engine は **buffer 末の拍** もこれで取り、 次 buffer の `locate` (plan 差し替え直後の
    /// 張り直し) の起点に使う。 buffer 頭の拍をそのまま起点にすると、 再生中に LoadSong が
    /// 来るたびに拍が 1 buffer ぶん遅れて累積した (再生中に変調器を編集すると音が遅れる)。
    #[must_use]
    pub fn mark_at(&self, sample: u64, sample_rate: u32) -> Option<PhaseMark> {
        if self.first_tick == i64::MIN {
            return None;
        }
        let i = usize::try_from(tick_of(sample) - self.first_tick).ok()?;
        let mark = if i == self.marks.len() { self.next_mark } else { *self.marks.get(i)? };
        let rem = (sample % u64::from(MOD_TICK_FRAMES)) as f64 / f64::from(sample_rate.max(1));
        Some(PhaseMark { beat: mark.beat + rem * mark.bpm / 60.0, secs: mark.secs + rem, bpm: mark.bpm })
    }

    /// 評価済みの buffer (`first` から `frames`、頭のテンポ `bpm`) の、拍とサンプルの対応。
    #[must_use]
    pub fn buffer_tempo(&self, bpm: f32, first: u64, frames: u32, sample_rate: u32) -> BufferTempo {
        BufferTempo::of_ticks(bpm, first, frames, sample_rate, |at| Some(self.mark_at(at, sample_rate)?.bpm))
    }

    /// 値面に載せる slot 数 (= plan の node 数)。
    #[must_use]
    #[inline]
    fn n_slots(&self) -> usize {
        self.plan.nodes.len()
    }

    /// 新しい plan と、それに合わせて **off-thread で `install` 済み**の RT 状態と器を
    /// 差し込む (`ModRuntime::install` は `Vec::resize` するので RT では走らせない)。
    ///
    /// 絶対サンプル位置 `at` (= 次の buffer の頭) の刻みを前の計画で評価してあれば、位相も拍もそこから続ける
    /// ([`ModRuntime::continue_from`])。シードし直すと、編集に関わらない音に依る LFO まで跳ぶ。評価していなければ (着地前 /
    /// 折返しの直後 / [`Self::request_locate`] の後) 走行状態は捨てて、次の buffer で張り直す。
    ///
    /// 戻り値は **旧 plan と旧 RT 状態と旧器** — どれも `Vec` を抱えるので、
    /// audio thread で drop させず呼び出し側が recycle 経路へ渡すこと
    /// (`self.plan = plan` の代入で旧 `Arc` を落とすと、最後の参照だったときに
    /// `Vec<ModNode>` / 各 `in_edges` / MSEG の `points` が RT で free される)。
    pub fn install(&mut self, delivery: ModPlanDelivery, at: u64) -> ModPlanDelivery {
        let ModPlanDelivery { plan, mut rt, mut bufs, blocks } = delivery;
        let tick = tick_of(at);
        let n = self.n_slots();
        let row = if self.first_tick == i64::MIN { None } else { usize::try_from(tick - self.first_tick).ok() };
        self.first_tick = i64::MIN;
        if let Some(r) = row
            && let (Some(&mark), Some(heads)) = (self.marks.get(r), self.heads.get(r * n..(r + 1) * n))
        {
            rt.continue_from(&plan, &self.plan, heads, tick);
            (self.first_tick, self.next_mark) = (tick, mark);
        }
        std::mem::swap(&mut self.plane, &mut bufs.plane);
        std::mem::swap(&mut self.heads, &mut bufs.heads);
        std::mem::swap(&mut self.row, &mut bufs.row);
        std::mem::swap(&mut self.depth_row, &mut bufs.depth_row);
        std::mem::swap(&mut self.depth_ids, &mut bufs.depth_ids);
        std::mem::swap(&mut self.note_cols, &mut bufs.note_cols);
        std::mem::swap(&mut self.follower_eff, &mut bufs.follower_eff);
        std::mem::swap(&mut self.follower_cols, &mut bufs.follower_cols);
        std::mem::swap(&mut self.publish, &mut bufs.publish);
        // `follower_cols` / `depth_ids` / `note_cols` は `ModTickBuffers::for_plan` が plan から解いて届けた列。
        let old_plan = std::mem::replace(&mut self.plan, plan);
        self.clear_rows();
        ModPlanDelivery { plan: old_plan, rt: std::mem::replace(&mut self.rt, rt), bufs, blocks }
    }

    /// 評価済みの行を全部捨てる (列は今の計画のもの)。
    fn clear_rows(&mut self) {
        self.marks.clear();
        self.heads.clear();
        self.plane.reset(&self.plan.slot_ids, &self.depth_ids, &self.note_cols, MOD_TICK_FRAMES);
        self.follower_eff.clear();
    }

    /// 位相表を差し替える (旧表を返す — 呼び出し側が recycle する)。
    ///
    /// **走行中なら、次の刻みから新しい表の位相に合わせる** (拍と、音に依るソースの位相は続きのまま)。表は off-thread で
    /// 数十万刻みを回して作るので、曲を開いた直後や Hz を動かした直後は「表が届く前に再生が始まる」。その間
    /// [`common::mod_graph::locate`] は表無しで閉形式シードに倒れるので、合わせないと **積分 tier がシークするまで別の
    /// 位相で鳴り続ける** (= 聴いた音と書き出しが一致しない)。
    pub fn set_table(&mut self, table: Option<Arc<ModPhaseTable>>) -> Option<Arc<ModPhaseTable>> {
        let prev = std::mem::replace(&mut self.table, table);
        self.table_arrived = self.first_tick != i64::MIN;
        prev
    }

    /// **シーク / ループ折返し / 再生開始で位相と transport を張り直す。**
    ///
    /// `beat` は tempo map が逆算した `sample` 位置の拍。刻み境界へ丸めた位置で
    /// 張り直すので、以降の前進は位相表と同じ格子に乗る。
    pub fn locate(&mut self, song: &Song, index: &SongIndex, sample: u64, beat: f64, sample_rate: u32) {
        let tempo = TempoSource::new(song, index.song_store(song));
        let k = tick_of(sample);
        let dt = dt_secs(sample_rate);
        let rem = sample % u64::from(MOD_TICK_FRAMES);
        let bpm0 = f64::from(tempo.base_at(beat)).max(1.0);
        // 刻み境界の拍 (sample が境界の途中なら手前の境界へ戻す)。刻み内は
        // bpm 一定 (= `next_mark` と同じ規則) なので線形に戻せる。
        let boundary_beat =
            beat - (rem as f64 / f64::from(sample_rate.max(1))) * bpm0 / 60.0;
        common::mod_graph::locate(
            &self.plan,
            &mut self.rt,
            self.table.as_deref(),
            song,
            index,
            sample_rate,
            k,
            Reseed::All,
        );
        self.table_arrived = false;
        let bpm = f64::from(tempo.base_at(boundary_beat)).max(1.0);
        self.first_tick = k;
        self.clear_rows();
        self.next_mark = PhaseMark {
            beat: boundary_beat,
            secs: k as f64 * dt,
            bpm,
        };
    }

    /// この buffer が踏む刻みを全部評価し、値面と区間割りを作る。`rows` はこの buffer の行の供給元。
    ///
    /// RT 安全: 事前確保済みの器への書き込みのみ。
    #[allow(clippy::too_many_arguments)]
    pub fn run_buffer(
        &mut self,
        song: &Song,
        // `song` と同じ snapshot の索引 (刻みごとに lane / routing を探さない)。
        index: &SongIndex,
        rows: &RowSourceTable,
        start_sample: u64,
        frames: u32,
        sample_rate: u32,
        inputs: TickInputs<'_>,
    ) {
        let k0 = tick_of(start_sample);
        if self.first_tick == i64::MIN || k0 < self.first_tick {
            // 走行が途切れている (install 直後 / 巻き戻し)。次の評価から張り直す。
            self.first_tick = k0;
            self.clear_rows();
        } else {
            // 前 buffer から持ち越した、もう参照しない行を捨てる。
            let stale = usize::try_from(k0 - self.first_tick)
                .unwrap_or(0)
                .min(self.marks.len());
            if stale > 0 {
                self.plane.drop_leading_rows(stale);
                self.marks.drain(..stale);
                self.heads.drain(..(stale * self.n_slots()).min(self.heads.len()));
                self.drop_leading_eff(stale);
                self.first_tick += stale as i64;
            }
            if self.marks.is_empty() {
                self.first_tick = k0;
            }
        }

        // 表は曲の位置だけで決まる位相。それで鳴っていないソースは、続きのまま進む (次のシークから使う)。
        if std::mem::take(&mut self.table_arrived)
            && self.plan.needs_table()
        {
            self.detach_from_table(song, index, rows, inputs.recording_lanes);
            let next = self.first_tick + self.marks.len() as i64;
            common::mod_graph::locate(
                &self.plan,
                &mut self.rt,
                self.table.as_deref(),
                song,
                index,
                sample_rate,
                next,
                Reseed::Keep,
            );
        }

        let dt = dt_secs(sample_rate);
        let tempo = TempoSource::new(song, index.song_store(song));
        // buffer 末の frame が乗る刻み **+1** まで評価する。最後の区間も両端の値が
        // 揃うので、buffer の切り方に依らず同じ補間になる (末尾だけ保持に落ちると
        // live と書き出しで音が変わる)。
        let last = u64::from(frames.saturating_sub(1));
        let k_end = tick_of(start_sample + last) + 1;
        #[allow(clippy::cast_possible_truncation)]
        let rem = (start_sample % u64::from(MOD_TICK_FRAMES)) as u32;
        while self.first_tick + self.marks.len() as i64 <= k_end
            && self.marks.len() < MAX_TICKS_PER_BUFFER
        {
            let k = self.first_tick + self.marks.len() as i64;
            let beat = self.next_mark.beat;
            #[allow(clippy::cast_possible_truncation)]
            let before = self.marks.len().saturating_sub(1) as u32 * MOD_TICK_FRAMES;
            let lanes = LaneClock {
                song,
                index,
                rows,
                beat,
                prev_frame: before.saturating_sub(rem),
                // 張り直した直後の最初の刻みは、その刻み自身で引く。
                prev_beat: self.marks.last().map_or(beat, |m| m.beat),
                recording: inputs.recording_lanes,
            };
            self.eval_tick(tempo, lanes, inputs, k, dt);
        }

        self.plane.set_lead(MOD_TICK_FRAMES - rem);
        self.plane.set_first_sample(start_sample, self.wrapped);
        self.build_spans(frames, MOD_TICK_FRAMES - rem);
    }

    /// 速さや深さのレーンが、この buffer でアレンジの線のとおりに鳴っていない (セル・停止中の行・録音中のつまみ) ソースに印を付ける。
    fn detach_from_table(&mut self, song: &Song, index: &SongIndex, rows: &RowSourceTable, recording: Option<&RecordingLanes>) {
        let off = |l: &PlanLane| {
            let Some(at) = index.store_at(l.owner) else { return false };
            let Some(view) = index.store(song, at).enabled_lane(&l.target) else { return false };
            let row = rows.store_rows(at).lane(view.pos);
            [phase_at_frame(row, 0), row.tail] != [RowPhase::Arranger; 2]
                || recording.is_some_and(|lanes| is_recording(lanes, l.owner, &l.target))
        };
        let tempo = index.song_store(song).routings_for(&AutomationTarget::SongTempo);
        self.rt.detach(&self.plan, off, tempo.iter());
    }

    /// 1 刻み評価して行を積む。
    fn eval_tick(&mut self, tempo: TempoSource<'_>, lanes: LaneClock<'_>, inputs: TickInputs<'_>, k: i64, dt: f64) {
        // envelope follower の出力を先に書く (`tick` は引数で取らない —
        // plan の slot 順と `Song::mod_sources` の位置順の取り違えを防ぐため)。
        // 上限を超えるソースにも書く — 値面には載らないが、`tick` の入力辺として
        // 上限内のソースを変調しうるので評価自体は正しく回す必要がある。
        // **遅れは刻み固定** (`FOLLOWER_LAG_TICKS`)。同じ buffer の env は原理的に
        // 使えない (値面は音を描く前に作る) ので遡って読むが、遡る量を buffer 長では
        // なく刻み数で決めることで live (可変長) と書き出し (1024 固定) が一致する。
        let env_tick = k - crate::graph::follower::FOLLOWER_LAG_TICKS;
        for slot in 0..self.plan.nodes.len() {
            let Ok(s) = u16::try_from(slot) else { continue };
            self.rt.set_follower(s, inputs.follower_env(s, env_tick));
            // r.md #117: ノート起点の slot だけ最新ノートを写す (他は None のまま = 使われない)。
            let node = &self.plan.nodes[slot];
            // buffer の末尾の次の刻みまで評価するので、その刻みに間に合うか分からないノートは使えない。1 つ前の刻みまでの
            // ノートを使えば、いつも揃っていて、buffer の長さに依らない。
            if node.kind.is_per_note() {
                let anchor = inputs.latest_note(lanes.index.track_pos(node.owner_track_id), (k - 1) * i64::from(MOD_TICK_FRAMES));
                // 刻みの時刻は曲の位置なので、起点もその軸へ直す。
                let (beats, secs) = (self.wrapped.beats, self.wrapped.samples as f64 * dt / f64::from(MOD_TICK_FRAMES));
                self.rt.set_note_anchor(s, anchor.map(|a| NoteAnchor {
                    beat: a.beat - beats,
                    secs: a.secs - secs,
                    release_secs: a.release_secs.map(|x| x - secs),
                }));
            }
        }
        let mark = self.next_mark;
        common::mod_graph::tick(
            &self.plan,
            &mut self.rt,
            TickCtx {
                beat: mark.beat,
                secs: mark.secs,
                bpm: mark.bpm,
                dt_beats: dt * mark.bpm / 60.0,
                dt_secs: dt,
                tick_index: k,
            },
            |at, target| lanes.value(at, target),
        );
        self.row.clear();
        for slot in 0..self.n_slots() {
            self.row
                .push(self.rt.value(u16::try_from(slot).unwrap_or(u16::MAX)));
        }
        // r.md #89 Q9: 深さも刻みごとに動く (深さを動かしていなければ空 = ゼロコスト)。
        self.depth_row.clear();
        for (i, g) in self.plan.depth_groups.iter().enumerate() {
            self.depth_row.push(self.rt.depth_at(i).unwrap_or(g.base_depth));
        }
        self.plane.push_row(&self.row, &self.depth_row);
        self.plane.push_depth_bases(self.plan.depth_groups.iter().enumerate().map(|(i, g)| self.rt.depth_base_at(i).unwrap_or(g.base_depth)));
        self.plane.push_note_params(self.note_cols.iter().map(|&s| self.rt.note_params(s as usize)));
        for i in 0..self.follower_cols.len() {
            let s = self.follower_cols[i];
            #[allow(clippy::cast_possible_truncation)]
            self.follower_eff.push(FollowerEff {
                attack_ms: self.rt.effective(s, ModParam::FollowerAttack) as f32,
                release_ms: self.rt.effective(s, ModParam::FollowerRelease) as f32,
                gain: self.rt.effective(s, ModParam::FollowerGain) as f32,
                hp_hz: self.rt.effective(s, ModParam::FollowerHpHz) as f32,
                lp_hz: self.rt.effective(s, ModParam::FollowerLpHz) as f32,
            });
        }
        self.marks.push(mark);
        self.heads.extend_from_slice(self.rt.heads());
        self.next_mark = common::mod_graph::next_mark(tempo, &self.plan, &self.rt, mark, k, dt);
    }

    fn drop_leading_eff(&mut self, rows: usize) {
        let cols = self.follower_cols.len();
        if cols == 0 || rows == 0 {
            return;
        }
        let cut = (rows * cols).min(self.follower_eff.len());
        self.follower_eff.drain(..cut);
    }

    /// buffer を刻み境界で区間に割る (先頭は端数になりうる)。
    fn build_spans(&mut self, frames: u32, lead: u32) {
        self.spans.clear();
        let mut frame = 0u32;
        let mut row = 0usize;
        while frame < frames {
            let next = lead
                .saturating_add(row as u32 * MOD_TICK_FRAMES)
                .min(frames);
            self.spans.push(TickSpan {
                row,
                frame,
                frames: next - frame,
            });
            frame = next;
            row += 1;
        }
    }

    /// この buffer の刻みごとの値面 (描画経路へ渡す)。列は plan の slot なので、ソースの種類も一緒に引ける。
    #[must_use]
    pub fn plane(&self) -> ModTickPlaneRef<'_> {
        self.plane.as_ref().with_nodes(&self.plan.nodes)
    }

    /// 次の buffer で [`Self::locate`] を通させる (続きから進めてはいけないとき: 刻みの連番が跳んだ / 評価済みの刻みが
    /// 今の曲と合わない)。
    pub fn request_locate(&mut self) {
        self.first_tick = i64::MIN;
    }

    /// フォロワーを刻みごとに進めるための view。`col_of_slot` は engine が
    /// `Schedule::follower_keys` から解決した写像 (schedule slot → 列)。
    #[must_use]
    pub fn follower_drive<'a>(&'a self, col_of_slot: &'a [u16], first_sample: u64) -> FollowerDrive<'a> {
        FollowerDrive {
            spans: &self.spans,
            first_sample,
            col_of_slot,
            eff: &self.follower_eff,
            n_cols: self.follower_cols.len(),
        }
    }

    /// この buffer の値面を `dst` へ写す (RT 安全: 器は同じ plan の大きさ)。
    pub fn snapshot_into(&self, dst: &mut ModBlock) {
        dst.plane.copy_from(&self.plane);
        dst.eff.clear();
        dst.eff.extend_from_slice(&self.follower_eff);
        dst.n_cols = self.follower_cols.len();
        dst.spans.clear();
        dst.spans.extend_from_slice(&self.spans);
        publish_plane(&self.plane, &self.plan, self.rt.phases(), &mut dst.shown);
    }

    /// GUI / sidecar へ出す 1 点の面 (buffer 頭の値)。
    pub fn publish_plane(&mut self) -> &ModPlane {
        publish_plane(&self.plane, &self.plan, self.rt.phases(), &mut self.publish);
        &self.publish
    }
}

/// フォロワーを**刻みごとに**進めるための `Copy` な view (schedule 走査へ渡す)。
///
/// `NodeOp::EnvelopeFollow` は buffer 全体を 1 回で舐めていたが、係数が変調される
/// ようになると刻みごとに引き直す必要がある。schedule 側は `Schedule` の slot 番号
/// しか持たないので、plan の slot への写像 (`col_of_slot`) をここで解決済みにして渡す。
#[derive(Debug, Clone, Copy, Default)]
pub struct FollowerDrive<'a> {
    /// buffer の区間割り。空なら「刻みに割らない」= 従来どおり 1 回で舐める。
    pub spans: &'a [TickSpan],
    /// この buffer の先頭の **絶対 song サンプル位置**。フォロワーが刻み境界の
    /// envelope を記録するのに要る (境界は絶対位置で決まる = buffer 非依存)。
    pub first_sample: u64,
    /// `Schedule` の follower slot → [`Self::eff`] の列。`u16::MAX` = 係数が
    /// 変調されていない (compile 時の値のまま)。
    pub col_of_slot: &'a [u16],
    /// 行 = 刻み、列 = [`Self::n_cols`]。
    pub eff: &'a [FollowerEff],
    pub n_cols: usize,
}

impl FollowerDrive<'_> {
    /// schedule slot `slot` の刻み `row` における実効係数。
    #[must_use]
    #[inline]
    pub fn eff_for(&self, slot: u32, row: usize) -> Option<FollowerEff> {
        let col = *self.col_of_slot.get(slot as usize)?;
        if col == u16::MAX {
            return None;
        }
        self.eff.get(row * self.n_cols + usize::from(col)).copied()
    }
}

/// 絶対サンプル位置が乗る刻み番号。
#[must_use]
#[inline]
pub fn tick_of(sample: u64) -> i64 {
    i64::try_from(sample / u64::from(MOD_TICK_FRAMES)).unwrap_or(i64::MAX)
}

/// 1 刻みの秒数。
#[must_use]
#[inline]
pub fn dt_secs(sample_rate: u32) -> f64 {
    f64::from(MOD_TICK_FRAMES) / f64::from(sample_rate.max(1))
}

/// 刻みが読む、描画側の状態 (live と書き出しで同じ引き方をする)。
#[derive(Clone, Copy, Default)]
pub struct TickInputs<'a> {
    /// envelope follower の刻みごとの値 (`Schedule::follower_hists`)。
    pub follower_hists: &'a [FollowerHist],
    /// plan slot → [`Self::follower_hists`] の添字 ([`FollowerMaps::env_of_slot`])。
    pub env_of_slot: &'a [u16],
    /// トラックの並びの描画の状態。
    pub scratch: &'a [TrackScratch],
    /// `scratch` にノートを先に集めてあるブロック ([`TrackScratch::collected`]) の番号と時計。
    pub collected: Option<(u64, NoteClock)>,
    /// 録音中のレーン (書き出しでは空)。
    pub recording_lanes: Option<&'a RecordingLanes>,
}

impl TickInputs<'_> {
    /// envelope follower の、刻み `tick` の値。`tick` には `ModRuntime::set_follower` でしか渡らない (plan の slot 順と
    /// `Song::mod_sources` の位置順の取り違えを型で防ぐ設計) ので、plan の slot で引く。
    fn follower_env(self, slot: u16, tick: i64) -> f32 {
        let at = self.env_of_slot.get(usize::from(slot)).filter(|&&i| i != u16::MAX);
        at.and_then(|&i| self.follower_hists.get(usize::from(i))).map_or(0.0, |f| f.env_at_tick(tick))
    }

    /// r.md #117: `Note` 起点のソースの最新ノート = 帰属トラック (`owner` 番目) の device chain 入力で、`before` サンプル目より前に
    /// 最後に鳴った note-on (無ければ `None` = 開始値)。
    fn latest_note(self, owner: Option<usize>, before: i64) -> Option<NoteAnchor> {
        let s = self.scratch.get(owner?)?;
        let mut latest = s.state.latest;
        if let Some((_, clock)) = self.collected.filter(|&(number, _)| s.collected.is_some_and(|c| c.number == number)) {
            let first = i64::try_from(clock.first_sample).unwrap_or(i64::MAX);
            for ev in s.midi_bus_a.iter().take_while(|ev| first.saturating_add(i64::from(ev.time)) < before) {
                latest.hear(ev, &clock);
            }
        }
        latest.anchor
    }
}

/// 1 刻みで automation lane を引く位置。
#[derive(Clone, Copy)]
struct LaneClock<'a> {
    song: &'a Song,
    index: &'a SongIndex,
    rows: &'a RowSourceTable,
    /// この刻みの拍 (アレンジの行)。
    beat: f64,
    /// 1 つ前の刻みの buffer 内 frame と拍 (ランチャーの行)。
    prev_frame: u32,
    prev_beat: f64,
    recording: Option<&'a RecordingLanes>,
}

impl LaneClock<'_> {
    /// `owner` (トラックの id か `MASTER_TRACK_ID`) の `target` のレーンの、この刻みの値。有効なレーンが無いか、録音中なら `None` (= つまみの値で鳴らす。
    /// 録っている線は、いま動かしている値より後ろにしか無い)。
    ///
    /// **ランチャーの行は 1 刻み前の位置で引く。** 刻みは buffer の末尾の先まで評価するが、そこで別のセルへ替わるかは次の
    /// buffer にならないと決まらない。この刻みの位置で引くと、替わり目が buffer の切れ目に重なったかどうかで値が変わり、
    /// 積分した位相が live と書き出しでずれたまま残る。1 つ前の刻みはどう切っても今の buffer の中にある。
    fn value(self, owner: u32, target: &AutomationTarget) -> Option<f64> {
        let at = self.index.store_at(owner)?;
        let view = self.index.store(self.song, at).enabled_lane(target)?;
        if self.recording.is_some_and(|lanes| is_recording(lanes, owner, target)) {
            return None;
        }
        let phase = phase_at_frame(self.rows.store_rows(at).lane(view.pos), self.prev_frame);
        let beat = match phase {
            RowPhase::Arranger | RowPhase::Silent | RowPhase::Recording { .. } => self.beat,
            // 張り直した直後の刻みの境界は、撃った拍より手前にありうる。
            RowPhase::Cell { launch_beat, .. } => self.prev_beat.max(launch_beat),
        };
        Some(lane_value(view, &self.song.clip_contents, phase, beat))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::{curve_clip, lfo};
    use crate::launcher::LauncherRuntime;
    use crate::launcher::runtime::BufferSpan;
    use common::model::{
        AutomationLane, FollowAction, FollowActionKind, LaunchQuantize, LaunchSettings, ModRouting, Polarity, RowPlayback,
        SessionAutomationClip, Track,
    };

    const SR: u32 = 48_000;

    fn plan_of(song: &Song, generation: u64) -> Arc<ModPlan> {
        Arc::new(common::mod_graph::build_plan(song, generation, |beat| beat * 60.0 / f64::from(song.bpm)))
    }

    /// `song` の頭に着地した走行体 (位相表つき)。
    fn runner(song: &Song, index: &SongIndex) -> ModTickRunner {
        let plan = plan_of(song, 1);
        let table = Arc::new(common::mod_graph::ModPhaseTable::build(&plan, &common::mod_graph::PhaseInputs::of(&plan, song, SR), 4.0));
        let mut r = ModTickRunner::new();
        r.install(ModPlanDelivery::new(plan), 0);
        r.set_table(Some(table));
        r.locate(song, index, 0, 0.0, SR);
        r
    }

    /// engine / 書き出しと同じ順番で `chunks` の buffer を `at` から回し、ソース 1 の値を frame ごとに並べる。
    fn play(r: &mut ModTickRunner, song: &Song, index: &SongIndex, mut at: u64, chunks: &[u32]) -> Vec<f32> {
        let mut launcher = LauncherRuntime::for_song(song);
        let mut out = Vec::new();
        for &n in chunks {
            let head = r.mark_at(at, SR).expect("続きの位置");
            #[allow(clippy::cast_possible_truncation)]
            let span = BufferSpan::new(head.beat, head.bpm as f32, SR, n);
            let rows = launcher.update(song, index, span, LaunchQuantize::Off, true);
            r.run_buffer(song, index, rows, at, n, SR, TickInputs::default());
            out.extend((0..n).map(|f| r.plane().scalar_at_frame(1, f)));
            at += u64::from(n);
        }
        out
    }

    /// 曲の頭から `chunks` の buffer を回す。
    fn walk(song: &Song, chunks: &[u32]) -> Vec<f32> {
        let index = SongIndex::build(song);
        play(&mut runner(song, &index), song, &index, 0, chunks)
    }

    /// 録音中のレーンの線は外れ、つまみの値で鳴る。録り終えたら線へ戻る (どちらも計画の差し替えを待たない)。
    #[test]
    fn 録音中のレーンはつまみの値で鳴る() {
        use common::model::{AdsrConfig, FollowerConfig, ModRate, ModRateMode, ModSource, ModSourceKind};
        let source = |kind| ModSource { kind, ..lfo(1, 1, 2.0) };
        let mut by_note = lfo(1, 1, 2.0);
        if let ModSourceKind::Lfo(c) = &mut by_note.kind {
            c.rate = ModRate { mode: ModRateMode::Sync, numerator: 1, denominator: 4, ..c.rate };
        }
        let follower = ModSourceKind::EnvelopeFollower { tap: None, follower: FollowerConfig { attack_ms: 20.0, ..FollowerConfig::default() } };
        let adsr = ModSourceKind::Adsr(AdsrConfig { attack_ms: 20.0, ..AdsrConfig::default() });
        // (ソース, つまみ, レーンの値)。
        let cases = [
            (lfo(1, 1, 2.0), ModParam::Rate, 5.0),
            (by_note, ModParam::RateDiv, 0.0),
            (lfo(1, 1, 2.0), ModParam::LfoPhase, 0.25),
            (source(adsr), ModParam::AdsrAttack, 400.0),
            (source(follower), ModParam::FollowerAttack, 400.0),
        ];
        for (src, param, line) in cases {
            let bare = Song { tracks: vec![Track { id: 7, ..Track::default() }], mod_sources: vec![ModSource { owner_track_id: 7, ..src }], ..Song::default() };
            let mut song = bare.clone();
            let clip = curve_clip(&mut song, 1, 16.0, &[(0.0, line), (16.0, line)]);
            let target = AutomationTarget::ModSourceParam { source_id: 1, param };
            song.push_lane(7, AutomationLane { clips: vec![clip], ..AutomationLane::new(target.clone(), line) });
            let after = |song: &Song, phases: &[bool]| {
                let index = SongIndex::build(song);
                let (mut r, mut launcher) = (runner(song, &index), LauncherRuntime::for_song(song));
                let lanes = RecordingLanes::from([(7, target.clone())]);
                for (k, &on) in (0u64..).zip(phases) {
                    let span = BufferSpan::new(k as f64 * 0.04, 120.0, SR, 960);
                    let rows = launcher.update(song, &index, span, LaunchQuantize::Off, true);
                    let inputs = TickInputs { recording_lanes: on.then_some(&lanes), ..TickInputs::default() };
                    r.run_buffer(song, &index, rows, k * 960, 960, SR, inputs);
                }
                r.rt.effective(0, param)
            };
            let (knob, drawn) = (after(&bare, &[false]), after(&song, &[false]));
            assert!((knob - drawn).abs() > 0.1, "前提 {param:?}: {knob} {drawn}");
            assert_eq!(after(&song, &[false, true]), knob, "{param:?}: 録音中");
            assert_eq!(after(&song, &[true, false]), drawn, "{param:?}: 録り終えた");
        }
    }

    /// 変調の深さのレーンも、録音中はつまみの深さで掛かる。
    #[test]
    fn 録音中の深さのレーンはつまみの深さで掛かる() {
        let routing = common::model::ModRouting { id: 5, target: AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume), source_id: 1, depth: 0.7, polarity: common::model::Polarity::Unipolar, enabled: true };
        let mut song = Song {
            tracks: vec![Track { id: 7, mod_routings: vec![routing], ..Track::default() }],
            mod_sources: vec![common::model::ModSource { owner_track_id: 7, ..lfo(1, 1, 2.0) }],
            ..Song::default()
        };
        let clip = curve_clip(&mut song, 1, 16.0, &[(0.0, 0.1), (16.0, 0.1)]);
        let target = AutomationTarget::ModRoutingDepth { routing_id: 5 };
        song.push_lane(7, AutomationLane { clips: vec![clip], ..AutomationLane::new(target.clone(), 0.1) });
        let index = SongIndex::build(&song);
        let (mut r, mut launcher) = (runner(&song, &index), LauncherRuntime::for_song(&song));
        let lanes = RecordingLanes::from([(7, target)]);
        for (k, on, want) in [(0u64, false, 0.1), (1, true, 0.7), (2, false, 0.1)] {
            let span = BufferSpan::new(k as f64 * 0.04, 120.0, SR, 960);
            let rows = launcher.update(&song, &index, span, LaunchQuantize::Off, true);
            let inputs = TickInputs { recording_lanes: on.then_some(&lanes), ..TickInputs::default() };
            r.run_buffer(&song, &index, rows, k * 960, 960, SR, inputs);
            assert_eq!(r.rt.depth_at(0), Some(want), "buffer {k}");
        }
    }

    /// 画面へ出す位相は、添えた刻みの頭のもの (画面はそこから続けて描く)。写しを後から出しても、進んだ先の位相は混ざらない。
    #[test]
    fn 画面へ出す位相はその刻みの音の位相() {
        let mut song = Song { tracks: vec![Track { id: 1, ..Track::default() }], mod_sources: vec![lfo(1, 1, 1.0)], ..Song::default() };
        let clip = curve_clip(&mut song, 1, 16.0, &[(0.0, 0.5), (16.0, 6.0)]);
        let target = AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate };
        song.push_lane(1, AutomationLane { clips: vec![clip], ..AutomationLane::new(target, 1.0) });
        let index = SongIndex::build(&song);
        let mut r = runner(&song, &index);
        play(&mut r, &song, &index, 0, &[480; 50]);
        let mut block = ModBlock::for_plan(&r.plan, (1, 0));
        r.snapshot_into(&mut block);
        let heard = play(&mut r, &song, &index, 24_000, &[480; 4]);
        let shown = block.shown();
        let at = usize::try_from(shown.phases().0 * i64::from(MOD_TICK_FRAMES) - 24_000).expect("続きの中");
        let phase = shown.phase(1).expect("位相").rem_euclid(1.0);
        assert!((phase - f64::from(heard[at])).abs() < 1e-6, "位相 {phase} 音 {}", heard[at]);
        assert_ne!(r.publish_plane().phases().0, shown.phases().0);
    }

    /// **live (可変 buffer 長) と書き出し (1024 固定) が同じ刻み列を踏む。**
    /// これが崩れると、同じ曲でも変調の段差の位置が再生と書き出しで違う
    /// (= 聴いた通りに書き出されない)。境界は buffer ではなく曲頭からの
    /// 絶対サンプル位置で決まる、というのがその担保。
    #[test]
    fn 刻み番号は_buffer_の切り方に依存しない() {
        // 刻み番号は **絶対サンプル位置**だけで決まる = buffer の切れ目に依存しない。
        // 「同じ写像を 2 通りに並べ替えて比べる」形だと `tick_of` が何であっても
        // 通ってしまうので、境界そのものを固定する。
        assert_eq!(MOD_TICK_FRAMES, 64, "刻み幅が変わったら下の期待値も変える");
        for (sample, want) in [(0u64, 0i64), (63, 0), (64, 1), (479, 7), (480, 7), (1023, 15)] {
            assert_eq!(tick_of(sample), want, "sample={sample}");
        }
        // buffer 480 で切っても 1024 で切っても、同じ絶対位置は同じ刻みに落ちる。
        assert_eq!(tick_of(480), tick_of(480), "境界は buffer 長に依存しない");
        assert_eq!(tick_of(1024), 16);
    }

    /// 変調の rate を変調した (= 積分 tier の) 曲で、**buffer の切り方を変えても
    /// 同じ song 位置で同じ値になる**。
    ///
    /// 設計正本 §8-6 の「3 経路が同じ値を返す」の engine 側。live は device の
    /// 実測 buffer 長 (可変)、書き出しは 1024 固定なので、刻みが buffer 相対だと
    /// ここが必ずずれる — 「聴いた通りに書き出される」の担保はこの 1 本。
    #[test]
    fn buffer_の切り方を変えても同じ位置で同じ値になる() {
        // 2 が 1 の「速さ」を変調する = 1 は積分 tier (閉形式では解けない)。
        let song = Song {
            tracks: vec![Track {
                id: 1,
                mod_routings: vec![ModRouting {
                    id: 1,
                    source_id: 2,
                    target: AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate },
                    depth: 0.3,
                    polarity: Polarity::Bipolar,
                    enabled: true,
                }],
                ..Default::default()
            }],
            mod_sources: vec![lfo(1, 1, 2.0), lfo(2, 1, 0.25)],
            ..Default::default()
        };

        // 書き出し (1024 固定) と live (可変長) が同じ区間を描く。
        let export = walk(&song, &[1024, 1024, 1024]);
        let live = walk(&song, &[480, 544, 512, 1024, 512]);
        assert_same(&export, &live);
        // plan を差し替えても、拍は続きから。次の buffer の頭が同じ拍でないと、再生中に編集するたびに拍軸が 1 buffer ずつ
        // 遅れる (音が遅れる退行の回帰)。
        {
            let index = SongIndex::build(&song);
            let mut r = runner(&song, &index);
            r.run_buffer(&song, &index, &RowSourceTable::default(), 0, 480, SR, TickInputs::default());
            let end = r.mark_at(480, SR).expect("buffer 末は評価済み").beat;
            assert!((end - 480.0 / f64::from(SR) * 2.0).abs() < 1e-9, "120 BPM の 480 サンプル: {end}");
            r.install(ModPlanDelivery::new(Arc::clone(&r.plan)), 480);
            let head = r.mark_at(480, SR).expect("続きの刻み").beat;
            assert!((head - end).abs() < 1e-9, "{head} vs {end}");
            r.request_locate();
            r.install(ModPlanDelivery::new(Arc::clone(&r.plan)), 480);
            assert_eq!(r.mark_at(480, SR), None, "張り直しを待っている間は続けない");
        }
        // 全部 0 の自明一致ではない (LFO が実際に動いている)。
        let lo = export.iter().fold(f32::MAX, |a, v| a.min(*v));
        let hi = export.iter().fold(f32::MIN, |a, v| a.max(*v));
        assert!(hi - lo > 1e-3, "LFO が動いていない: lo={lo} hi={hi}");
        // **rate が変調されている**ことの確認 — 未変調なら 2Hz なので 3072 サンプル
        // (64ms) で 0.128 まで進むはず。変調で実効 Hz が下がっているので届かない。
        assert!(hi < 0.1, "rate 変調が効いていない (未変調の閉形式のまま): hi={hi}");
    }

    /// シークした後の位相は、曲の頭から通しで再生したときと同じ。速さと深さのカーブがある所へ跳んでも、直前に居た所の値を
    /// 引きずらない。
    #[test]
    fn シークしても通しの再生と同じ位相になる() {
        let mut song = Song {
            tracks: vec![Track {
                id: 1,
                mod_routings: vec![ModRouting {
                    id: 1,
                    source_id: 2,
                    target: AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate },
                    depth: 0.0,
                    polarity: Polarity::Bipolar,
                    enabled: true,
                }],
                ..Default::default()
            }],
            mod_sources: vec![lfo(1, 1, 2.0), lfo(2, 1, 0.7)],
            ..Default::default()
        };
        // 起点は曲頭ではなく拍で決まる。
        let common::model::ModSourceKind::Lfo(c) = &mut song.mod_sources[0].kind else { panic!("LFO") };
        c.retrigger = common::model::RetriggerMode::FromBeat { anchor_beat: 4.3 };
        // 4 秒かけて、速さが 1 → 9 Hz、速さに掛けた変調の深さが 0.2 → 0 へ動く。
        for (target, from, to) in [
            (AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate }, 1.0, 9.0),
            (AutomationTarget::ModRoutingDepth { routing_id: 1 }, 0.2, 0.0),
        ] {
            let mut lane = AutomationLane::new(target, 0.0);
            lane.clips.push(curve_clip(&mut song, 1, 8.0, &[(0.0, from), (8.0, to)]));
            song.push_lane(1, lane);
        }
        let index = SongIndex::build(&song);
        let whole = walk(&song, &[1024; 180]);
        // 曲頭の位相は、速さが動かない (位相表に載らない) ときと同じ。
        let mut still = song.clone();
        still.tracks[0].mod_routings.clear();
        still.tracks[0].automation_lanes.clear();
        let off = (whole[0] - walk(&still, &[64])[0]).abs();
        assert!(off < 1e-4, "曲頭: 速さが動かないときとの差 {off}");
        let mut r = runner(&song, &index);
        for at in [150_000_u32, 70_001, 20_000, 120_064] {
            r.locate(&song, &index, u64::from(at), f64::from(at) / f64::from(SR) * 2.0, SR);
            let got = play(&mut r, &song, &index, u64::from(at), &[700, 1024]);
            let want = &whole[at as usize..][..got.len()];
            let off = got.iter().zip(want).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(off < 1e-4, "{at} サンプル目へのシーク: 通しの再生との差 {off}");
        }
    }

    /// LFO 1 はノート起点の LFO 4 が動かすので音に依る。LFO 2 は LFO 3 が動かすので位相表に載る。
    fn note_driven_song() -> Song {
        let rate_of = |id, source_id, target_id| ModRouting {
            id,
            source_id,
            target: AutomationTarget::ModSourceParam { source_id: target_id, param: ModParam::Rate },
            depth: 0.1,
            polarity: Polarity::Bipolar,
            enabled: true,
        };
        let mut note = lfo(4, 1, 2.0);
        retrigger(&mut note, common::model::RetriggerMode::Note);
        Song {
            tracks: vec![Track { id: 1, mod_routings: vec![rate_of(1, 4, 1), rate_of(2, 3, 2)], ..Default::default() }],
            mod_sources: vec![lfo(1, 1, 2.0), lfo(2, 1, 1.0), lfo(3, 1, 0.7), note],
            ..Default::default()
        }
    }

    fn retrigger(source: &mut common::model::ModSource, mode: common::model::RetriggerMode) {
        let common::model::ModSourceKind::Lfo(c) = &mut source.kind else { panic!("LFO") };
        c.retrigger = mode;
    }

    /// `at` から `frames` ずつ、続きの刻みを評価しながら `ids` のソースの値を並べる。`before` は各 buffer の前に呼ぶ。
    fn run_on(
        r: &mut ModTickRunner,
        song: &Song,
        blocks: std::ops::Range<u64>,
        frames: u32,
        mut before: impl FnMut(&mut ModTickRunner, u64),
    ) -> Vec<f32> {
        let index = SongIndex::build(song);
        let mut out = Vec::new();
        for at in blocks.map(|b| b * u64::from(frames)) {
            before(r, at);
            if r.mark_at(at, SR).is_none() {
                r.locate(song, &index, at, at as f64 / f64::from(SR) * 2.0, SR);
            }
            r.run_buffer(song, &index, &RowSourceTable::default(), at, frames, SR, TickInputs::default());
            out.extend([1, 2].iter().flat_map(|&id| (0..frames).map(move |f| (id, f))).map(|(id, f)| r.plane().scalar_at_frame(id, f)));
        }
        out
    }

    /// 再生中に位相表だけが届いても、音に依る LFO は跳ばず、続きから進む。
    #[test]
    fn 位相表が届いても音に依るlfoは跳ばない() {
        let song = note_driven_song();
        let index = SongIndex::build(&song);
        let want = walk(&song, &[700; 80]);
        let mut r = runner(&song, &index);
        assert!(r.plan.needs_table(), "前提: 位相表に載る LFO もある");
        let mut got = play(&mut r, &song, &index, 0, &[700; 50]);
        let table = r.table.clone();
        r.set_table(table);
        got.extend(play(&mut r, &song, &index, 35_000, &[700; 30]));
        assert_same(&want, &got);
    }

    /// 再生中に無関係のモジュレーターを足しても (評価順の番号がずれる)、ほかの LFO は続きから進む。何度差し替えても進み過ぎない。
    #[test]
    fn 計画を差し替えてもほかのlfoは跳ばない() {
        let song = note_driven_song();
        let index = SongIndex::build(&song);
        let mut added = song.clone();
        added.mod_sources.insert(0, lfo(5, 1, 3.0));
        let plans = [plan_of(&song, 3), plan_of(&added, 2)];
        assert_ne!(plans[0].slot_of(1), plans[1].slot_of(1), "前提: 番号がずれる");
        for frames in [700, 960] {
            let want = run_on(&mut runner(&song, &index), &song, 0..80, frames, |_, _| {});
            // 1 回だけ (足した)、毎 buffer (足す・外すの繰り返し)。表は前の計画のまま。
            for swaps in [40..41, 40..80] {
                let mut r = runner(&song, &index);
                let got = run_on(&mut r, &added, 0..80, frames, |r, at| {
                    let block = at / u64::from(frames);
                    if swaps.contains(&block) {
                        let plan = Arc::clone(&plans[(block as usize + 1) % 2]);
                        r.install(ModPlanDelivery::new(plan), at);
                    }
                });
                assert_same(&want, &got);
            }
        }
    }

    /// 起点か拍の長さを変えたソースは、引き継がずに張り直したのと同じ所から始まる。Hz だけを変えたなら、続きから進む。
    #[test]
    fn 起点か拍の長さを変えたlfoだけが張り直される() {
        use common::model::{ModRate, ModRateMode, RetriggerMode};
        let song = note_driven_song();
        let rate = |song: &mut Song, rate: ModRate| {
            let common::model::ModSourceKind::Lfo(c) = &mut song.mod_sources[0].kind else { panic!("LFO") };
            c.rate = rate;
        };
        // 戻り値 = (差し替える前の最後の値, 差し替えた後の 1 buffer)。
        let run = |to: &Song, swap: bool| {
            let mut r = runner(&song, &SongIndex::build(&song));
            let last = run_on(&mut r, &song, 0..40, 960, |_, _| {})[79 * 960 - 1];
            r.install(ModPlanDelivery::new(plan_of(to, 2)), 38_400);
            if !swap {
                r.request_locate();
            }
            (last, run_on(&mut r, to, 40..41, 960, |_, _| {})[..960].to_vec())
        };
        let (mut moved, mut half, mut fast) = (song.clone(), song.clone(), song.clone());
        retrigger(&mut moved.mod_sources[0], RetriggerMode::FromBeat { anchor_beat: 0.3 });
        rate(&mut half, ModRate { mode: ModRateMode::Sync, numerator: 1, denominator: 2, hz: 2.0 });
        rate(&mut fast, ModRate { mode: ModRateMode::Free, numerator: 1, denominator: 4, hz: 5.0 });
        for to in [&moved, &half] {
            assert_same(&run(to, false).1, &run(to, true).1);
        }
        let ((last, next), (_, seeded)) = (run(&fast, true), run(&fast, false));
        assert!((next[0] - last).abs() < 1e-2, "続き: {last} → {}", next[0]);
        assert!((seeded[0] - last).abs() > 0.1, "前提: 張り直すと跳ぶ ({last} → {})", seeded[0]);
    }

    /// 前の計画の位相表が残っていても、位相表に載る LFO が無い計画のシークには使わない。
    #[test]
    fn 載る物の無い計画は古い位相表を使わない() {
        let mut song = Song {
            tracks: vec![Track {
                id: 1,
                mod_routings: vec![ModRouting {
                    id: 1,
                    source_id: 2,
                    target: AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate },
                    depth: 0.1,
                    polarity: Polarity::Bipolar,
                    enabled: true,
                }],
                ..Default::default()
            }],
            mod_sources: vec![lfo(1, 1, 2.0), lfo(2, 1, 0.7)],
            ..Default::default()
        };
        let old = runner(&song, &SongIndex::build(&song)).table;
        for source in &mut song.mod_sources {
            let common::model::ModSourceKind::Lfo(c) = &mut source.kind else { panic!("LFO") };
            c.rate.mode = common::model::ModRateMode::Sync;
        }
        let common::model::ModSourceKind::Lfo(c) = &mut song.mod_sources[1].kind else { panic!("LFO") };
        c.retrigger = common::model::RetriggerMode::Note;
        song.bpm = 60.0;
        let index = SongIndex::build(&song);
        let seek = |table: Option<Arc<ModPhaseTable>>| {
            let mut r = ModTickRunner::new();
            r.install(ModPlanDelivery::new(plan_of(&song, 2)), 0);
            r.set_table(table);
            r.locate(&song, &index, 96_000, 2.0, SR);
            play(&mut r, &song, &index, 96_000, &[512])
        };
        assert_same(&seek(None), &seek(old));
        // 位相表に載る LFO が残る計画でも、別の計画の表は使わない。
        let mut song = note_driven_song();
        let old = runner(&song, &SongIndex::build(&song)).table;
        song.mod_sources.insert(0, lfo(5, 1, 3.0));
        let seek = |table: Option<Arc<ModPhaseTable>>| {
            let mut r = ModTickRunner::new();
            r.install(ModPlanDelivery::new(plan_of(&song, 2)), 0);
            r.set_table(table);
            run_on(&mut r, &song, 100..101, 960, |_, _| {})
        };
        assert_same(&seek(None), &seek(old));
    }

    /// 速さの欄を持つ 4 種類。どれも 1/4 (Hz は 2)、曲頭から。
    fn rated_kinds() -> [common::model::ModSourceKind; 4] {
        use common::model::{LfoConfig, LfoShape, ModSourceKind as K, MsegConfig, RandomConfig, StepsConfig};
        [
            K::Lfo(LfoConfig { shape: LfoShape::SawUp, ..LfoConfig::default() }),
            K::Random(RandomConfig { smooth: 1.0, ..RandomConfig::default() }),
            K::Mseg(MsegConfig::default()),
            K::Steps(StepsConfig { slew: 0.5, ..StepsConfig::default() }),
        ]
    }

    /// `kind` のソース 1 つと、音符の長さの段のレーン: 4 拍ごとに 1/4 → 1/16 → 1/2 → 1/8T へ替わる。
    fn division_song(kind: &common::model::ModSourceKind) -> Song {
        let mut source = lfo(1, 1, 2.0);
        source.kind = kind.clone();
        let mut song = Song {
            tracks: vec![Track { id: 1, ..Default::default() }],
            mod_sources: vec![source],
            ..Default::default()
        };
        let mut lane = AutomationLane::new(AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::RateDiv }, 0.0);
        let steps = [(0.0, 4.0), (3.999_999, 4.0), (4.0, 0.0), (7.999_999, 0.0), (8.0, 5.0), (11.999_999, 5.0), (12.0, 1.0)];
        lane.clips.push(curve_clip(&mut song, 1, 16.0, &steps));
        song.push_lane(1, lane);
        song
    }

    /// 音符の長さの段のレーンは、速さの欄を持つどの種類でも、**つまみをその段にしたのと同じ値**を出す (拍に揃う)。buffer の
    /// 切り方にも、途中から鳴らしたかにも依らない。
    #[test]
    fn 音符の長さの段のレーンはつまみをその段にしたのと同じ() {
        const BEAT: usize = SR as usize / 2;
        for kind in rated_kinds() {
            let song = division_song(&kind);
            let index = SongIndex::build(&song);
            let whole = walk(&song, &[1024; 375]);
            assert_same(&whole, &walk(&song, &[480; 800]));
            for (from_beat, division) in [(0, 4.0), (4, 0.0), (8, 5.0), (12, 1.0)] {
                let mut fixed = song.clone();
                fixed.tracks[0].automation_lanes.clear();
                let rate = fixed.mod_sources[0].kind.rate_mut().expect("速さの欄");
                *rate = rate.with_division(division);
                // 替わり目の刻みの補間を避けて、段の中だけを比べる。
                let span = from_beat * BEAT + 128..(from_beat + 4) * BEAT - 128;
                let want = walk(&fixed, &[1024; 375]);
                let off = whole[span.clone()].iter().zip(&want[span]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(off < 1e-5, "{} {from_beat} 拍から: つまみとの差 {off}", kind.short_label());
            }
            let mut r = runner(&song, &index);
            for at in [100_000_u32, 250_001] {
                r.locate(&song, &index, u64::from(at), f64::from(at) / BEAT as f64, SR);
                let got = play(&mut r, &song, &index, u64::from(at), &[700, 1024]);
                let off = got.iter().zip(&whole[at as usize..]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(off < 1e-4, "{} {at} から: 通しとの差 {off}", kind.short_label());
            }
        }
    }

    /// 速さに変調が掛かっていても、段のレーンは効く (その段の速さから外れる)。曲の途中から鳴らしても、頭からと同じ。
    #[test]
    fn 変調が掛かっていても音符の長さの段が効く() {
        for kind in rated_kinds() {
            let mut song = division_song(&kind);
            song.mod_sources.push(lfo(2, 1, 0.7));
            song.tracks[0].mod_routings = vec![ModRouting {
                id: 1,
                source_id: 2,
                target: AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate },
                depth: 0.05,
                polarity: Polarity::Bipolar,
                enabled: true,
            }];
            let index = SongIndex::build(&song);
            let whole = walk(&song, &[1024; 375]);
            assert_same(&whole, &walk(&song, &[480; 800]));
            let mut still = song.clone();
            still.tracks[0].automation_lanes.clear();
            let effect = whole.iter().zip(walk(&still, &[1024; 375])).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(effect > 0.2, "{}: 段が効いていない ({effect})", kind.short_label());
            let mut r = runner(&song, &index);
            r.locate(&song, &index, 150_001, 150_001.0 / 24_000.0, SR);
            let got = play(&mut r, &song, &index, 150_001, &[700, 1024]);
            let off = got.iter().zip(&whole[150_001..]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(off < 1e-4, "{}: 通しとの差 {off}", kind.short_label());
        }
    }

    /// 速さのレーンは、いまの選び方 (音符 / Hz) の住所だけが効く。
    #[test]
    fn 選ばれていない方の速さのレーンは効かない() {
        use common::model::ModRateMode;
        for (mode, unused, value) in [(ModRateMode::Sync, ModParam::Rate, 9.0), (ModRateMode::Free, ModParam::RateDiv, 0.0)] {
            let mut song = division_song(&rated_kinds()[0]);
            song.mod_sources[0].kind.rate_mut().expect("LFO").mode = mode;
            song.tracks[0].automation_lanes.clear();
            let want = walk(&song, &[1024; 40]);
            song.push_lane(1, AutomationLane::new(AutomationTarget::ModSourceParam { source_id: 1, param: unused }, value));
            assert_same(&want, &walk(&song, &[1024; 40]));
        }
    }

    fn assert_same(want: &[f32], got: &[f32]) {
        assert_eq!(want.len(), got.len());
        let at = want.iter().zip(got).position(|(a, b)| a != b);
        assert_eq!(at.map(|i| (i, want[i], got[i])), None, "(sample, 1024 固定, 切り方を変えた方)");
    }

    /// セルが次のセルへ替わる所が buffer のどこに落ちても、変調は同じ値になる。刻みは buffer の末尾の先まで評価するので、
    /// その刻みの位置でセルを引くと、末尾のすぐ先で替わる切り方だけ 1 刻み遅れ、積分した位相がずれたまま残る。
    #[test]
    fn セルの替わり目が_buffer_のどこに落ちても同じ値になる() {
        let mut song = Song {
            tracks: vec![Track { id: 1, ..Default::default() }],
            mod_sources: vec![lfo(1, 1, 2.0)],
            ..Default::default()
        };
        // 1 Hz のセルを 1000 サンプル鳴らして、40 Hz のセルへ移る。
        let mut lane = AutomationLane::new(AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate }, 2.0);
        for (clip_id, hz, samples) in [(1, 1.0, 1000.0), (2, 40.0, 1_000_000.0)] {
            let scene_id = song.push_scene();
            let clip = curve_clip(&mut song, clip_id, samples / f64::from(SR) * 2.0, &[(0.0, hz)]);
            let follow = FollowAction { enabled: true, a: FollowActionKind::Next, ..FollowAction::default() };
            let launch = LaunchSettings { follow, ..LaunchSettings::default() };
            lane.put_session_clip(SessionAutomationClip { scene_id, clip, launch });
        }
        lane.launcher = RowPlayback::Launcher { clip_id: 1 };
        song.push_lane(1, lane);
        song.enforce_edit_invariants();

        let export = walk(&song, &[1024, 1024, 1024]);
        let hz = |from: usize, to: usize| (export[to] - export[from]) * SR as f32 / (to - from) as f32;
        assert!((hz(100, 900) - 1.0).abs() < 0.05, "1 つ目のセル: {} Hz", hz(100, 900));
        assert!((hz(1200, 2200) - 40.0).abs() < 0.5, "2 つ目のセル: {} Hz", hz(1200, 2200));
        for first in (900..=1024).step_by(4) {
            assert_same(&export, &walk(&song, &[first, 700, 700, 1672 - first]));
        }
    }

    /// セルが速さのレーンを鳴らしている間に位相表が届いても、その LFO はアレンジの線の位相へ跳ばない。レーンに関わらない
    /// LFO は表に合う。
    #[test]
    fn 位相表が届いてもセルで動くlfoだけは跳ばない() {
        for param in [ModParam::Rate, ModParam::RateDiv] {
            cell_driven_lfo_ignores_the_table(param);
        }
    }

    fn cell_driven_lfo_ignores_the_table(param: ModParam) {
        let mut song = note_driven_song();
        // LFO 1 はセルだけが (音符の長さの段なら、LFO 3 も)、LFO 2 は LFO 3 だけが動かす。
        song.tracks[0].mod_routings.retain(|r| r.source_id == 3);
        if param == ModParam::RateDiv {
            song.mod_sources[0].kind.rate_mut().expect("LFO").mode = common::model::ModRateMode::Sync;
            let mut by_lfo = song.tracks[0].mod_routings[0].clone();
            (by_lfo.id, by_lfo.target) = (9, AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate });
            song.tracks[0].mod_routings.push(by_lfo);
        }
        let mut lane = AutomationLane::new(AutomationTarget::ModSourceParam { source_id: 1, param }, 2.0);
        let scene_id = song.push_scene();
        let clip = curve_clip(&mut song, 1, 4.0, &[(0.0, 5.0)]);
        lane.put_session_clip(SessionAutomationClip { scene_id, clip, launch: LaunchSettings::default() });
        lane.launcher = RowPlayback::Launcher { clip_id: 1 };
        song.push_lane(1, lane);
        song.enforce_edit_invariants();
        let index = SongIndex::build(&song);
        // 表が `arrives` で届く (無ければ初めからある) ときの、LFO 1 と 2 の値。
        let run = |arrives: Option<u64>| {
            let (mut r, mut launcher) = (runner(&song, &index), LauncherRuntime::for_song(&song));
            assert!(r.plan.needs_table(), "前提: 位相表に載る");
            let mut table = r.table.clone();
            if arrives.is_some() {
                r.set_table(None);
            }
            r.locate(&song, &index, 70_000, 70_000.0 / f64::from(SR) * 2.0, SR);
            let mut out = [const { Vec::new() }; 2];
            for at in (100..130_u64).map(|b| b * 700) {
                if arrives == Some(at) {
                    r.set_table(table.take());
                }
                let head = r.mark_at(at, SR).expect("続きの位置");
                #[allow(clippy::cast_possible_truncation)]
                let span = BufferSpan::new(head.beat, head.bpm as f32, SR, 700);
                let rows = launcher.update(&song, &index, span, LaunchQuantize::Off, true);
                r.run_buffer(&song, &index, rows, at, 700, SR, TickInputs::default());
                for (out, id) in out.iter_mut().zip([1, 2]) {
                    out.extend((0..700).map(|f| r.plane().scalar_at_frame(id, f)));
                }
            }
            out
        };
        let ([_, tabled], [by_cell, seeded]) = (run(None), run(Some(u64::MAX)));
        let [kept, joined] = run(Some(80_500));
        assert_same(&by_cell, &kept);
        // 届いた buffer の頭の刻みは、もう前の buffer が評価してある。
        let after = 10_500 + 128..;
        assert_same(&tabled[after.clone()], &joined[after.clone()]);
        assert!(tabled[after.clone()].iter().zip(&seeded[after]).any(|(a, b)| (a - b).abs() > 0.05), "前提: 表が無いとずれる");
    }

    /// テンポがノートで動く曲でも、拍を読まない (Hz で走る) LFO どうしの変調は、位相表が届いたら表に合う。
    #[test]
    fn 位相表が届いたらテンポがノートで動いてもhzのlfoは表に合う() {
        let mut song = note_driven_song();
        // LFO 2 は LFO 3 だけが動かす。
        song.tracks[0].mod_routings.retain(|r| r.source_id == 3);
        for source in &mut song.mod_sources {
            if let Some(rate) = source.kind.rate_mut() {
                rate.mode = common::model::ModRateMode::Free;
            }
        }
        let target = AutomationTarget::SongTempo;
        song.song_mod_routings.push(ModRouting { id: 9, source_id: 4, target, depth: 0.1, polarity: Polarity::Bipolar, enabled: true });
        let index = SongIndex::build(&song);
        // 表が `arrives` で届く (無ければ初めからある) ときの、LFO 1 と 2 の値。
        let run = |arrives: Option<u64>| {
            let mut r = runner(&song, &index);
            assert!(r.plan.needs_table(), "前提: 位相表に載る");
            let table = r.table.clone();
            if arrives.is_some() {
                r.set_table(None);
            }
            run_on(&mut r, &song, 100..130, 700, |r, at| {
                if arrives == Some(at) {
                    r.set_table(table.clone());
                }
            })
        };
        let (tabled, seeded, joined) = (run(None), run(Some(u64::MAX)), run(Some(80_500)));
        // 届いた buffer の頭の刻みは、もう前の buffer が評価してある。
        let after = 16 * 1_400..;
        assert!(tabled[after.clone()].iter().zip(&seeded[after.clone()]).any(|(a, b)| (a - b).abs() > 0.05), "前提: 表が無いとずれる");
        assert_same(&tabled[after.clone()], &joined[after]);
    }

    /// 位相表が届いても、ノートで動く変調の深さは素の値へ落ちない (表はノート無しで焼いてある)。
    #[test]
    fn 位相表が届いてもノートで動く深さは途切れない() {
        let mut song = note_driven_song();
        let routing = |id, source_id, target| ModRouting { id, source_id, target, depth: 0.5, polarity: Polarity::Bipolar, enabled: true };
        song.tracks[0].mod_routings.extend([
            routing(8, 3, AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume)),
            routing(9, 4, AutomationTarget::ModRoutingDepth { routing_id: 8 }),
        ]);
        let index = SongIndex::build(&song);
        let mut scratch = [TrackScratch::new()];
        scratch[0].state.latest.anchor = Some(NoteAnchor { beat: 0.3, secs: 0.15, release_secs: None });
        let run = |arrives: bool| {
            let mut r = runner(&song, &index);
            assert!(r.plan.needs_table(), "前提: 位相表に載る");
            let mut out = Vec::new();
            for block in 20..40_u64 {
                if arrives && block == 30 {
                    let table = r.table.clone();
                    r.set_table(table);
                }
                let inputs = TickInputs { scratch: &scratch, ..TickInputs::default() };
                if r.mark_at(block * 700, SR).is_none() {
                    r.locate(&song, &index, block * 700, (block * 700) as f64 / f64::from(SR) * 2.0, SR);
                }
                r.run_buffer(&song, &index, &RowSourceTable::default(), block * 700, 700, SR, inputs);
                out.extend((0..700).map(|f| r.plane().depth_at_frame(8, f).expect("深さの行")));
            }
            out
        };
        let want = run(false);
        assert!(want.iter().any(|d| (d - want[0]).abs() > 0.01), "前提: ノートで深さが動く");
        assert_same(&want, &run(true));
    }

    /// 区間割りは buffer 頭が刻みの途中でも、以降の境界が絶対位置に揃う。
    #[test]
    fn 区間割りは先頭だけ端数になる() {
        let mut r = ModTickRunner::new();
        // playhead % 64 == 20 相当 (lead = 44)。
        r.build_spans(200, 44);
        let got: Vec<(usize, u32, u32)> =
            r.spans.iter().map(|s| (s.row, s.frame, s.frames)).collect();
        assert_eq!(got, vec![(0, 0, 44), (1, 44, 64), (2, 108, 64), (3, 172, 28)]);
        // 境界に乗っている buffer は素直に 64 刻み。
        r.build_spans(128, 64);
        let got: Vec<(usize, u32, u32)> =
            r.spans.iter().map(|s| (s.row, s.frame, s.frames)).collect();
        assert_eq!(got, vec![(0, 0, 64), (1, 64, 64)]);
    }
}
