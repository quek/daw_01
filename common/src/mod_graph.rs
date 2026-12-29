//! クロスモジュレーションの依存グラフと 1 制御刻みの評価 (r.md #89)。
//!
//! 設計正本は [`docs/plan_rmd_88_89_cross_modulation.md`](../../docs/plan_rmd_88_89_cross_modulation.md)。
//!
//! **なぜ位相アキュムレータが要るか**: 瞬時周波数は瞬時位相の時間微分なので、位相は
//! 周波数の積分でしか得られない。rate を変調しながら `frac(rate(t)·t)` を評価すると
//! rate が変わった瞬間に過去の全区間へ遡って新 rate が適用され、位相が跳ぶ。
//! 参照実装も同じで、Vital `synth_lfo.cpp` は全 sync_type で無条件に積分し、
//! Surge `LFOModulationSource.cpp` は閉形式を locate 時のシードにしか使っていない。
//!
//! **未変調なら閉形式と厳密に一致する** ([`crate::modulators::cycle_pos`])。Sync は
//! `Σ dbeat/period = beat/period`、Free は `Σ dt·hz = secs·hz` と telescoping するので、
//! rate を変調していない既存曲の音は 1 サンプルも変わらない。
//!
//! **輪 (A→B→A) は繋げる** (r.md #89 Q2)。DFS の back-edge を 1 制御刻み遅延にして開く
//! (Bitwig の The Grid が「フィードバックは最小 1 ブロック遅延で開かせる」のと同じ考え方)。
//! 刻みが **絶対 song サンプル位置に整列**しているので、遅延量は buffer 長に依らず一定 =
//! 再生と書き出しが一致する。

mod handover;
mod preview;

pub use handover::SlotHead;

use crate::automation::mod_param_range;
use crate::model::{
    AutomationClip, AutomationLane, AutomationTarget, MASTER_TRACK_ID, ModParam, ModRate, ModRateMode, ModSource,
    ModSourceKind, Polarity, RetriggerMode, Song, Track,
};
use crate::modulators::{GenParams, ModTime, cycle_pos, elapsed_beats, elapsed_secs, eval_generator};
use crate::song_index::SongIndex;

/// 制御グリッドの刻み幅 (サンプル)。既存 automation のサブバッファ刻みと同じ。
/// **絶対 song サンプル位置に整列**するので buffer 境界に依存しない。
pub const MOD_TICK_FRAMES: u32 = 64;

/// [`ModPhaseTable`] の breakpoint 間隔 (刻み)。breakpoint が必ず刻みに乗るので、
/// breakpoint からの前進が曲頭からの通しと **厳密に一致**する (近似ではない)。
pub const MOD_PHASE_BREAKPOINT_TICKS: i64 = 128;

/// 表を張る最大長 (秒)。`timing.rs` の `MAX_SONG_BEATS` と同じ理由の hard cap —
/// 破損 / 悪意ある project の巨大な曲末で `Vec::with_capacity` が
/// OOM / panic するのを防ぐ。超える曲では表を張らず [`ModTier::Audio`] に倒す。
pub const MOD_PHASE_TABLE_MAX_SECS: f64 = 24.0 * 3600.0;

/// 変調できる param の数 ([`ModParam::ALL`] と同じ)。
pub const MOD_PARAM_COUNT: usize = ModParam::ALL.len();

/// `build_plan` の作業用: 1 本の入力辺 (変調元の位置, param, 深さ, 極性, `ModRouting::id`)。
type RawEdge = (usize, ModParam, f32, Polarity, u32);
/// 深さが動く変調の作業用 (`ModRouting::id`, 深さを動かす辺)。
type RawDepth = (u32, Vec<(usize, f32, Polarity)>);

/// このソースの位相が何に依存するか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModTier {
    /// rate が変調されていない。閉形式 O(1)。今日と bit 一致。
    Closed,
    /// rate が変調されているが鎖に follower を含まない。曲位置だけで決まるので
    /// [`ModPhaseTable`] で「どこから再生しても同じ位相」を保てる。
    Integrated,
    /// rate の鎖に follower が居る。音に依存するので事前計算できず、
    /// **再生を始めた位置で位相が変わる** (r.md #89 Q7 = 許す。ラックに印を出す)。
    Audio,
}

/// 1 本の入力辺 (source → この node の param)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModEdge {
    pub param: ModParam,
    /// 変調元の slot ([`ModPlan::nodes`] 内の位置)。
    pub src_slot: u16,
    /// この辺の **静止した**深さ。深さ自体が変調 / オートメーションされている辺は
    /// `depth_group` が `Some` になり、刻みごとの実効値がそちらに入る。
    pub depth: f32,
    pub polarity: Polarity,
    /// 輪を開くために **1 刻み前の値**を読む辺 (DFS の back-edge)。
    pub delayed: bool,
    /// 深さが動く辺なら [`ModPlan::depth_groups`] の添字 (r.md #89 Q9)。
    pub depth_group: Option<u16>,
}

/// **深さ自体が動く変調 1 本** (r.md #89 Q9 = Bitwig の modulation scaling)。
///
/// `ModRouting` の深さは、`AutomationTarget::ModRoutingDepth { routing_id }` を
/// 指す変調とオートメーションレーンで動かせる。動く深さは
/// [`ModRuntime::depth_at`] が刻みごとに解決し、変調先が
/// モジュレーターのツマミなら [`tick`] が、track / plugin param なら
/// [`crate::automation::modulation_offset_norm`] 系がそれを使う。
#[derive(Debug, Clone, PartialEq)]
pub struct DepthGroup {
    /// 深さが動く対象の `ModRouting::id`。
    pub routing_id: u32,
    /// モデル上の深さ (レーンが無ければこれが base)。
    pub base_depth: f32,
    /// この深さを動かす変調の辺。加算スタック (`modulation_offset_norm` と同契約)。
    pub edges: Vec<DepthEdge>,
}

/// 刻みごとに引く、有効な automation lane 1 本 ([`ModPlan::lanes`])。
#[derive(Debug, Clone, PartialEq)]
pub struct PlanLane {
    /// lane の持ち主 (track id か `MASTER_TRACK_ID`。つまみはそのソースの帰属トラック、深さはその変調が置かれている所)。
    pub owner: u32,
    pub target: AutomationTarget,
    pub to: LaneSlot,
}

/// lane の値が上書きする base。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneSlot {
    Param { slot: u16, param: ModParam },
    /// [`ModPlan::depth_groups`] の添字。
    Depth(usize),
}

/// [`DepthGroup`] に入る 1 本の辺。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthEdge {
    pub src_slot: u16,
    pub depth: f32,
    pub polarity: Polarity,
}

/// トポロジカル順に並んだ 1 ソース。
#[derive(Debug, Clone, PartialEq)]
pub struct ModNode {
    pub source_id: u32,
    /// off-RT で clone する。RT では clone しない (`Vec` を持つので heap 確保になる)。
    pub kind: ModSourceKind,
    pub tier: ModTier,
    pub in_edges: Vec<ModEdge>,
    /// 輪に属するか (ラックの ⟳ バッジ)。
    pub in_cycle: bool,
    pub rate: Option<ModRate>,
    pub retrigger: RetriggerMode,
    /// `FromBeat` の anchor を秒へ換算した値 (Free の retrigger 用、r.md #88)。
    pub anchor_secs: f64,
    /// 各 param の **変調前の値** (plain)。`Rate` だけは tempo に依存するので
    /// `rate` から毎刻み求める (ここには入れない)。
    pub base: [f64; MOD_PARAM_COUNT],
    /// r.md #117: このソースが属する track の id。`Note` 起点の global fallback が「その track の最新ノート」を引く。
    pub owner_track_id: u32,
}

/// off-RT で `Song` から作る評価計画。RT は読むだけ。
///
/// トラックは id で指し、トラックの順に依るものも持たない: 並べ替えただけの曲からは同じ計画ができ、走行中の位相を捨てずに済む。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModPlan {
    /// トポロジカル順 (輪の back-edge は切ってある)。
    pub nodes: Vec<ModNode>,
    /// slot → `ModSource::id`。値面と GUI 表示を **id で**結ぶ (不変条件 1)。
    pub slot_ids: Vec<u32>,
    /// slot_ids と値面を跨いで読む瞬間のレースを塞ぐ世代。
    pub generation: u64,
    /// [`tick`] が刻みごとに引く automation lane。
    pub lanes: Vec<PlanLane>,
    /// **深さが動く変調** (r.md #89 Q9)。添字が [`ModEdge::depth_group`] /
    /// [`ModRuntime::depth_at`] の鍵。
    pub depth_groups: Vec<DepthGroup>,
    /// `(ModSource::id, slot)` を id 昇順に並べた索引 ([`Self::slot_of`] — 刻みごとに引かれるので線形に探さない)。
    slot_index: Vec<(u32, u16)>,
}

impl ModPlan {
    /// ノート起点のソースがあるか (値面を作るのに、トラックが直前に鳴らしたノートが要る)。
    #[must_use]
    pub fn reads_notes(&self) -> bool {
        self.nodes.iter().any(|n| n.kind.is_per_note())
    }
}

impl ModPlan {
    /// `source_id` の slot。
    #[must_use]
    pub fn slot_of(&self, source_id: u32) -> Option<u16> {
        let i = self.slot_index.binary_search_by_key(&source_id, |&(id, _)| id).ok()?;
        Some(self.slot_index[i].1)
    }

    /// ノート起点のソースの slot (昇順)。値面が、ボイスごとに評価するためのつまみを持つ列。
    #[must_use]
    pub fn note_slots(&self) -> Vec<u32> {
        (0u32..).zip(&self.nodes).filter(|(_, n)| n.kind.is_per_note()).map(|(slot, _)| slot).collect()
    }

    /// 位相表に載るソース ([`ModTier::Integrated`]) が 1 つでもあるか。
    #[must_use]
    pub fn needs_table(&self) -> bool {
        self.nodes.iter().any(|n| n.tier == ModTier::Integrated)
    }

    /// `routing_id` の深さが動くなら [`Self::depth_groups`] の添字。
    #[must_use]
    pub fn depth_group_of(&self, routing_id: u32) -> Option<u16> {
        self.depth_groups
            .iter()
            .position(|g| g.routing_id == routing_id)
            .and_then(|i| u16::try_from(i).ok())
    }
}

// =====================================================================
// plan の構築 (off-RT)
// =====================================================================

