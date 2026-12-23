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
//! RT 安全: 確保・ロック・I/O 無し。`ModSourceKind` を clone しない
//! (`MsegConfig.points` / `StepsConfig.values` が `Vec` なので clone は heap 確保)。

use std::sync::Arc;

use common::mod_graph::{LaneParam, ModPhaseTable, ModPlan, ModRuntime, PhaseMark, TempoSource, TickCtx};
use common::song_index::{ParamStore, SongIndex};

/// 制御グリッドの刻み幅 (サンプル)。定義の SSoT は `common::mod_graph` で、
/// ここは daw_audio 側の再公開 (`crate::automation` の automation サブバッファ刻みが
/// これを引く — automation の段と変調の段は **同じ格子でなければならない**)。
pub use common::mod_graph::MOD_TICK_FRAMES;
use common::mod_plane::{ModPlane, ModTickPlane, ModTickPlaneRef};
use common::model::{AutomationTarget, ModParam, Song};

use crate::mod_plan_publish::ModPlanDelivery;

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
    row: Vec<f32>,
    depth_row: Vec<f32>,
    depth_ids: Vec<u32>,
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
        Self {
            plane: ModTickPlane::with_capacity(n, d, MAX_TICKS_PER_BUFFER),
            row: Vec::with_capacity(n),
            depth_row: Vec::with_capacity(d),
            depth_ids: plan.depth_groups.iter().map(|g| g.routing_id).collect(),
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
}

impl ModBlock {
    /// `plan` を走らせるのに要る器 (off-thread)。
    #[must_use]
    pub fn for_plan(plan: &ModPlan) -> Self {
        let (n, d) = (plan.nodes.len(), plan.depth_groups.len());
        Self {
            plane: ModTickPlane::with_capacity(n, d, MAX_TICKS_PER_BUFFER),
            eff: Vec::with_capacity(n * MAX_TICKS_PER_BUFFER),
            n_cols: 0,
            spans: Vec::with_capacity(MAX_TICKS_PER_BUFFER),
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

    /// GUI へ出す 1 点の面 (ブロックの頭の値) を `dst` へ写す。
    pub fn publish_into(&self, plan: &ModPlan, dst: &mut ModPlane) {
        publish_plane(&self.plane, plan, dst);
    }
}

/// 値面の頭の行を、id つきの 1 点の面へ写す。
fn publish_plane(plane: &ModTickPlane, plan: &ModPlan, dst: &mut ModPlane) {
    dst.clear();
    let row = plane.as_ref().row(0);
    for (i, id) in plan.slot_ids.iter().enumerate() {
        dst.push(*id, row.values.get(i).copied().unwrap_or(0.0));
    }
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
        let by_lane = plan.lane_params.iter().any(|l| l.slot == s && FOLLOWER_PARAMS.contains(&l.param));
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
    /// 位相 / 値 / base を持つ RT 状態 (plan と対で差し替える)。
    pub rt: ModRuntime,

    /// 値面の行 0 が指す刻み番号。`i64::MIN` = 未着地 (次の buffer で張り直す)。
    first_tick: i64,
    /// `marks[i]` = 刻み `first_tick + i` の入口の transport 状態。
    /// 行と 1:1 で、行を捨てるときに同じだけ捨てる。
    marks: Vec<PhaseMark>,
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
    /// フォロワー係数の刻みごとの表 (行 = 刻み、列 = `follower_cols`)。
    /// 係数が変調されているフォロワーが 1 つも無ければ空 = ゼロコスト。
    follower_eff: Vec<FollowerEff>,
    /// `follower_eff` の列に対応する plan slot。
    follower_cols: Vec<u16>,
    /// GUI / sidecar へ出す 1 点の面。
    publish: ModPlane,
    /// この buffer の区間割り。
    spans: Vec<TickSpan>,
}

impl ModTickRunner {
    #[must_use]
    pub fn new() -> Self {
        // 器は空の plan の大きさ (= 0)。実際の器は plan と一緒に届く ([`Self::install`])。
        let plan = Arc::new(ModPlan::default());
        let ModTickBuffers { plane, row, depth_row, depth_ids, follower_eff, follower_cols, publish } =
            ModTickBuffers::for_plan(&plan);
        Self {
            plan,
            table: None,
            rt: ModRuntime::default(),
            first_tick: i64::MIN,
            marks: Vec::with_capacity(MAX_TICKS_PER_BUFFER),
            next_mark: PhaseMark::default(),
            plane,
            row,
            depth_row,
            depth_ids,
            follower_eff,
            follower_cols,
            publish,
            spans: Vec::with_capacity(MAX_TICKS_PER_BUFFER),
        }
    }

    /// 絶対サンプル位置 `sample` の拍 (直前の [`Self::run_buffer`] が評価した刻みの範囲内)。
    /// 刻み境界の mark から刻み内は bpm 一定で線形に進める (`next_mark` と同じ規則)。
    /// 範囲外 (評価していない刻み) は `None`。
    ///
    /// engine は **buffer 末の拍** をこれで取り、 次 buffer の `locate` (plan 差し替え直後の
    /// 張り直し) の起点に使う。 buffer 頭の拍をそのまま起点にすると、 再生中に LoadSong が
    /// 来るたびに拍が 1 buffer ぶん遅れて累積した (再生中に変調器を編集すると音が遅れる)。
    #[must_use]
    pub fn beat_at_sample(&self, sample: u64, sample_rate: u32) -> Option<f64> {
        if self.first_tick == i64::MIN {
            return None;
        }
        let k = tick_of(sample);
        let i = usize::try_from(k - self.first_tick).ok()?;
        let mark = if i < self.marks.len() {
            self.marks[i]
        } else if i == self.marks.len() {
            self.next_mark
        } else {
            return None;
        };
        let rem = (sample % u64::from(MOD_TICK_FRAMES)) as f64;
        Some(mark.beat + rem / f64::from(sample_rate.max(1)) * mark.bpm / 60.0)
    }

    /// 値面に載せる slot 数 (= plan の node 数)。
    #[must_use]
    #[inline]
    fn n_slots(&self) -> usize {
        self.plan.nodes.len()
    }

    /// 新しい plan と、それに合わせて **off-thread で `install` 済み**の RT 状態と器を
    /// 差し込む (`ModRuntime::install` は `Vec::resize` するので RT では走らせない)。
    /// 走行状態は捨てて次の buffer で張り直す。
    ///
    /// 戻り値は **旧 plan と旧 RT 状態と旧器** — どれも `Vec` を抱えるので、
    /// audio thread で drop させず呼び出し側が recycle 経路へ渡すこと
    /// (`self.plan = plan` の代入で旧 `Arc` を落とすと、最後の参照だったときに
    /// `Vec<ModNode>` / 各 `in_edges` / MSEG の `points` が RT で free される)。
    pub fn install(&mut self, delivery: ModPlanDelivery) -> ModPlanDelivery {
        let ModPlanDelivery { plan, rt, mut bufs, blocks } = delivery;
        std::mem::swap(&mut self.plane, &mut bufs.plane);
        std::mem::swap(&mut self.row, &mut bufs.row);
        std::mem::swap(&mut self.depth_row, &mut bufs.depth_row);
        std::mem::swap(&mut self.depth_ids, &mut bufs.depth_ids);
        std::mem::swap(&mut self.follower_eff, &mut bufs.follower_eff);
        std::mem::swap(&mut self.follower_cols, &mut bufs.follower_cols);
        std::mem::swap(&mut self.publish, &mut bufs.publish);
        // `follower_cols` / `depth_ids` は `ModTickBuffers::for_plan` が plan から解いて届けた列。
        let old_plan = std::mem::replace(&mut self.plan, plan);
        self.marks.clear();
        self.plane.reset(&[], &[], MOD_TICK_FRAMES);
        self.follower_eff.clear();
        self.first_tick = i64::MIN;
        ModPlanDelivery { plan: old_plan, rt: std::mem::replace(&mut self.rt, rt), bufs, blocks }
    }

    /// 位相表を差し替える (旧表を返す — 呼び出し側が recycle する)。
    ///
    /// **差し替えたら走行を張り直す。** 表は off-thread で数十万刻みを回して作るので、
    /// 曲を開いた直後や Hz を動かした直後は「表が届く前に再生が始まる」。その間
    /// [`common::mod_graph::locate`] は表無しで閉形式シードに倒れるので、表が届いても
    /// 張り直さないと **積分 tier がシークするまで別の位相で鳴り続ける**
    /// (= 聴いた音と書き出しが一致しない)。
    pub fn set_table(&mut self, table: Option<Arc<ModPhaseTable>>) -> Option<Arc<ModPhaseTable>> {
        let prev = std::mem::replace(&mut self.table, table);
        if self.plan.needs_integration() {
            self.first_tick = i64::MIN;
        }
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
            tempo,
            sample_rate,
            k,
        );
        let bpm = f64::from(tempo.base_at(boundary_beat)).max(1.0);
        self.first_tick = k;
        self.marks.clear();
        let n = self.n_slots();
        self.plane.reset(&self.plan.slot_ids[..n], &self.depth_ids, MOD_TICK_FRAMES);
        self.follower_eff.clear();
        self.next_mark = PhaseMark {
            beat: boundary_beat,
            secs: k as f64 * dt,
            bpm,
        };
    }

    /// この buffer が踏む刻みを全部評価し、値面と区間割りを作る。
    ///
    /// `follower_env(plan_slot)` は envelope follower の直近値 (engine ring)。
    /// 戻り値は **buffer 頭**の transport (`beat` / `bpm`) — 以降の描画はこれを使う。
    ///
    /// RT 安全: 事前確保済みの器への書き込みのみ。
    #[allow(clippy::too_many_arguments)]
    pub fn run_buffer(
        &mut self,
        song: &Song,
        // `song` と同じ snapshot の索引 (刻みごとに lane / routing を探さない)。
        index: &SongIndex,
        start_sample: u64,
        frames: u32,
        sample_rate: u32,
        mut follower_env: impl FnMut(u16, i64) -> f32,
        // r.md #117: `Note` 起点の slot の最新ノートの起点 (無ければ None = 開始値)。
        mut note_anchor: impl FnMut(u16) -> Option<common::mod_graph::NoteAnchor>,
    ) -> PhaseMark {
        let k0 = tick_of(start_sample);
        if self.first_tick == i64::MIN || k0 < self.first_tick {
            // 走行が途切れている (install 直後 / 巻き戻し)。次の評価から張り直す。
            self.first_tick = k0;
            self.marks.clear();
            let n = self.n_slots();
            self.plane.reset(&self.plan.slot_ids[..n], &self.depth_ids, MOD_TICK_FRAMES);
            self.follower_eff.clear();
        } else {
            // 前 buffer から持ち越した、もう参照しない行を捨てる。
            let stale = usize::try_from(k0 - self.first_tick)
                .unwrap_or(0)
                .min(self.marks.len());
            if stale > 0 {
                self.plane.drop_leading_rows(stale);
                self.marks.drain(..stale);
                self.drop_leading_eff(stale);
                self.first_tick += stale as i64;
            }
            if self.marks.is_empty() {
                self.first_tick = k0;
            }
        }

        let dt = dt_secs(sample_rate);
        let tempo = TempoSource::new(song, index.song_store(song));
        // buffer 末の frame が乗る刻み **+1** まで評価する。最後の区間も両端の値が
        // 揃うので、buffer の切り方に依らず同じ補間になる (末尾だけ保持に落ちると
        // live と書き出しで音が変わる)。
        let last = u64::from(frames.saturating_sub(1));
        let k_end = tick_of(start_sample + last) + 1;
        while self.first_tick + self.marks.len() as i64 <= k_end
            && self.marks.len() < MAX_TICKS_PER_BUFFER
        {
            let k = self.first_tick + self.marks.len() as i64;
            self.eval_tick(song, index, tempo, k, dt, &mut follower_env, &mut note_anchor);
        }

        #[allow(clippy::cast_possible_truncation)]
        let rem = (start_sample % u64::from(MOD_TICK_FRAMES)) as u32;
        self.plane.set_lead(MOD_TICK_FRAMES - rem);
        self.plane.set_first_sample(start_sample);
        self.build_spans(frames, MOD_TICK_FRAMES - rem);

        let head = self.marks.first().copied().unwrap_or(self.next_mark);
        PhaseMark {
            beat: head.beat + f64::from(rem) / f64::from(sample_rate.max(1)) * head.bpm / 60.0,
            secs: start_sample as f64 / f64::from(sample_rate.max(1)),
            bpm: head.bpm,
        }
    }

    /// 1 刻み評価して行を積む。
    #[allow(clippy::too_many_arguments)]
    fn eval_tick(
        &mut self,
        song: &Song,
        index: &SongIndex,
        tempo: TempoSource<'_>,
        k: i64,
        dt: f64,
        follower_env: &mut impl FnMut(u16, i64) -> f32,
        note_anchor: &mut impl FnMut(u16) -> Option<common::mod_graph::NoteAnchor>,
    ) {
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
            self.rt.set_follower(s, follower_env(s, env_tick));
            // r.md #117: ノート起点の slot だけ最新ノートを写す (他は None のまま = 使われない)。
            if self.plan.nodes[slot].retrigger == common::model::RetriggerMode::Note {
                self.rt.set_note_anchor(s, note_anchor(s));
            }
        }
        // automation lane が base を上書きする param を解決する (r.md #89 Q4)。
        for i in 0..self.plan.lane_params.len() {
            let lp = self.plan.lane_params[i];
            let plain = lane_base(song, index, &self.plan, lp, self.next_mark.beat);
            self.rt.set_base(lp.slot, lp.param, plain);
        }
        // r.md #89 Q9: 深さの automation lane も同じ刻みで解決する。
        for i in 0..self.plan.depth_groups.len() {
            let g = &self.plan.depth_groups[i];
            let Some(store) = g.lane else {
                continue;
            };
            let plain = depth_lane_base(song, index.store(song, store), g.routing_id, g.base_depth, self.next_mark.beat);
            self.rt.set_depth_base(i, plain);
        }
        let mark = self.next_mark;
        common::mod_graph::tick(
            &self.plan,
            &mut self.rt,
            self.table.as_deref(),
            TickCtx {
                beat: mark.beat,
                secs: mark.secs,
                bpm: mark.bpm,
                dt_beats: dt * mark.bpm / 60.0,
                dt_secs: dt,
                tick_index: k,
            },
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

    /// **まだ着地していない** (= `locate` を呼ばずに走らせてはいけない)。
    ///
    /// `install` 直後はこれが `true` で、`next_mark` が既定値 (bpm 0) のまま。
    /// 呼び出し側は最初の buffer で必ず [`Self::locate`] を通すこと。
    #[must_use]
    pub fn needs_locate(&self) -> bool {
        self.first_tick == i64::MIN
    }

    /// 次の buffer で [`Self::locate`] を通させる (r.md #147: テンポが替わって再生位置の sample を
    /// 引き直したとき — 刻みの連番が跳ぶので、続きから進めてはいけない)。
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

    /// 描き溜めたブロックの、GUI へ出す 1 点の面。
    pub fn publish_block(&mut self, block: &ModBlock) -> &ModPlane {
        block.publish_into(&self.plan, &mut self.publish);
        &self.publish
    }

    /// この buffer の値面を `dst` へ写す (RT 安全: 器は同じ plan の大きさ)。
    pub fn snapshot_into(&self, dst: &mut ModBlock) {
        dst.plane.copy_from(&self.plane);
        dst.eff.clear();
        dst.eff.extend_from_slice(&self.follower_eff);
        dst.n_cols = self.follower_cols.len();
        dst.spans.clear();
        dst.spans.extend_from_slice(&self.spans);
    }

    /// GUI / sidecar へ出す 1 点の面 (buffer 頭の値)。
    pub fn publish_plane(&mut self) -> &ModPlane {
        publish_plane(&self.plane, &self.plan, &mut self.publish);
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

/// `ModPlan::lane_params` の 1 件を automation lane から解決する。
///
/// 置き場は「そのソースの帰属トラック」(`MASTER_TRACK_ID` なら `song_lanes`) で、plan の構築時 (off-RT) に
/// 位置へ解いてある ([`common::mod_graph::LaneParam::store`]、刻みごとに track を id で探さない)。
fn lane_base(song: &Song, index: &SongIndex, plan: &ModPlan, lp: LaneParam, beat: f64) -> f64 {
    let LaneParam { slot, param, store } = lp;
    let Some(&source_id) = plan.slot_ids.get(usize::from(slot)) else {
        return 0.0;
    };
    let target = AutomationTarget::ModSourceParam { source_id, param };
    match index.store(song, store).enabled_lane(&target) {
        Some(v) => common::automation::lane_value_in_clip(v.lane, v.arrangement_clip(beat), &song.clip_contents, beat),
        None => fallback_base(plan, slot, param),
    }
}

/// `ModRoutingDepth` の automation lane を解決する (r.md #89 Q9)。
/// 置き場は **その変調が置かれている所** (`Song::mod_routing_owner`) を plan が位置へ解いたもの。
fn depth_lane_base(song: &Song, store: ParamStore<'_>, routing_id: u32, base: f32, beat: f64) -> f32 {
    let target = AutomationTarget::ModRoutingDepth { routing_id };
    match store.enabled_lane(&target) {
        #[allow(clippy::cast_possible_truncation)]
        Some(v) => common::automation::lane_value_in_clip(v.lane, v.arrangement_clip(beat), &song.clip_contents, beat) as f32,
        None => base,
    }
}

/// lane が無い / 引けないときの base (plan が焼いた変調前の値)。
fn fallback_base(plan: &ModPlan, slot: u16, param: ModParam) -> f64 {
    plan.nodes
        .get(usize::from(slot))
        .map_or(0.0, |n| n.base[param.index()])
}

#[cfg(test)]
mod tests {
    use super::*;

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
        use common::model::{
            LfoConfig, LfoShape, ModRate, ModRouting, ModSource, ModSourceKind, Polarity,
            RetriggerMode, Track,
        };

        let lfo = |id: u32, hz: f32| ModSource {
            id,
            owner_track_id: 1,
            color: [0.0; 3],
            kind: ModSourceKind::Lfo(LfoConfig {
                shape: LfoShape::SawUp,
                rate: ModRate {
                    mode: common::model::ModRateMode::Free,
                    hz,
                    ..ModRate::default()
                },
                phase: 0.0,
                retrigger: RetriggerMode::FreeRun,
                ..LfoConfig::default()
            }),
            enabled: true,
        };
        // 2 が 1 の「速さ」を変調する = 1 は積分 tier (閉形式では解けない)。
        let song = Song {
            tracks: vec![Track {
                id: 1,
                mod_routings: vec![ModRouting {
                    id: 1,
                    source_id: 2,
                    target: AutomationTarget::ModSourceParam {
                        source_id: 1,
                        param: ModParam::Rate,
                    },
                    depth: 0.3,
                    polarity: Polarity::Bipolar,
                    enabled: true,
                }],
                ..Default::default()
            }],
            mod_sources: vec![lfo(1, 2.0), lfo(2, 0.25)],
            ..Default::default()
        };

        let sr = 48_000u32;
        let index = SongIndex::build(&song);
        let run = |chunks: &[u32]| -> Vec<(u64, f32)> {
            let plan = Arc::new(common::mod_graph::build_plan(&song, 1, |_| 0.0));
            let table = Arc::new(common::mod_graph::ModPhaseTable::build(&plan, &song, sr, 4.0));
            let mut r = ModTickRunner::new();
            r.install(ModPlanDelivery::new(plan));
            r.set_table(Some(table));
            r.locate(&song, &index, 0, 0.0, sr);
            let mut out = Vec::new();
            let mut at = 0u64;
            for &n in chunks {
                r.run_buffer(&song, &index, at, n, sr, |_, _| 0.0, |_| None);
                // buffer 内の各 frame の値を絶対サンプル位置つきで記録する。
                let plane = r.plane();
                for f in 0..n {
                    out.push((at + u64::from(f), plane.scalar_at_frame(1, f)));
                }
                at += u64::from(n);
            }
            out
        };

        // 書き出し (1024 固定) と live (可変長) が同じ区間を描く。
        let export = run(&[1024, 1024, 1024]);
        let live = run(&[480, 544, 512, 1024, 512]);
        // buffer 末の拍 (`beat_at_sample`) は次 buffer の頭の拍と一致する = plan を差し替えて
        // `locate` し直しても拍軸が 1 buffer 遅れない (再生中の編集で音が遅れる退行の回帰)。
        {
            let plan = Arc::new(common::mod_graph::build_plan(&song, 1, |_| 0.0));
            let mut r = ModTickRunner::new();
            r.install(ModPlanDelivery::new(Arc::clone(&plan)));
            r.locate(&song, &index, 0, 0.0, sr);
            let _ = r.run_buffer(&song, &index, 0, 480, sr, |_, _| 0.0, |_| None);
            let end_beat = r.beat_at_sample(480, sr).expect("buffer 末は評価済み");
            let head2 = r.run_buffer(&song, &index, 480, 544, sr, |_, _| 0.0, |_| None);
            assert!((end_beat - head2.beat).abs() < 1e-9, "{end_beat} vs {}", head2.beat);
            // plan 差し替え → buffer 末の拍で locate → 次の頭も同じ拍。
            r.install(ModPlanDelivery::new(plan));
            let end2 = end_beat + 544.0 / f64::from(sr) * 120.0 / 60.0;
            r.locate(&song, &index, 1024, end2, sr);
            let head3 = r.run_buffer(&song, &index, 1024, 512, sr, |_, _| 0.0, |_| None);
            assert!((head3.beat - end2).abs() < 1e-9, "{} vs {end2}", head3.beat);
        }
        assert_eq!(export.len(), live.len());
        for (a, b) in export.iter().zip(live.iter()) {
            assert_eq!(a.0, b.0, "同じサンプル位置を比べている");
            assert_eq!(
                a.1, b.1,
                "sample {} で値が違う (export={} live={})",
                a.0, a.1, b.1
            );
        }
        // 全部 0 の自明一致ではない (LFO が実際に動いている)。
        let lo = export.iter().fold(f32::MAX, |a, (_, v)| a.min(*v));
        let hi = export.iter().fold(f32::MIN, |a, (_, v)| a.max(*v));
        assert!(hi - lo > 1e-3, "LFO が動いていない: lo={lo} hi={hi}");
        // **rate が変調されている**ことの確認 — 未変調なら 2Hz なので 3072 サンプル
        // (64ms) で 0.128 まで進むはず。変調で実効 Hz が下がっているので届かない。
        assert!(hi < 0.1, "rate 変調が効いていない (未変調の閉形式のまま): hi={hi}");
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