/// `Song` からトポロジカル順の評価計画を作る。**輪の判定・tier 判定の唯一の口**で、
/// GUI (⟳ / 位置依存バッジ) と engine と export がこの 1 本を引く
/// (`AutomationTarget::accepts_launcher_cells` と同じ「片側だけで弾かない」規約)。
///
/// `anchor_secs` は `FromBeat` の anchor を秒へ換算する関数 (テンポマップが要るので
/// 呼び出し側が渡す。`crate::automation::beats_to_samples` / sample_rate で作れる)。
pub fn build_plan(
    song: &Song,
    generation: u64,
    anchor_secs: impl Fn(f64) -> f64,
) -> ModPlan {
    // r.md #115: バイパス中の source (`!enabled`) は計画に載せない (= 値面にも載らず、 それを
    // 引く routing / 辺は合成側が飛ばす)。 r.md #131: 無効トラックに帰属する source も同じ
    // (`Song::mod_source_active`)。 以下の `pos` はこの列の位置。
    let sources: Vec<&ModSource> = song.mod_sources.iter().filter(|m| song.mod_source_active(m)).collect();
    let n = sources.len();
    let lookup = PlanLookup::new(song, &sources);
    // 1. 辺を集める。id → 元の位置。
    let pos_of = |id: u32| lookup.source_pos.get(&id).copied();
    // adj[dst] = 入ってくる (src_pos, param, depth, polarity)
    let mut adj: Vec<Vec<RawEdge>> = vec![Vec::new(); n];
    // r.md #115: バイパス中の routing も辺にしない。
    let routings = || song.all_mod_routings().filter(|r| r.enabled);
    for r in routings() {
        let AutomationTarget::ModSourceParam { source_id, param } = &r.target else {
            continue;
        };
        let (Some(dst), Some(src)) = (pos_of(*source_id), pos_of(r.source_id)) else {
            continue;
        };
        // 種別に存在しない param は評価から外す (種別を戻せば復活するので消しはしない)。音符の長さの段は変調先にしない。
        if *param == ModParam::RateDiv || !param.exists_on(&sources[dst].kind) {
            continue;
        }
        adj[dst].push((src, *param, r.depth, r.polarity, r.id));
    }

    // 1.5. r.md #89 Q9: **深さが動く変調**を集める。
    //
    // 深さは (a) `ModRoutingDepth { routing_id }` を指す変調と (b) 同 target の
    // automation lane で動く。ここで拾わないと routing も lane も保存されるのに
    // 深さは永久に静止したまま = 設計正本が禁じている「保存はされるのに効かない」。
    let mut depth_src: Vec<RawDepth> = Vec::new();
    // `routing_id` → `depth_src` の位置 (初出順に積む)。
    let mut depth_slot_of: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    let mut depth_slot = |v: &mut Vec<RawDepth>, rid: u32| {
        *depth_slot_of.entry(rid).or_insert_with(|| {
            v.push((rid, Vec::new()));
            v.len() - 1
        })
    };
    for r in routings() {
        if let AutomationTarget::ModRoutingDepth { routing_id } = &r.target
            && let Some(src) = pos_of(r.source_id)
        {
            let i = depth_slot(&mut depth_src, *routing_id);
            depth_src[i].1.push((src, r.depth, r.polarity));
        }
    }
    // lane 側 (置き場は対象 routing と同じ)。
    let depth_lane = |routing_id: u32| {
        let owner = lookup.routing_owner.get(&routing_id).copied().unwrap_or(MASTER_TRACK_ID);
        lookup.lane_owner(owner, &AutomationTarget::ModRoutingDepth { routing_id })
    };
    let mut depth_lanes: Vec<(u32, u32)> = routings().filter_map(|r| Some((r.id, depth_lane(r.id)?))).collect();
    depth_lanes.sort_unstable();
    depth_lanes.dedup();
    for &(routing_id, _) in &depth_lanes {
        depth_slot(&mut depth_src, routing_id);
    }
    // 群どうしは互いに独立に解決するので、順はトラックの並びに依らない id 順にする。
    depth_src.sort_unstable_by_key(|&(routing_id, _)| routing_id);
    let depth_group_of: std::collections::HashMap<u32, usize> =
        depth_src.iter().enumerate().map(|(i, (rid, ..))| (*rid, i)).collect();
    let mut lanes: Vec<PlanLane> = depth_lanes
        .into_iter()
        .map(|(routing_id, owner)| {
            let target = AutomationTarget::ModRoutingDepth { routing_id };
            PlanLane { owner, target, to: LaneSlot::Depth(depth_group_of[&routing_id]) }
        })
        .collect();
    let base_depth_of = |rid: u32| lookup.routing_depth.get(&rid).copied().unwrap_or(0.0);

    // 2. DFS でトポロジカル順を作り、back-edge を delayed に落とす。
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut state = vec![0u8; n]; // 0=未訪問 1=訪問中 2=完了
    let mut back_edges: Vec<(usize, usize)> = Vec::new(); // (dst, src)
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        // 再帰せずに明示スタックで回す (深い鎖でスタックを溢れさせない)。
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = 1;
        while let Some((node, edge_i)) = stack.pop() {
            if edge_i < adj[node].len() {
                stack.push((node, edge_i + 1));
                let src = adj[node][edge_i].0;
                match state[src] {
                    0 => {
                        state[src] = 1;
                        stack.push((src, 0));
                    }
                    // 訪問中 = 自分の祖先 → back-edge (輪)。
                    1 => back_edges.push((node, src)),
                    _ => {}
                }
            } else {
                state[node] = 2;
                order.push(node);
            }
        }
    }

    // 3. 輪に属するノードを塗る。
    //
    // back-edge `(dst, src)` は「`src` が `dst` を変調し、かつ `dst` から辿ると
    // `src` に戻る」= 輪 `dst ⟶ … ⟶ src ⟶ dst` を意味する。輪に載るのは
    // **dst から流れが届き、かつ src へ流れが届く**ノード。
    //
    // `adj` は **入力辺** (`adj[x]` = x を変調するノード) なので向きが逆になる:
    // 「dst から v へ流れる」= `reaches(v, dst)`、「v から src へ流れる」=
    // `v` が `src` の上流 = `reaches(src, v)` ではなく src から adj を辿って v に届くこと。
    let mut in_cycle = vec![false; n];
    // `down[u]` = u が変調するノード (`adj` の逆向き)。
    let mut down: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (v, edges) in adj.iter().enumerate() {
        for &(u, ..) in edges {
            down[u].push(v);
        }
    }
    for &(dst, src) in &back_edges {
        // src の上流 (= src へ流れ込む全ノード)。dst も必ず含む。
        let upstream_of_src = flood(n, src, |v| adj[v].iter().map(|e| e.0));
        // dst の下流 (= adj を辿ると dst に届くノード、dst 自身を含む)。
        let downstream_of_dst = flood(n, dst, |v| down[v].iter().copied());
        for (v, (&up, &downstream)) in upstream_of_src.iter().zip(&downstream_of_dst).enumerate() {
            if up && downstream {
                in_cycle[v] = true;
            }
        }
    }
    let back_edge_set: std::collections::HashSet<(usize, usize)> = back_edges.iter().copied().collect();

    // 4. slot 割当 (order = トポロジカル順)。
    let mut slot_of_pos = vec![0u16; n];
    for (slot, &pos) in order.iter().enumerate() {
        slot_of_pos[pos] = u16::try_from(slot).unwrap_or(u16::MAX);
    }

    // 5. tier 判定。
    //
    // 位相の積分が要るのは **rate が動くとき**だけ。動かす経路は 2 つある:
    // 変調の辺 (`ModParam::Rate` に入る辺) と、`ModParam::Rate` の automation lane。
    // lane を数えないと「レーンで速さを描いたのに閉形式で評価される」= 位相が跳ぶ。
    // 音符の長さの段 (`ModParam::RateDiv`) のレーンは数えない: 位相はいつも「拍 ÷ その段の長さ」で、拍に揃う
    // (段が替わった所で跳びうる。Auto Filter の LFO と同じ)。
    let param_lane = |i: usize, param: ModParam| {
        let target = AutomationTarget::ModSourceParam { source_id: sources[i].id, param };
        param.lane_applies_to(&sources[i].kind) && lookup.lane_owner(sources[i].owner_track_id, &target).is_some()
    };
    let rate_modulated: Vec<bool> = (0..n)
        .map(|i| {
            adj[i].iter().any(|(_, p, ..)| *p == ModParam::Rate) || param_lane(i, ModParam::Rate)
        })
        .collect();
    // 変調 1 本の値が依るソース = 変調元と、その深さを動かすソース。
    let depth_sources = |routing_id: u32| {
        depth_group_of.get(&routing_id).into_iter().flat_map(|&i| depth_src[i].1.iter().map(|e| e.0))
    };
    let edge_sources = |src: usize, routing_id: u32| std::iter::once(src).chain(depth_sources(routing_id));
    // 値が `origin` のソースに依るもの (自分自身か、上流に居る。どの param 経由でも伝播する)。
    let depends_on = |origin: &dyn Fn(usize) -> bool| -> Vec<bool> {
        (0..n)
            .map(|x| {
                let upstream = flood(n, x, |i| adj[i].iter().flat_map(|e| edge_sources(e.0, e.4)));
                (0..n).any(|i| upstream[i] && origin(i))
            })
            .collect()
    };
    // `audio_dep[x]` = x の **出力**が、音か、鳴ったノートに依存するか。どちらも位相表には無い。
    let from_audio = |i: usize| matches!(sources[i].kind, ModSourceKind::EnvelopeFollower { .. }) || sources[i].kind.is_per_note();
    let mut audio_dep = depends_on(&from_audio);
    // テンポそのものが音で動くなら、曲の時刻 → 拍が音依存になる。位相表はフォロワーを 0 として焼くので、
    // **拍を読むソース** (拍に同期して走るもの、欄や入力辺の深さにレーンがあるもの) とその下流は表で再現できない。
    let tempo_is_audio_driven = song.song_mod_routings.iter().any(|r| {
        r.enabled
            && r.target == AutomationTarget::SongTempo
            && pos_of(r.source_id).is_some_and(|p| edge_sources(p, r.id).any(|s| audio_dep[s]))
    });
    let synced = |i: usize| sources[i].kind.rate().is_some_and(|r| r.mode == ModRateMode::Sync);
    if tempo_is_audio_driven {
        audio_dep = depends_on(&|i| {
            from_audio(i)
                || synced(i)
                || ModParam::ALL.iter().any(|&p| param_lane(i, p))
                || adj[i].iter().any(|e| depth_lane(e.4).is_some())
        });
    }
    // **位相**が音に依存するのは「rate に入る辺の上流に follower が居る」ときだけ。
    // 位相と無関係な param (φ / 幅 / なめらかさ) に follower を挿しただけで
    // 位置依存へ落とすと、表で厳密一致できるはずの構成が seek で飛ぶ。
    let rate_chain_is_audio = |i: usize| {
        let rate_edges = || adj[i].iter().filter(|e| e.1 == ModParam::Rate);
        (tempo_is_audio_driven && (synced(i) || param_lane(i, ModParam::Rate) || rate_edges().any(|e| depth_lane(e.4).is_some())))
            || rate_edges().flat_map(|e| edge_sources(e.0, e.4)).any(|s| audio_dep[s])
    };

    let mut nodes = Vec::with_capacity(n);
    let mut slot_ids = Vec::with_capacity(n);
    for (slot, &pos) in order.iter().enumerate() {
        let src: &ModSource = sources[pos];
        let slot_u16 = u16::try_from(slot).unwrap_or(u16::MAX);
        // r.md #117: ノート起点のソースは位相がノートごとに違うので積分しない (常に閉形式。
        // rate の変調は実効 Hz として閉形式に入る = 位相だけノート起点)。
        let per_note = src.kind.is_per_note();
        let tier = if !rate_modulated[pos] || per_note {
            ModTier::Closed
        } else if rate_chain_is_audio(pos) {
            ModTier::Audio
        } else {
            ModTier::Integrated
        };
        let retrigger = src.kind.retrigger().unwrap_or(RetriggerMode::FreeRun);
        let anchor = match retrigger {
            RetriggerMode::FromBeat { anchor_beat } => anchor_secs(anchor_beat),
            RetriggerMode::FreeRun | RetriggerMode::Note => 0.0,
        };
        let in_edges = adj[pos]
            .iter()
            .map(|&(s, param, depth, polarity, routing_id)| ModEdge {
                param,
                src_slot: slot_of_pos[s],
                depth,
                polarity,
                delayed: back_edge_set.contains(&(pos, s)),
                depth_group: depth_group_of.get(&routing_id).and_then(|&i| u16::try_from(i).ok()),
            })
            .collect();
        // lane 上書きの対象を集める (engine が刻みごとに解決する)。
        for param in ModParam::ALL {
            if !param.lane_applies_to(&src.kind) {
                continue;
            }
            let target = AutomationTarget::ModSourceParam { source_id: src.id, param };
            if let Some(owner) = lookup.lane_owner(src.owner_track_id, &target) {
                lanes.push(PlanLane { owner, target, to: LaneSlot::Param { slot: slot_u16, param } });
            }
        }
        nodes.push(ModNode {
            source_id: src.id,
            kind: src.kind.clone(),
            tier,
            in_edges,
            in_cycle: in_cycle[pos],
            rate: src.kind.rate(),
            retrigger,
            anchor_secs: anchor,
            base: base_params(&src.kind),
            owner_track_id: src.owner_track_id,
        });
        slot_ids.push(src.id);
    }
    // 深さの群は slot 割当のあとで組む (辺の src を slot で持つため)。
    let depth_groups = depth_src
        .into_iter()
        .map(|(routing_id, edges)| DepthGroup {
            routing_id,
            base_depth: base_depth_of(routing_id),
            edges: edges
                .into_iter()
                .map(|(s, depth, polarity)| DepthEdge {
                    src_slot: slot_of_pos[s],
                    depth,
                    polarity,
                })
                .collect(),
        })
        .collect();
    let mut slot_index: Vec<(u32, u16)> =
        slot_ids.iter().enumerate().map(|(slot, &id)| (id, u16::try_from(slot).unwrap_or(u16::MAX))).collect();
    slot_index.sort_unstable_by_key(|&(id, _)| id);
    ModPlan { nodes, slot_ids, generation, lanes, depth_groups, slot_index }
}

/// `n` 個のノードのうち、`start` から `next` を辿って届くものの印 (`start` 自身を含む。輪の塗り分け用)。
fn flood<I: Iterator<Item = usize>>(n: usize, start: usize, next: impl Fn(usize) -> I) -> Vec<bool> {
    let mut seen = vec![false; n];
    seen[start] = true;
    let mut stack = vec![start];
    while let Some(v) = stack.pop() {
        for u in next(v) {
            if !std::mem::replace(&mut seen[u], true) {
                stack.push(u);
            }
        }
    }
    seen
}

/// `build_plan` が id / target で song を探さないための表 (曲 1 枚につき 1 回作る)。
struct PlanLookup<'a> {
    /// 有効な source の `id` → 位置 (同じ id は先頭)。
    source_pos: std::collections::HashMap<u32, usize>,
    /// `ModRouting::id` → 持ち主の track id (`Song::mod_routing_owner` と同じ) / 深さ (並びで先頭の routing)。
    routing_owner: std::collections::HashMap<u32, u32>,
    routing_depth: std::collections::HashMap<u32, f32>,
    /// 有効なレーンがある (持ち主, target)。無効なレーンは無いのと同じ (つまみの値で動く)。
    lane_targets: std::collections::HashSet<(u32, &'a AutomationTarget)>,
}

impl<'a> PlanLookup<'a> {
    fn new(song: &'a Song, sources: &[&ModSource]) -> Self {
        let mut source_pos = std::collections::HashMap::new();
        for (i, m) in sources.iter().enumerate() {
            source_pos.entry(m.id).or_insert(i);
        }
        let mut routing_owner = std::collections::HashMap::new();
        let mut routing_depth = std::collections::HashMap::new();
        let owned = song.tracks.iter().flat_map(|t| t.mod_routings.iter().map(move |r| (t.id, r)));
        for (owner, r) in owned.chain(song.song_mod_routings.iter().map(|r| (MASTER_TRACK_ID, r))) {
            routing_owner.entry(r.id).or_insert(owner);
            routing_depth.entry(r.id).or_insert(r.depth);
        }
        let track_lanes = song.tracks.iter().map(|t| (t.id, t.automation_lanes.as_slice()));
        let lane_targets = track_lanes
            .chain(std::iter::once((MASTER_TRACK_ID, song.song_lanes.as_slice())))
            .flat_map(|(owner, lanes)| lanes.iter().filter(|l| l.enabled).map(move |l| (owner, &l.target)))
            .collect();
        Self { source_pos, routing_owner, routing_depth, lane_targets }
    }

    /// `owner_track_id` のモジュレーターのツマミを指す `target` のレーンの持ち主 (`0` = legacy は master。無ければ `None`)。
    fn lane_owner(&self, owner_track_id: u32, target: &AutomationTarget) -> Option<u32> {
        let owner = if owner_track_id == 0 { MASTER_TRACK_ID } else { owner_track_id };
        self.lane_targets.contains(&(owner, target)).then_some(owner)
    }
}

/// **`ModParam` の「今の値」(plain) を読む唯一の口。** ラックのツマミ / オートメーション
/// レーンの既定値 / 変調の base が全部これを引く (SSoT)。
///
/// `Rate` だけは tempo に依存する ([`ModRate::base_hz`]) ので `bpm` が要る。
/// その param を持たない種別は `0.0`。
#[must_use]
pub fn param_plain(kind: &ModSourceKind, param: ModParam, bpm: f64) -> f64 {
    use crate::model::LfoShape;
    match (param, kind) {
        (ModParam::Rate, _) => kind.rate().map_or(0.0, |r| r.base_hz(bpm)),
        (ModParam::RateDiv, _) => kind.rate().map_or(0.0, |r| r.division() as f64),
        (ModParam::LfoPhase, ModSourceKind::Lfo(c)) => f64::from(c.phase),
        (ModParam::LfoPulseWidth, ModSourceKind::Lfo(c)) => match c.shape {
            LfoShape::Pulse { width } => f64::from(width),
            _ => 0.5,
        },
        (ModParam::LfoShapeAmt, ModSourceKind::Lfo(c)) => f64::from(c.shape_amt),
        (ModParam::LfoJitter, ModSourceKind::Lfo(c)) => f64::from(c.jitter),
        (ModParam::LfoSmooth, ModSourceKind::Lfo(c)) => f64::from(c.smooth),
        (ModParam::RandomSmooth, ModSourceKind::Random(c)) => f64::from(c.smooth),
        (ModParam::StepsSlew, ModSourceKind::Steps(c)) => f64::from(c.slew),
        (ModParam::FollowerAttack, ModSourceKind::EnvelopeFollower { follower, .. }) => {
            f64::from(follower.attack_ms)
        }
        (ModParam::FollowerRelease, ModSourceKind::EnvelopeFollower { follower, .. }) => {
            f64::from(follower.release_ms)
        }
        (ModParam::FollowerGain, ModSourceKind::EnvelopeFollower { follower, .. }) => {
            f64::from(follower.gain)
        }
        (ModParam::FollowerHpHz, ModSourceKind::EnvelopeFollower { follower, .. }) => {
            follower
                .band_filter
                .map_or(f64::from(crate::model::MOD_BAND_HZ_MIN), |b| f64::from(b.hp_hz))
        }
        (ModParam::FollowerLpHz, ModSourceKind::EnvelopeFollower { follower, .. }) => {
            follower
                .band_filter
                .map_or(f64::from(crate::model::MOD_BAND_HZ_MAX), |b| f64::from(b.lp_hz))
        }
        (ModParam::AdsrAttack, ModSourceKind::Adsr(c)) => f64::from(c.attack_ms),
        (ModParam::AdsrDecay, ModSourceKind::Adsr(c)) => f64::from(c.decay_ms),
        (ModParam::AdsrSustain, ModSourceKind::Adsr(c)) => f64::from(c.sustain),
        (ModParam::AdsrRelease, ModSourceKind::Adsr(c)) => f64::from(c.release_ms),
        _ => 0.0,
    }
}

/// config から各 param の変調前 plain 値を取り出す (`Rate` は tempo 依存なので 0)。
fn base_params(kind: &ModSourceKind) -> [f64; MOD_PARAM_COUNT] {
    let mut b = [0.0; MOD_PARAM_COUNT];
    for param in ModParam::ALL {
        if param != ModParam::Rate {
            b[param.index()] = param_plain(kind, param, 0.0);
        }
    }
    b
}

// =====================================================================
// RT ランタイム
// =====================================================================

/// 1 刻みぶんの時刻。`dt_beats` / `dt_secs` は **この刻みで進む量**で、
/// 呼び出し側 (engine / export / 表の構築) が同じ式で出す。
#[derive(Debug, Clone, Copy, Default)]
pub struct TickCtx {
    pub beat: f64,
    pub secs: f64,
    pub bpm: f64,
    pub dt_beats: f64,
    pub dt_secs: f64,
    /// 絶対 song サンプル位置 / [`MOD_TICK_FRAMES`]。
    pub tick_index: i64,
}

/// RT 側の状態。**事前確保のみ**で、`tick` は alloc / lock / I/O をしない。
#[derive(Debug, Clone, Default)]
pub struct ModRuntime {
    /// 位相。`NaN` = 次の刻みが閉形式でシードする ([`seed_phases`])。
    phase: Vec<f64>,
    value: Vec<f32>,
    prev: Vec<f32>,
    heads: Vec<SlotHead>,
    /// [`Reseed::Keep`] の退避 (位相, `prev`) と、表のとおりに鳴っていないもの。
    kept: Vec<(f64, f32)>,
    detached: handover::Detached,
    /// envelope follower の出力 (engine ring が `set_follower` で書く)。
    follower: Vec<f32>,
    /// r.md #117: `Note` 起点のソースの最新ノートの起点 (engine が `set_note_anchor` で書く)。
    note_anchor: Vec<Option<NoteAnchor>>,
    base: Vec<[f64; MOD_PARAM_COUNT]>,
    /// その param の base を **automation lane が上書きしたか** ([`ModPlan::lanes`])。
    /// `Rate` の base は tempo 依存で `ModRate::base_hz` から毎刻み求めるので、
    /// 「レーンが書いたのか、まだ誰も書いていない 0.0 なのか」を値では区別できない。
    /// `install` で false に戻り、[`ModRuntime::set_base`] で立つ。
    base_from_lane: Vec<[bool; MOD_PARAM_COUNT]>,
    /// 各ソースの実効パラメータ (フォロワー係数の再計算に engine が使う)。
    eff: Vec<[f64; MOD_PARAM_COUNT]>,
    /// 各ソースの、直近の刻みで解けたつまみ。
    params: Vec<NoteParams>,
    /// 深さが動く変調の **base** (`ModPlan::depth_groups` と同じ並び)。
    /// レーンがあれば [`tick`] が刻みごとに上書きする。
    depth_base: Vec<f32>,
    /// 深さが動く変調の **実効値** (同上)。[`tick`] が刻みの先頭で解決する。
    depth: Vec<f32>,
    /// 次に来るはずの刻み。ずれたら位相を張り直す (locate / ループ折返し)。
    next_tick: i64,
    generation: u64,
}

impl ModRuntime {
    /// plan に合わせて確保し直す (off-RT。plan 差し替え時に呼ぶ)。
    pub fn install(&mut self, plan: &ModPlan) {
        let n = plan.nodes.len();
        self.phase.clear();
        self.phase.resize(n, f64::NAN);
        self.value.clear();
        self.value.resize(n, 0.0);
        self.prev.clear();
        self.prev.resize(n, 0.0);
        self.heads.clear();
        self.heads.resize(n, (0.0, 0.0));
        self.kept.clear();
        self.kept.resize(n, (0.0, 0.0));
        self.detached.resize(plan);
        self.follower.clear();
        self.follower.resize(n, 0.0);
        self.note_anchor.clear();
        self.note_anchor.resize(n, None);
        self.base.clear();
        self.base.extend(plan.nodes.iter().map(|node| node.base));
        self.base_from_lane.clear();
        self.base_from_lane.resize(n, [false; MOD_PARAM_COUNT]);
        self.depth_base.clear();
        self.depth_base
            .extend(plan.depth_groups.iter().map(|g| g.base_depth));
        self.depth.clear();
        self.depth
            .extend(plan.depth_groups.iter().map(|g| g.base_depth));
        self.eff.clear();
        self.eff.resize(n, [0.0; MOD_PARAM_COUNT]);
        self.params.clear();
        self.params.resize(n, NoteParams::default());
        self.generation = plan.generation;
        // 次の tick で必ず張り直させる。
        self.next_tick = i64::MIN;
    }

    /// automation lane で base を上書きする ([`tick`])。`None` (録音中など、レーンが効いていない刻み) はつまみの値へ戻す。
    fn set_base(&mut self, plan: &ModPlan, slot: u16, param: ModParam, plain: Option<f64>) {
        let (slot, i) = (usize::from(slot), param.index());
        if let (Some(node), Some(row)) = (plan.nodes.get(slot), self.base.get_mut(slot)) {
            row[i] = plain.unwrap_or(node.base[i]);
            self.base_from_lane[slot][i] = plain.is_some();
        }
    }

    /// `ModRoutingDepth` の automation lane が書いた深さ (r.md #89 Q9)。`None` はつまみの値へ戻す。`group` は
    /// `plan.depth_groups` の添字 (刻みごとに routing id から群を探さない)。範囲外は no-op。
    fn set_depth_base(&mut self, plan: &ModPlan, group: usize, plain: Option<f64>) {
        if let (Some(g), Some(v)) = (plan.depth_groups.get(group), self.depth_base.get_mut(group)) {
            *v = plain.map_or(g.base_depth, |d| d as f32).clamp(-1.0, 1.0);
        }
    }

    /// 深さの群 `group` (`plan.depth_groups` の添字) の **刻み時点の実効深さ**。
    #[must_use]
    pub fn depth_at(&self, group: usize) -> Option<f32> {
        self.depth.get(group).copied()
    }

    /// [`Self::depth_at`] の、変調を足す前の値 (レーンの値か、つまみの値)。
    #[must_use]
    pub fn depth_base_at(&self, group: usize) -> Option<f32> {
        self.depth_base.get(group).copied()
    }

    /// `node` (`slot` 番) の、いまの刻みの速さ。音符の長さは、段のレーンがあればその段 (Hz のレーンと変調は含まない)。
    #[must_use]
    #[inline]
    fn rate_now(&self, node: &ModNode, slot: usize) -> Option<ModRate> {
        let div = ModParam::RateDiv.index();
        let rate = node.rate?;
        Some(if self.base_from_lane[slot][div] { rate.with_division(self.base[slot][div]) } else { rate })
    }

    /// `slot` のソースの、いまの刻みのつまみ (ノート起点のソースを、ボイスごとの時刻で評価する材料)。
    #[must_use]
    pub fn note_params(&self, slot: usize) -> NoteParams {
        self.params[slot]
    }

    /// 直近の刻みの出力 (unipolar 0..=1)。
    #[must_use]
    pub fn value(&self, slot: u16) -> f32 {
        self.value.get(usize::from(slot)).copied().unwrap_or(0.0)
    }

    /// 実効パラメータ (フォロワーの係数再計算に使う)。
    #[must_use]
    pub fn effective(&self, slot: u16, param: ModParam) -> f64 {
        self.eff
            .get(usize::from(slot))
            .map_or(0.0, |row| row[param.index()])
    }

    /// ソースの位相 (cycles)。積分するソースは**次の刻みの頭**、閉形式のソースは直近の刻みのもの。GUI のカーソルはこれを
    /// 読む (自前計算しない)。
    #[must_use]
    pub fn phase(&self, slot: u16) -> f64 {
        self.phase.get(usize::from(slot)).copied().unwrap_or(0.0)
    }

    /// envelope follower の出力を書き込む (engine ring が算出した `env`)。
    ///
    /// **`slot` は [`ModPlan`] の slot** — `Song::mod_sources` の位置ではない
    /// (plan はトポロジカル順に並べ替える)。engine は `plan.slot_of(source_id)` で
    /// 解決してから呼ぶこと。次の [`tick`] がこの値をそのままそのソースの出力にする。
    pub fn set_follower(&mut self, slot: u16, env: f32) {
        if let Some(v) = self.follower.get_mut(usize::from(slot)) {
            *v = env.clamp(0.0, 1.0);
        }
    }

    /// r.md #117: `Note` 起点のソースの **最新ノート** の起点を書く (global 落とし込み用。
    /// engine が刻みごとに写す、 `set_follower` と同じ契約)。
    /// `None` = 鳴ったノートが無い (開始値を出す)。
    pub fn set_note_anchor(&mut self, slot: u16, anchor: Option<NoteAnchor>) {
        if let Some(v) = self.note_anchor.get_mut(usize::from(slot)) {
            *v = anchor;
        }
    }

    /// この slot を評価する時刻。 `Note` は最新ノートの起点 (無ければ「今」 = 開始値)、
    /// それ以外は plan の anchor。
    #[must_use]
    pub fn time_for(&self, node: &ModNode, slot: usize, beat: f64, secs: f64) -> ModTime {
        if node.retrigger == RetriggerMode::Note {
            match self.note_anchor.get(slot).copied().flatten() {
                Some(a) => ModTime::at_note(beat, secs, a.beat, a.secs, a.release_secs),
                None => ModTime::at_note(beat, secs, beat, secs, None),
            }
        } else {
            ModTime { beat, secs, anchor_secs: node.anchor_secs, ..ModTime::default() }
        }
    }
}

/// r.md #117: ノートの起点 (note-on の拍 / 秒) と note-off の秒。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NoteAnchor {
    pub beat: f64,
    pub secs: f64,
    /// note-off の絶対秒 (`None` = 押している)。
    pub release_secs: Option<f64>,
}

/// 1 刻みで解けた (レーンと変調を入れた) 速さ。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Speed {
    /// 音符の長さ (段のレーンを入れたもの) と、どちらで走るか。
    rate: ModRate,
    /// Free の、変調前の周波数 (Hz のレーンを入れたもの)。
    hz: f64,
    /// 変調が掛ける倍率。
    mult: f64,
}

impl Speed {
    /// `beats` 拍 = `secs` 秒で進む周期の数。
    #[inline]
    fn cycles(&self, beats: f64, secs: f64) -> f64 {
        let base = match self.rate.mode {
            ModRateMode::Sync => beats / self.rate.period_beats(),
            ModRateMode::Free => secs * self.hz,
        };
        base * self.mult
    }
}

/// 1 刻みで解けた (レーンと変調を入れた) ソースのつまみ。ノート起点のソースは、面 ([`crate::mod_plane::ModTickPlane`]) が
/// 刻みごとに運び、鳴っているノートがそれぞれ自分の note-on からの時刻で [`Self::value`] を引く。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NoteParams {
    /// 速さの欄が無い種類は `None`。
    speed: Option<Speed>,
    knobs: GenParams,
}

impl NoteParams {
    /// `time` のノートの周期位置。位相は積分せず、**いまの速さ × ノートの頭からの時間** (途中で速さが動くと跳ぶ)。
    #[must_use]
    #[inline]
    pub fn cycles(&self, time: ModTime) -> f64 {
        let note = &RetriggerMode::Note;
        self.speed.map_or(0.0, |s| s.cycles(elapsed_beats(time, note), elapsed_secs(time, note)))
    }

    /// `time` のノートの値 (unipolar 0..=1)。
    #[must_use]
    #[inline]
    pub fn value(&self, kind: &ModSourceKind, time: ModTime) -> f32 {
        eval_generator(kind, self.knobs.at(self.cycles(time), time, &RetriggerMode::Note)).unwrap_or(0.0)
    }
}

/// 1 制御刻みを進める。**クロス変調の評価点はここ 1 つ**。
///
/// envelope follower の出力は事前に [`ModRuntime::set_follower`] で書いておく
/// (引数で渡さないのは、plan の slot 順と `Song::mod_sources` の順が違うため —
/// 呼び出し側に `plan.slot_of(id)` を通させて取り違えを構造的に防ぐ)。
/// 刻みが前の続きでなければ、位相は閉形式で張り直す (位相表で厳密に張り直すのは [`locate`])。
///
/// RT 安全: alloc / lock / I/O 無し。`ModSourceKind` を clone しない。
pub fn tick(
    plan: &ModPlan,
    rt: &mut ModRuntime,
    ctx: TickCtx,
    lane: impl Fn(u32, &AutomationTarget) -> Option<f64>,
) {
    if rt.value.len() != plan.nodes.len() {
        // install 漏れ (plan 差し替え直後)。RT では確保できないので何もしない。
        return;
    }
    for l in &plan.lanes {
        let plain = lane(l.owner, &l.target);
        match l.to {
            LaneSlot::Param { slot, param } => rt.set_base(plan, slot, param, plain),
            LaneSlot::Depth(i) => rt.set_depth_base(plan, i, plain),
        }
    }
    if ctx.tick_index != rt.next_tick {
        rt.phase.fill(f64::NAN);
    }
    seed_phases(plan, rt, ctx);
    // r.md #89 Q9: **深さの実効値**を刻みの先頭で解決する。
    //
    // 深さを動かすソースは、その深さが効く辺の下流にも居られる (深さの輪)。
    // だから深さは **1 刻み前の値** (`rt.prev`) から作る — 辺の評価順に依存せず、
    // 輪の 1 刻み遅延と同じ規則なので刻みが絶対位置に整列している限り決定論的。
    for (i, g) in plan.depth_groups.iter().enumerate() {
        let mut d = rt.depth_base[i];
        for e in &g.edges {
            let s = rt.prev[usize::from(e.src_slot)].clamp(0.0, 1.0);
            d += match e.polarity {
                Polarity::Unipolar => e.depth * s,
                Polarity::Bipolar => e.depth * (2.0 * s - 1.0),
            };
        }
        rt.depth[i] = d.clamp(-1.0, 1.0);
    }
    for (slot, node) in plan.nodes.iter().enumerate() {
        // --- 1. 入力辺を畳んで実効パラメータを出す ---
        let mut off = [0.0f32; MOD_PARAM_COUNT];
        for e in &node.in_edges {
            let s = if e.delayed {
                rt.prev[usize::from(e.src_slot)]
            } else {
                rt.value[usize::from(e.src_slot)]
            }
            .clamp(0.0, 1.0);
            // 深さが動く辺は刻みの実効値を使う (r.md #89 Q9)。
            let depth = match e.depth_group {
                Some(i) => rt.depth[usize::from(i)],
                None => e.depth,
            };
            off[e.param.index()] += match e.polarity {
                Polarity::Unipolar => depth * s,
                Polarity::Bipolar => depth * (2.0 * s - 1.0),
            };
        }
        let base = rt.base[slot];
        let mut eff = [0.0f64; MOD_PARAM_COUNT];
        for param in ModParam::ALL {
            let i = param.index();
            if param == ModParam::Rate {
                continue; // 下で tempo と一緒に解く。
            }
            eff[i] = apply_offset(param, base[i], off[i]);
        }

        // --- 2. 位相 / 周期位置 ---
        // `Rate` の base は tempo 依存なので毎刻み `base_hz` から求める。ただし
        // **automation lane が書いていればそちらが base** (レーンの plain 単位は Hz)。
        // これを見ないと `ModPlan::lanes` が Rate を集めても評価に効かない。
        let rate = rt.rate_now(node, slot);
        let base_hz = if rt.base_from_lane[slot][ModParam::Rate.index()] {
            rt.base[slot][ModParam::Rate.index()]
        } else {
            rate.map_or(0.0, |r| r.base_hz(ctx.bpm))
        };
        let hz_eff = if off[ModParam::Rate.index()] == 0.0 {
            base_hz
        } else {
            apply_offset(ModParam::Rate, base_hz, off[ModParam::Rate.index()])
        };
        eff[ModParam::Rate.index()] = hz_eff;

        let time = rt.time_for(node, slot, ctx.beat, ctx.secs);
        let speed = rate.map(|rate| Speed { rate, hz: base_hz, mult: if base_hz > 0.0 { hz_eff / base_hz } else { 1.0 } });
        let cp = match (speed, node.tier) {
            (Some(speed), ModTier::Closed) => {
                rt.phase[slot] = speed.cycles(elapsed_beats(time, &node.retrigger), elapsed_secs(time, &node.retrigger));
                rt.phase[slot]
            }
            (Some(speed), _) => {
                // 位相は瞬時周波数の積分。未変調なら閉形式と telescoping で一致する。
                let p = rt.phase[slot];
                rt.phase[slot] = p + speed.cycles(ctx.dt_beats, ctx.dt_secs);
                p
            }
            (None, _) => {
                rt.phase[slot] = 0.0;
                0.0
            }
        };
        rt.heads[slot] = (cp, rt.prev[slot]);

        // --- 3. 出力 ---
        let v = match &node.kind {
            ModSourceKind::EnvelopeFollower { .. } => {
                rt.follower[slot]
            }
            kind => {
                let knobs = GenParams {
                    lfo_phase: eff[ModParam::LfoPhase.index()] as f32,
                    pulse_width: eff[ModParam::LfoPulseWidth.index()] as f32,
                    lfo_shape_amt: eff[ModParam::LfoShapeAmt.index()] as f32,
                    lfo_jitter: eff[ModParam::LfoJitter.index()] as f32,
                    lfo_smooth: eff[ModParam::LfoSmooth.index()] as f32,
                    random_smooth: eff[ModParam::RandomSmooth.index()] as f32,
                    steps_slew: eff[ModParam::StepsSlew.index()] as f32,
                    adsr: [
                        eff[ModParam::AdsrAttack.index()] as f32,
                        eff[ModParam::AdsrDecay.index()] as f32,
                        eff[ModParam::AdsrSustain.index()] as f32,
                        eff[ModParam::AdsrRelease.index()] as f32,
                    ],
                    ..GenParams::default()
                };
                rt.params[slot] = NoteParams { speed, knobs };
                eval_generator(kind, knobs.at(cp, time, &node.retrigger)).unwrap_or(0.0)
            }
        };
        rt.value[slot] = v;
        rt.eff[slot] = eff;
    }
    rt.prev.copy_from_slice(&rt.value);
    rt.next_tick = ctx.tick_index + 1;
}

/// 正規化領域で `off` を足してから plain へ戻す (値域の SSoT は `mod_param_range`)。
#[inline]
fn apply_offset(param: ModParam, base: f64, off: f32) -> f64 {
    if off == 0.0 {
        return base;
    }
    let range = mod_param_range(param);
    range.from_norm(range.to_norm(base) + f64::from(off))
}

/// まだ位相の決まっていない (`NaN`) ソースを、閉形式でシードする (Surge の `attackFrom` と同じ)。
///
/// [`ModTier::Integrated`] は表が届くまでの近似 ([`locate`] が厳密に張り直す)。[`ModTier::Audio`] は音に依存する鎖なので
/// 「再生を始めた位置で位相が変わる」— これは仕様 (r.md #89 Q7)。
fn seed_phases(plan: &ModPlan, rt: &mut ModRuntime, ctx: TickCtx) {
    for (slot, node) in plan.nodes.iter().enumerate() {
        if node.tier == ModTier::Closed || !rt.phase[slot].is_nan() {
            continue;
        }
        let Some(rate) = rt.rate_now(node, slot) else { continue };
        rt.phase[slot] = cycle_pos(&rate, rt.time_for(node, slot, ctx.beat, ctx.secs), &node.retrigger);
    }
}


/// **刻みごとの transport を進める規則の SSoT。**
///
/// engine / export / [`ModPhaseTable::build`] / [`locate`] が全部この 1 本を踏む。
/// 踏まないと表と実演奏の位相がずれる (浮動小数の丸めまで一致させる必要がある)。
///
/// - `secs` は刻み番号からの **積** (`tick * dt_secs`)。engine の
///   `playhead / sample_rate` と厳密に一致する (playhead は刻みの倍数)。
/// - `beat` は **累算**。テンポオートメーション + テンポ変調に追従させるため。
/// - `bpm` は次の刻みのテンポ (`SongTempo` カーブ + その変調。変調は 1 刻み前の値)。
#[must_use]
pub fn next_mark(
    tempo: TempoSource<'_>,
    plan: &ModPlan,
    rt: &ModRuntime,
    mark: PhaseMark,
    tick_index: i64,
    dt_secs: f64,
) -> PhaseMark {
    let beat = mark.beat + dt_secs * mark.bpm / 60.0;
    let base = f64::from(tempo.base_at(beat));
    let bpm = crate::automation::apply_modulation_over(
        &AutomationTarget::SongTempo,
        base,
        tempo.routings.iter(),
        |r| plan.slot_of(r.source_id).map(|s| rt.value(s)),
        |r| plan.depth_group_of(r.id).and_then(|g| rt.depth_at(usize::from(g))).unwrap_or(r.depth),
    )
    .max(1.0);
    PhaseMark { beat, secs: (tick_index + 1) as f64 * dt_secs, bpm }
}

/// テンポを決めるもの (テンポ lane とテンポ宛の変調)。刻みごとの [`next_mark`] が `song_lanes` /
/// `song_mod_routings` を探さないように、song 側の置き場の索引から 1 度だけ解く。
#[derive(Debug, Clone, Copy)]
pub struct TempoSource<'a> {
    song: &'a Song,
    lane: Option<crate::song_index::LaneView<'a>>,
    routings: crate::song_index::TargetRoutings<'a>,
}

impl<'a> TempoSource<'a> {
    /// `store` は `song` の song 側の置き場 ([`crate::song_index::SongIndex::song_store`])。
    #[must_use]
    pub fn new(song: &'a Song, store: crate::song_index::ParamStore<'a>) -> Self {
        Self {
            song,
            lane: store.enabled_lane(&AutomationTarget::SongTempo),
            routings: store.routings_for(&AutomationTarget::SongTempo),
        }
    }

    /// 変調前のテンポ ([`crate::automation::evaluate_song_tempo`] と同じ規則)。
    #[must_use]
    pub fn base_at(self, beat: f64) -> f32 {
        crate::automation::song_tempo_in_clip(self.song, self.lane.map(|v| (v.lane, v.arrangement_clip(beat))), beat)
    }
}

/// `from_tick`..`to_tick` を [`next_mark`] の規則で回す共有ループ。レーンはアレンジの線で引く (ランチャーのセルは曲の
/// 位置では決まらない)。`on_breakpoint` は breakpoint の刻みで、その刻みを評価する **前**に呼ばれる。
fn walk(
    plan: &ModPlan,
    rt: &mut ModRuntime,
    (song, index): (&Song, &SongIndex),
    dt_secs: f64,
    mut mark: PhaseMark,
    ticks: std::ops::Range<i64>,
    mut on_breakpoint: impl FnMut(&ModRuntime, PhaseMark),
) -> PhaseMark {
    let tempo = TempoSource::new(song, index.song_store(song));
    for k in ticks {
        if k % MOD_PHASE_BREAKPOINT_TICKS == 0 {
            on_breakpoint(rt, mark);
        }
        let dt_beats = dt_secs * mark.bpm / 60.0;
        // follower は音に依存するので replay では 0 にする — **表もそう焼いている**。
        // ライブ走行中の生 env を引きずると、locate の replay が表と別のテンポ
        // (`SongTempo` の変調経由) を踏んで、breakpoint からの前進が表と一致しなくなる。
        // Audio tier はこのあと閉形式でシードし直すので影響しない。ノートの起点も同じ (鳴ったノートに依る)。
        rt.follower.fill(0.0);
        rt.note_anchor.fill(None);
        tick(
            plan,
            rt,
            TickCtx {
                beat: mark.beat,
                secs: mark.secs,
                bpm: mark.bpm,
                dt_beats,
                dt_secs,
                tick_index: k,
            },
            |owner, target| {
                Some(index.store(song, index.store_at(owner)?).enabled_lane(target)?.arrangement_value(&song.clip_contents, mark.beat))
            },
        );
        mark = next_mark(tempo, plan, rt, mark, k, dt_secs);
    }
    mark
}

/// [`locate`] が、音に依るソース ([`ModTier::Audio`]) の位相をどうするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reseed {
    /// 再生位置が変わった: 閉形式でシードし直す。
    All,
    /// 再生はそのまま続いていて、位相表だけが届いた: いまの位相のまま (シードし直すと音が跳ぶ)。表のとおりに鳴って
    /// いないソース ([`ModRuntime::detach`]) も同じ。
    Keep,
}

/// **locate (シーク / ループ折返し / 再生開始 / 位相表の到着) で位相を張り直す唯一の口。**
///
/// [`ModTier::Integrated`] は表の breakpoint から **同じ漸化式で** `target_tick` まで
/// 再生し直す。表の構築と同一の刻み・順序・f64 加算を踏むので、曲頭から通しで再生した
/// ときと **厳密に一致**する (「どこから再生しても同じ位相」が近似でなく成立する)。
/// 前進は高々 [`MOD_PHASE_BREAKPOINT_TICKS`] 刻みで有界。
///
/// 表が無い / 別の計画の表 / 範囲外 / 積分が不要なら、次の [`tick`] が閉形式でシードするよう印だけ付ける。
///
/// `index` は `song` と同じ snapshot の索引、`plan` もその `song` から作ったもの。
#[allow(clippy::too_many_arguments)]
pub fn locate(
    plan: &ModPlan,
    rt: &mut ModRuntime,
    table: Option<&ModPhaseTable>,
    song: &Song,
    index: &SongIndex,
    sample_rate: u32,
    target_tick: i64,
    reseed: Reseed,
) {
    let usable = plan.needs_table() && rt.value.len() == plan.nodes.len();
    let table = table.filter(|t| usable && t.generation == plan.generation);
    let Some((table, (b, mark))) = table.and_then(|t| Some((t, t.mark_at(target_tick)?))) else {
        // 続きを走っているなら、いまの位相のまま。
        if reseed == Reseed::All {
            rt.next_tick = i64::MIN;
        }
        return;
    };
    for (kept, now) in rt.kept.iter_mut().zip(rt.phase.iter().zip(&rt.prev)) {
        *kept = (*now.0, *now.1);
    }
    for (slot, node) in plan.nodes.iter().enumerate() {
        if node.tier == ModTier::Integrated
            && let Some(p) = table.phase_at(slot, target_tick)
        {
            rt.phase[slot] = p;
        }
    }
    // 輪 (`ModEdge::delayed`) は「1 刻み前の値」を読む。位相だけ戻して replay を
    // 始めると、replay 1 刻み目の遅延辺が 0 か前回再生の残骸を読み、そこで入った
    // 誤差が積分器に残って輪で増幅される。位相と同じ格子で焼いた値を一緒に戻す。
    if let Some(prev) = table.prev_at(target_tick)
        && prev.len() == rt.prev.len()
    {
        rt.prev.copy_from_slice(prev);
    }
    let dt_secs = f64::from(MOD_TICK_FRAMES) / f64::from(sample_rate.max(1));
    let start = b as i64 * MOD_PHASE_BREAKPOINT_TICKS;
    rt.next_tick = start;
    let end = walk(plan, rt, (song, index), dt_secs, mark, start..target_tick, |_, _| {});
    let (beat, secs) = (end.beat, end.secs);
    // Audio tier は replay で再現できない (音に依存する)。
    for (slot, node) in plan.nodes.iter().enumerate() {
        let audio = node.tier == ModTier::Audio;
        match (reseed, rt.rate_now(node, slot)) {
            (Reseed::Keep, _) => rt.keep_detached(slot, audio),
            (Reseed::All, Some(rate)) if audio => {
                rt.phase[slot] = cycle_pos(&rate, rt.time_for(node, slot, beat, secs), &node.retrigger);
            }
            _ => {}
        }
    }
    rt.next_tick = target_tick;
}

// =====================================================================
// ModPhaseTable — 位置依存にしないための位相表
// =====================================================================

/// [`ModTier::Integrated`] のソースの位相を **breakpoint ごとに**焼いた表。
/// `tempo_map.rs` と同型 (off-thread build / lookup は alloc・lock 無し)。
///
/// breakpoint が必ず制御刻みに乗る ([`MOD_PHASE_BREAKPOINT_TICKS`] の倍数) ので、
/// breakpoint から前進した和は曲頭からの和と **厳密に一致**する。よって
/// 「どこから再生しても同じ位相」が近似でなく成立する。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModPhaseTable {
    /// `phases[slot][b]` = breakpoint b (= tick `b * MOD_PHASE_BREAKPOINT_TICKS`) の位相。
    /// `Closed` / `Audio` の slot は空 `Vec`。
    phases: Vec<Vec<f64>>,
    /// breakpoint 時点の **1 刻み前の出力** (= その刻みの [`ModRuntime::prev`])。
    ///
    /// 輪 (`ModEdge::delayed`) は `rt.prev` を読むので、位相だけ戻して replay を
    /// 始めると **replay 1 刻み目の遅延辺が 0 か前回再生の残骸を読む**。そこで入った
    /// 誤差は積分器に残り、輪で増幅されて成長する (実測: 1/4 sync・depth 0.2 の
    /// 相互 rate 変調で tick 4000 のとき 0.015 周期)。位相と同じ格子で焼いて
    /// [`locate`] が一緒に戻すことで、通し再生と厳密に一致させる。
    ///
    /// `[breakpoint][slot]` の並び (slot 数は plan 全体ぶん — 遅延辺の src は
    /// `Closed` tier のこともあるので Integrated だけでは足りない)。
    prevs: Vec<Vec<f32>>,
    /// breakpoint での transport 状態 (再現 walk の起点)。`phases` と同じ長さ。
    marks: Vec<PhaseMark>,
    /// 表を張った計画の世代 ([`ModPlan::generation`])。slot の並びも速さも計画ごとに違うので、同じ計画にしか使わない。
    pub generation: u64,
}

/// breakpoint 時点の transport 状態。ここから同じ漸化式で前進すれば
/// 曲頭からの通しと **厳密に一致**する。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PhaseMark {
    pub beat: f64,
    pub secs: f64,
    pub bpm: f64,
}

impl PhaseMark {
    /// 曲頭。
    fn song_head(song: &Song, index: &SongIndex) -> Self {
        let bpm = f64::from(TempoSource::new(song, index.song_store(song)).base_at(0.0)).max(1.0);
        Self { beat: 0.0, secs: 0.0, bpm }
    }
}

/// [`ModPhaseTable::build`] の材料 (曲の長さの他の全部)。**表はこれだけから張る**ので、前と同じなら張り直しても同じになる。
#[derive(Debug, Clone, PartialEq)]
pub struct PhaseInputs {
    /// 計画の世代。
    generation: u64,
    sample_rate: u32,
    /// 曲のうち、テンポと、計画が引くレーンだけ (トラックは計画が引く順)。
    song: Song,
}

impl PhaseInputs {
    /// `plan` は `song` から作った計画。
    #[must_use]
    pub fn of(plan: &ModPlan, song: &Song, sample_rate: u32) -> Self {
        let mut kept = Song { bpm: song.bpm, ..Song::default() };
        kept.song_mod_routings = song.song_mod_routings.iter().filter(|r| r.target == AutomationTarget::SongTempo).cloned().collect();
        let tempo = std::iter::once((MASTER_TRACK_ID, &AutomationTarget::SongTempo));
        for (owner, target) in tempo.chain(plan.lanes.iter().map(|l| (l.owner, &l.target))) {
            let lanes = song.param_stores(owner).map_or(&[][..], |(lanes, _)| lanes);
            let Some(lane) = lanes.iter().find(|l| l.enabled && l.target == *target) else { continue };
            let curves = lane.clips.iter().filter_map(|c| Some((c.content_id, song.clip_contents.get(&c.content_id)?.clone())));
            kept.clip_contents.extend(curves);
            // 名前や色は線に関わらない (比べると、色を変えただけで張り直す)。
            let line = |c: &AutomationClip| AutomationClip { id: 0, name: String::new(), color: None, ..c.clone() };
            let clips = lane.clips.iter().map(line).collect();
            let lane = AutomationLane { clips, ..AutomationLane::new(target.clone(), lane.default_value) };
            if owner == MASTER_TRACK_ID {
                kept.song_lanes.push(lane);
                continue;
            }
            let at = kept.tracks.iter().position(|t| t.id == owner).unwrap_or_else(|| {
                kept.tracks.push(Track { id: owner, ..Track::default() });
                kept.tracks.len() - 1
            });
            kept.tracks[at].automation_lanes.push(lane);
        }
        Self { generation: plan.generation, sample_rate, song: kept }
    }
}

impl ModPhaseTable {
    /// **off-thread で**曲頭から刻みループを再生して表を張る。
    ///
    /// engine と **同じ刻み・同じ順序・同じ f64 加算**を踏むので、breakpoint から
    /// 前進した位相は曲頭からの通しと厳密に一致する。テンポは engine と同じく
    /// `SongTempo` カーブ + その変調で毎刻み解く (変調は前の刻みの値を使う —
    /// engine の 1 刻み lag と同じ規則)。
    ///
    /// [`ModTier::Audio`] の slot は音に依存するので表を張らない (空 `Vec`)。
    /// 積分が要る slot が無い / 曲が [`MOD_PHASE_TABLE_MAX_SECS`] を超える場合は空表。
    #[must_use]
    pub fn build(plan: &ModPlan, inputs: &PhaseInputs, length_secs: f64) -> Self {
        let (song, index, sample_rate) = (&inputs.song, &SongIndex::build(&inputs.song), inputs.sample_rate);
        let n = plan.nodes.len();
        let mut phases: Vec<Vec<f64>> = vec![Vec::new(); n];
        let mut prevs: Vec<Vec<f32>> = Vec::new();
        let mut marks: Vec<PhaseMark> = Vec::new();
        let integrated: Vec<bool> =
            plan.nodes.iter().map(|x| x.tier == ModTier::Integrated).collect();
        if sample_rate == 0
            || !plan.needs_table()
            || !length_secs.is_finite()
            || length_secs <= 0.0
            || length_secs > MOD_PHASE_TABLE_MAX_SECS
        {
            return Self { phases, prevs, marks, generation: plan.generation };
        }
        let sr = f64::from(sample_rate);
        let dt_secs = f64::from(MOD_TICK_FRAMES) / sr;
        let total_ticks = (length_secs / dt_secs).ceil() as i64 + 1;
        let n_breakpoints = usize::try_from(total_ticks / MOD_PHASE_BREAKPOINT_TICKS + 1)
            .unwrap_or(0);
        for (slot, on) in integrated.iter().enumerate() {
            if *on {
                phases[slot] = Vec::with_capacity(n_breakpoints);
            }
        }
        prevs.reserve(n_breakpoints);
        let mut rt = ModRuntime::default();
        rt.install(plan);
        let head = PhaseMark::song_head(song, index);
        // 曲頭の位相 (起点が拍のソースは 0 とは限らない)。
        seed_phases(plan, &mut rt, TickCtx { beat: head.beat, secs: head.secs, bpm: head.bpm, ..TickCtx::default() });
        rt.next_tick = 0;
        walk(plan, &mut rt, (song, index), dt_secs, head, 0..total_ticks, |rt, mark| {
            for (slot, on) in integrated.iter().enumerate() {
                if *on {
                    phases[slot].push(rt.phase(u16::try_from(slot).unwrap_or(u16::MAX)));
                }
            }
            // 遅延辺が読む「1 刻み前の値」。この callback は刻み `k` を評価する **前**に
            // 呼ばれるので、`rt.prev` はちょうど刻み `k-1` の出力になっている。
            prevs.push(rt.prev.clone());
            marks.push(mark);
        });
        Self { phases, prevs, marks, generation: plan.generation }
    }

    /// `tick_index` 以下の直近 breakpoint の index と transport 状態。
    #[must_use]
    pub fn mark_at(&self, tick_index: i64) -> Option<(usize, PhaseMark)> {
        if tick_index < 0 {
            return None;
        }
        let b = usize::try_from(tick_index / MOD_PHASE_BREAKPOINT_TICKS).ok()?;
        self.marks.get(b).map(|m| (b, *m))
    }

    /// `tick_index` 以下の直近 breakpoint の位相。表の範囲外は `None`
    /// (= 呼び出し側が閉形式シードに倒す)。
    ///
    /// **breakpoint そのものの値**を返す。刻みの端数ぶんの前進は engine が
    /// 通常の `tick` で進める (同じ格子点を踏むので厳密一致)。
    #[must_use]
    pub fn phase_at(&self, slot: usize, tick_index: i64) -> Option<f64> {
        if tick_index < 0 {
            return None;
        }
        let b = usize::try_from(tick_index / MOD_PHASE_BREAKPOINT_TICKS).ok()?;
        self.phases.get(slot)?.get(b).copied()
    }

    /// `tick_index` 以下の直近 breakpoint 時点の「1 刻み前の出力」(遅延辺が読む値)。
    #[must_use]
    pub fn prev_at(&self, tick_index: i64) -> Option<&[f32]> {
        if tick_index < 0 {
            return None;
        }
        let b = usize::try_from(tick_index / MOD_PHASE_BREAKPOINT_TICKS).ok()?;
        self.prevs.get(b).map(Vec::as_slice)
    }

    /// 表が張られている slot か。
    #[must_use]
    pub fn covers(&self, slot: usize) -> bool {
        self.phases.get(slot).is_some_and(|v| !v.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LfoConfig, LfoShape, ModRouting, ModSourceKind, Track};

    fn lfo_source(id: u32, rate: ModRate) -> ModSource {
        ModSource {
            id,
            owner_track_id: 1,
            color: [0.0; 3],
            kind: ModSourceKind::Lfo(LfoConfig {
                shape: LfoShape::SawUp,
                rate,
                phase: 0.0,
                retrigger: RetriggerMode::FreeRun,
                ..LfoConfig::default()
            }),
            enabled: true,
        }
    }

    fn song_with(sources: Vec<ModSource>, routings: Vec<ModRouting>) -> Song {
        Song {
            tracks: vec![Track { id: 1, mod_routings: routings, ..Default::default() }],
            mod_sources: sources,
            ..Default::default()
        }
    }

    fn quarter() -> ModRate {
        ModRate::default()
    }

    fn ctx_at(tick: i64, bpm: f64, sr: f64) -> TickCtx {
        let dt_secs = f64::from(MOD_TICK_FRAMES) / sr;
        let dt_beats = dt_secs * bpm / 60.0;
        TickCtx {
            beat: tick as f64 * dt_beats,
            secs: tick as f64 * dt_secs,
            bpm,
            dt_beats,
            dt_secs,
            tick_index: tick,
        }
    }

    /// 設計正本 §8-1: **未変調の rate は閉形式と bit 一致する**。
    /// 既存曲の音を 1 サンプルも変えないことの担保。
    #[test]
    fn 未変調のrateは閉形式とbit一致する() {
        for rate in [
            quarter(),
            ModRate { mode: ModRateMode::Free, hz: 3.0, ..ModRate::default() },
        ] {
            let song = song_with(vec![lfo_source(1, rate)], vec![]);
            let plan = build_plan(&song, 1, |_| 0.0);
            assert_eq!(plan.nodes[0].tier, ModTier::Closed, "未変調は Closed tier");
            let mut rt = ModRuntime::default();
            rt.install(&plan);
            for k in [0i64, 1, 17, 1000] {
                let ctx = ctx_at(k, 120.0, 48_000.0);
                tick(&plan, &mut rt, ctx, |_, _| None);
                let closed = crate::modulators::generator_scalar(
                    &plan.nodes[0].kind,
                    ModTime::new(ctx.beat, ctx.secs),
                )
                .unwrap();
                assert_eq!(rt.value(0), closed, "rate={rate:?} tick={k}");
            }
        }
    }

    /// 3 ノードの輪 (1→2→3→1) で **中間ノードにも** ⟳ 印が立ち、輪の外側
    /// (輪の下流にぶら下がっているだけ) には立たないこと。
    #[test]
    fn 輪の中間ノードにも印が立つ() {
        let edge = |id, from, to| ModRouting {
            id,
            target: AutomationTarget::ModSourceParam { source_id: to, param: ModParam::Rate },
            source_id: from,
            depth: 0.2,
            polarity: Polarity::Bipolar,
            enabled: true,
        };
        let song = song_with(
            vec![
                lfo_source(1, quarter()),
                lfo_source(2, quarter()),
                lfo_source(3, quarter()),
                // 輪の外側に 1 本ぶら下げる (こちらには印が立たないこと)。
                lfo_source(4, quarter()),
            ],
            vec![edge(1, 1, 2), edge(2, 2, 3), edge(3, 3, 1), edge(4, 3, 4)],
        );
        let plan = build_plan(&song, 1, |_| 0.0);
        for id in [1u32, 2, 3] {
            let slot = plan.slot_of(id).unwrap();
            assert!(plan.nodes[usize::from(slot)].in_cycle, "id={id} は輪の一部");
        }
        let outside = plan.slot_of(4).unwrap();
        assert!(
            !plan.nodes[usize::from(outside)].in_cycle,
            "輪の下流にぶら下がっているだけのノードには印を立てない"
        );
    }

    /// r.md #115: バイパス中の source は計画に載らず (slot 無し)、 バイパス中の routing は辺に
    /// ならない。 輪もバイパスした側で切れる (= 残った側は in_cycle でない)。
    #[test]
    fn バイパスしたsourceとroutingは計画から外れる() {
        let edge = |id: u32, from: u32, to: u32, enabled: bool| ModRouting {
            id,
            target: AutomationTarget::ModSourceParam { source_id: to, param: ModParam::Rate },
            source_id: from,
            depth: 0.2,
            polarity: Polarity::Bipolar,
            enabled,
        };
        // 1 ⇄ 2 の輪。 routing 2 (2 → 1) をバイパスすると輪でなくなり、 1 の rate 辺が消える。
        let song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter())],
            vec![edge(1, 1, 2, true), edge(2, 2, 1, false)],
        );
        let plan = build_plan(&song, 1, |_| 0.0);
        assert_eq!(plan.nodes.len(), 2);
        assert!(plan.nodes.iter().all(|n| !n.in_cycle), "バイパスで輪が開く");
        let n1 = &plan.nodes[usize::from(plan.slot_of(1).unwrap())];
        let n2 = &plan.nodes[usize::from(plan.slot_of(2).unwrap())];
        assert!(n1.in_edges.is_empty(), "2 → 1 はバイパス中");
        assert_eq!(n2.in_edges.len(), 1, "1 → 2 は生きている");

        // source 1 をバイパス: 計画から消え、 1 を source にする辺も消える。
        let mut song = song;
        song.mod_sources[0].enabled = false;
        let plan = build_plan(&song, 2, |_| 0.0);
        assert_eq!(plan.slot_of(1), None, "バイパス中の source は slot を持たない");
        let n2 = &plan.nodes[usize::from(plan.slot_of(2).unwrap())];
        assert!(n2.in_edges.is_empty(), "バイパス中の source からの辺は無い");
        assert_eq!(n2.tier, ModTier::Closed, "rate 変調が消えたので閉形式");
    }

    /// 設計正本 §8-3: 輪は back-edge が 1 刻み遅延で開き、両端に `in_cycle` が立つ。
    /// 同じ刻み列を 2 回回して bit 一致すること (決定論)。
    #[test]
    fn 輪はback_edgeが1刻み遅延で開き決定論的() {
        let song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter())],
            vec![
                ModRouting {
                    id: 1,
                    target: AutomationTarget::ModSourceParam {
                        source_id: 2,
                        param: ModParam::Rate,
                    },
                    source_id: 1,
                    depth: 0.2,
                    polarity: Polarity::Bipolar,
                    enabled: true,
                },
                ModRouting {
                    id: 2,
                    target: AutomationTarget::ModSourceParam {
                        source_id: 1,
                        param: ModParam::Rate,
                    },
                    source_id: 2,
                    depth: 0.2,
                    polarity: Polarity::Bipolar,
                    enabled: true,
                },
            ],
        );
        let plan = build_plan(&song, 1, |_| 0.0);
        assert!(plan.nodes.iter().all(|n| n.in_cycle), "輪の両端に印が立つ");
        assert_eq!(
            plan.nodes.iter().flat_map(|n| n.in_edges.iter()).filter(|e| e.delayed).count(),
            1,
            "輪は 1 箇所だけ遅延で開く"
        );
        let run = || {
            let mut rt = ModRuntime::default();
            rt.install(&plan);
            let mut out = Vec::new();
            for k in 0..64 {
                tick(&plan, &mut rt, ctx_at(k, 120.0, 48_000.0), |_, _| None);
                out.push((rt.value(0), rt.value(1)));
            }
            out
        };
        assert_eq!(run(), run(), "同じ刻み列は bit 一致");
    }

    /// r.md #89 Q9: **変調 1 本の深さ**を別のモジュレーターで動かせること。
    ///
    /// 深さは plan 構築時の静止値ではなく刻みごとの実効値で効く。ここが繋がって
    /// いないと routing もレーンも保存されるのに深さは永久に動かない
    /// (設計正本が `accepts_launcher_cells` の教訓として禁じている
    /// 「保存はされるのに永久に効かない」)。
    #[test]
    fn 変調の深さを別のモジュレーターで動かせる() {
        // #1 が #2 の φ を深さ 0.5 で変調し、その **深さ** を #3 が動かす。
        let song = song_with(
            vec![
                lfo_source(1, quarter()),
                lfo_source(2, quarter()),
                lfo_source(3, quarter()),
            ],
            vec![
                ModRouting {
                    id: 10,
                    target: AutomationTarget::ModSourceParam {
                        source_id: 2,
                        param: ModParam::LfoPhase,
                    },
                    source_id: 1,
                    depth: 0.5,
                    polarity: Polarity::Unipolar,
                    enabled: true,
                },
                ModRouting {
                    id: 11,
                    target: AutomationTarget::ModRoutingDepth { routing_id: 10 },
                    source_id: 3,
                    depth: -0.5,
                    polarity: Polarity::Unipolar,
                    enabled: true,
                },
            ],
        );
        let plan = build_plan(&song, 1, |_| 0.0);
        assert_eq!(plan.depth_groups.len(), 1, "深さが動く変調を 1 本拾う");
        assert_eq!(plan.depth_groups[0].routing_id, 10);
        let slot2 = plan.slot_of(2).unwrap();
        let mut rt = ModRuntime::default();
        rt.install(&plan);
        // 実効深さが刻みごとに動く (= 0.5 に張り付かない)。
        let mut seen: Vec<f32> = Vec::new();
        for k in 0..64 {
            tick(&plan, &mut rt, ctx_at(k, 120.0, 48_000.0), |_, _| None);
            seen.push(rt.depth_at(usize::from(plan.depth_group_of(10).unwrap())).unwrap());
        }
        assert!(
            seen.iter().any(|d| (*d - 0.5).abs() > 1e-6),
            "深さが静止したままなら Q9 は成立していない: {seen:?}"
        );
        // 深さが動いた結果、変調先の出力も静止値のときと違う値になる。
        let mut flat = song.clone();
        flat.tracks[0].mod_routings.retain(|r| r.id != 11);
        let flat_plan = build_plan(&flat, 1, |_| 0.0);
        let mut flat_rt = ModRuntime::default();
        flat_rt.install(&flat_plan);
        let flat_slot2 = flat_plan.slot_of(2).unwrap();
        let mut differed = false;
        for k in 0..64 {
            tick(&plan, &mut rt, ctx_at(k, 120.0, 48_000.0), |_, _| None);
            tick(&flat_plan, &mut flat_rt, ctx_at(k, 120.0, 48_000.0), |_, _| None);
            if (rt.value(slot2) - flat_rt.value(flat_slot2)).abs() > 1e-6 {
                differed = true;
            }
        }
        assert!(differed, "深さの変調が変調先の出力に届いていない");
    }

    /// tier は **位相が何に依存するか**だけで決まること。
    ///
    /// レビューで確定した 3 つの取り違えを固定する:
    /// - rate と無関係な param (φ) に follower を挿しただけで `Audio` に落ちる
    ///   (= 表で厳密一致できるはずの構成が seek で飛び、誤った「位置依存」バッジが出る)。
    /// - `ModParam::Rate` の automation lane を数えないので `Closed` のまま
    ///   (= レーンで速さを描くと閉形式評価に倒れて位相が跳ぶ)。
    /// - テンポ自体が音で動く曲を数えないので `Integrated` のまま
    ///   (= 表はフォロワー 0 で焼くので実演奏と食い違う)。
    #[test]
    fn tierは位相が何に依存するかだけで決まる() {
        let follower = |id: u32| ModSource {
            id,
            owner_track_id: 1,
            color: [0.0; 3],
            kind: ModSourceKind::EnvelopeFollower {
                tap: Some(crate::model::AudioTap::post_fader(1)),
                follower: crate::model::FollowerConfig::default(),
            },
            enabled: true,
        };
        let edge = |id: u32, from: u32, to: u32, param: ModParam| ModRouting {
            id,
            target: AutomationTarget::ModSourceParam { source_id: to, param },
            source_id: from,
            depth: 0.3,
            polarity: Polarity::Bipolar,
            enabled: true,
        };
        let tier_of = |song: &Song, id: u32| {
            let plan = build_plan(song, 1, |_| 0.0);
            let slot = plan.slot_of(id).unwrap();
            plan.nodes[usize::from(slot)].tier
        };

        // 1) rate を純 LFO が変調 + φ を follower が変調 → 位相の鎖は clean なので Integrated。
        let song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter()), follower(3)],
            vec![
                edge(1, 1, 2, ModParam::Rate),
                edge(2, 3, 2, ModParam::LfoPhase),
            ],
        );
        assert_eq!(tier_of(&song, 2), ModTier::Integrated, "φ の follower は位相に無関係");

        // 2) rate の鎖に follower が居る → Audio。
        let song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter()), follower(3)],
            vec![
                edge(1, 3, 1, ModParam::LfoPhase),
                edge(2, 1, 2, ModParam::Rate),
            ],
        );
        assert_eq!(tier_of(&song, 2), ModTier::Audio, "rate の上流に follower");

        // 2') rate の変調の**深さ**を follower が動かす → これも Audio。
        let mut song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter()), follower(3)],
            vec![edge(1, 1, 2, ModParam::Rate)],
        );
        song.tracks[0].mod_routings.push(ModRouting {
            target: AutomationTarget::ModRoutingDepth { routing_id: 1 },
            ..edge(2, 3, 1, ModParam::Rate)
        });
        assert_eq!(tier_of(&song, 2), ModTier::Audio, "rate の変調の深さが音で動く");

        // 2'') rate を動かすソースがノートごとに走る → 鳴ったノートに依るので Audio。
        let mut song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter())],
            vec![edge(1, 1, 2, ModParam::Rate)],
        );
        let ModSourceKind::Lfo(c) = &mut song.mod_sources[0].kind else { panic!("LFO") };
        c.retrigger = RetriggerMode::Note;
        assert_eq!(tier_of(&song, 2), ModTier::Audio, "rate の上流にノート起点");

        // 3) 変調は無いが `Rate` の automation lane がある → Closed ではない。
        let hz = ModRate { mode: ModRateMode::Free, ..quarter() };
        let mut song = song_with(vec![lfo_source(1, hz)], vec![]);
        song.tracks[0].automation_lanes.push(crate::model::AutomationLane::new(
            AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate },
            2.0,
        ));
        assert_eq!(tier_of(&song, 1), ModTier::Integrated, "レーンで速さが動く");
        // 無効なレーンは無いのと同じ = つまみの速さで走る。
        song.tracks[0].automation_lanes[0].enabled = false;
        let plan = build_plan(&song, 1, |_| 0.0);
        assert_eq!((plan.nodes[0].tier, plan.lanes.len()), (ModTier::Closed, 0), "無効なレーン");

        // 4) テンポ自体が音で動く → 表で再現できないので Audio。
        let mut song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter()), follower(3)],
            vec![edge(1, 1, 2, ModParam::Rate)],
        );
        song.song_mod_routings.push(ModRouting {
            id: 9,
            target: AutomationTarget::SongTempo,
            source_id: 3,
            depth: 0.2,
            polarity: Polarity::Unipolar,
            enabled: true,
        });
        assert_eq!(tier_of(&song, 2), ModTier::Audio, "テンポが音で動く曲は表を使えない");
        // 拍を読まない (Hz で走る) ソースどうしなら、テンポが動いても位相は変わらない。
        for source in &mut song.mod_sources[..2] {
            let ModSourceKind::Lfo(c) = &mut source.kind else { panic!("LFO") };
            c.rate.mode = ModRateMode::Free;
        }
        assert_eq!(tier_of(&song, 2), ModTier::Integrated, "Hz の LFO はテンポに依らない");
    }

    /// **輪があっても** locate が通し再生と厳密に一致すること。
    ///
    /// 輪の遅延辺は `ModRuntime::prev` (1 刻み前の出力) を読む。位相だけ表から戻して
    /// replay を始めると replay 1 刻み目が 0 か前回再生の残骸を読み、その誤差が
    /// 積分器に残って輪で増幅される (レビュー確定: tick 4000 で 0.015 周期)。
    /// breakpoint ちょうど (replay 0 刻み) では露見しないので、**途中の刻み**で見る。
    #[test]
    fn 輪があってもlocateが通し再生と一致する() {
        let mk = |id: u32, from: u32, to: u32| ModRouting {
            id,
            target: AutomationTarget::ModSourceParam { source_id: to, param: ModParam::Rate },
            source_id: from,
            depth: 0.2,
            polarity: Polarity::Bipolar,
            enabled: true,
        };
        let song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter())],
            vec![mk(1, 1, 2), mk(2, 2, 1)],
        );
        let plan = build_plan(&song, 1, |_| 0.0);
        assert!(plan.nodes.iter().all(|n| n.in_cycle), "輪になっている");
        assert!(
            plan.nodes.iter().all(|n| n.tier == ModTier::Integrated),
            "follower が居ないので位置非依存であるべき"
        );
        let sr = 48_000u32;
        let dt_secs = f64::from(MOD_TICK_FRAMES) / f64::from(sr);
        let index = SongIndex::build(&song);
        let table = ModPhaseTable::build(&plan, &PhaseInputs::of(&plan, &song, sr), dt_secs * 4096.0);
        let mark0 = PhaseMark::song_head(&song, &index);
        // breakpoint 直後 (1025) / 途中 (1300) / 遠く (4000) の 3 点で見る。
        for target in [1025i64, 1300, 4000] {
            let mut walked = ModRuntime::default();
            walked.install(&plan);
            walk(&plan, &mut walked, (&song, &index), dt_secs, mark0, 0..target, |_, _| {});
            let mut located = ModRuntime::default();
            located.install(&plan);
            locate(&plan, &mut located, Some(&table), &song, &index, sr, target, Reseed::All);
            for slot in [0u16, 1] {
                assert_eq!(
                    located.phase(slot),
                    walked.phase(slot),
                    "target={target} slot={slot}"
                );
            }
        }
    }

    /// 別の計画の表は、slot の数が同じでも使わない (同じ番号に別のソースが居る)。
    #[test]
    fn 別の計画の位相表は使わない() {
        let moves = |id: u32, from: u32, to: u32, param| ModRouting {
            id,
            target: AutomationTarget::ModSourceParam { source_id: to, param },
            source_id: from,
            depth: 0.2,
            polarity: Polarity::Bipolar,
            enabled: true,
        };
        let sources = || [1, 2, 3].map(|id| lfo_source(id, quarter())).to_vec();
        let rate = moves(1, 3, 1, ModParam::Rate);
        let old_song = song_with(sources(), vec![rate.clone()]);
        let song = song_with(sources(), vec![rate, moves(2, 2, 1, ModParam::LfoPhase)]);
        let (old, plan) = (build_plan(&old_song, 1, |_| 0.0), build_plan(&song, 2, |_| 0.0));
        assert_eq!(old.nodes.len(), plan.nodes.len());
        assert_ne!(old.slot_of(1), plan.slot_of(1), "前提: 評価順が変わる");
        let sr = 48_000u32;
        let table = ModPhaseTable::build(&old, &PhaseInputs::of(&old, &old_song, sr), 10.0);
        let index = SongIndex::build(&song);
        let after = |table: Option<&ModPhaseTable>| {
            let mut rt = ModRuntime::default();
            rt.install(&plan);
            locate(&plan, &mut rt, table, &song, &index, sr, 1300, Reseed::All);
            tick(&plan, &mut rt, ctx_at(1300, 120.0, 48_000.0), |_, _| None);
            [0, 1, 2].map(|slot| (rt.value(slot), rt.phase(slot)))
        };
        assert_eq!(after(Some(&table)), after(None));
    }

    /// 設計正本 §8-4: rate を変調しているソースの位相が、**表の breakpoint から前進した場合**と
    /// **曲頭から通しで再生した場合**で厳密に一致すること (= どこから再生しても同じ位相)。
    /// 近似ではなく bit 一致であることが「位置依存にしない」の担保。
    #[test]
    fn rate変調時の位相がbreakpointからの前進と通し再生で一致する() {
        let song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter())],
            vec![ModRouting {
                id: 1,
                target: AutomationTarget::ModSourceParam { source_id: 2, param: ModParam::Rate },
                source_id: 1,
                depth: 0.3,
                polarity: Polarity::Bipolar,
                enabled: true,
            }],
        );
        let plan = build_plan(&song, 1, |_| 0.0);
        let target_slot = plan.slot_of(2).unwrap();
        assert_eq!(
            plan.nodes[usize::from(target_slot)].tier,
            ModTier::Integrated,
            "rate を変調されたソースは積分 tier"
        );
        let sr = 48_000u32;
        let dt_secs = f64::from(MOD_TICK_FRAMES) / f64::from(sr);
        let index = SongIndex::build(&song);
        let table = ModPhaseTable::build(&plan, &PhaseInputs::of(&plan, &song, sr), dt_secs * 4096.0);
        // 通し再生 (表の構築と同じ共有ループ `walk` を踏む)。
        const T: i64 = 1300; // breakpoint をまたぐ中途半端な位置
        let mut walked = ModRuntime::default();
        walked.install(&plan);
        walk(&plan, &mut walked, (&song, &index), dt_secs, PhaseMark::song_head(&song, &index), 0..T, |_, _| {});
        // breakpoint からの前進。
        let mut located = ModRuntime::default();
        located.install(&plan);
        locate(&plan, &mut located, Some(&table), &song, &index, sr, T, Reseed::All);
        assert_eq!(
            located.phase(target_slot),
            walked.phase(target_slot),
            "breakpoint からの前進と通しが bit 一致すること"
        );
    }

    /// テンポに掛けた変調の深さも、深さのレーンで動く (深さ 0 なら曲のテンポのまま)。
    #[test]
    fn テンポの変調の深さもレーンで動く() {
        let mut song = song_with(vec![lfo_source(1, quarter())], vec![]);
        song.song_mod_routings = vec![ModRouting {
            id: 1,
            target: AutomationTarget::SongTempo,
            source_id: 1,
            depth: 0.2,
            polarity: Polarity::Unipolar,
            enabled: true,
        }];
        // 1 秒ぶん進めた拍。
        let beats = |song: &Song| {
            let (plan, index) = (build_plan(song, 1, |_| 0.0), SongIndex::build(song));
            let mut rt = ModRuntime::default();
            rt.install(&plan);
            walk(&plan, &mut rt, (song, &index), 1.0 / 750.0, PhaseMark::song_head(song, &index), 0..750, |_, _| {}).beat
        };
        assert!(beats(&song) > 2.1, "前提: 変調でテンポが上がる ({} 拍)", beats(&song));
        let flat = crate::model::AutomationLane::new(AutomationTarget::ModRoutingDepth { routing_id: 1 }, 0.0);
        song.song_lanes.push(flat);
        assert!((beats(&song) - 2.0).abs() < 1e-6, "深さ 0 = 120 BPM のまま ({} 拍)", beats(&song));
    }

    /// 設計正本 §8-5: ソースを消すと自分を指す target も **連鎖して**消える。冪等。
    #[test]
    fn sourceを消すと自分を指すクロス変調も連鎖して消える() {
        let mut song = song_with(
            vec![lfo_source(1, quarter()), lfo_source(2, quarter())],
            vec![
                // #1 → #2 の rate
                ModRouting {
                    id: 1,
                    target: AutomationTarget::ModSourceParam {
                        source_id: 2,
                        param: ModParam::Rate,
                    },
                    source_id: 1,
                    depth: 0.2,
                    polarity: Polarity::Bipolar,
                    enabled: true,
                },
                // #2 → 「#1 の変調の深さ」(routing_id=1)
                ModRouting {
                    id: 2,
                    target: AutomationTarget::ModRoutingDepth { routing_id: 1 },
                    source_id: 2,
                    depth: 0.5,
                    polarity: Polarity::Unipolar,
                    enabled: true,
                },
            ],
        );
        // ソース #1 を消す → routing#1 が消える → それを指す routing#2 も消える。
        song.mod_sources.retain(|m| m.id != 1);
        assert!(song.prune_dangling_param_targets(), "1 回目は変化する");
        assert!(song.tracks[0].mod_routings.is_empty(), "連鎖して全部消える");
        assert!(!song.prune_dangling_param_targets(), "2 回目は変化しない (冪等)");
    }
}
