//! 再生を続けたまま計画や位相表を替えるときの、走行状態の引き継ぎ。

use super::{LaneSlot, ModEdge, ModPlan, ModRuntime, ModTier, PlanLane};
use crate::model::{ModParam, ModRateMode, ModRouting, ModSourceKind};

/// 1 刻みの**頭**での、1 つのソースの走行状態 (周期位置、1 刻み前の出力)。
pub type SlotHead = (f64, f32);

impl ModRuntime {
    /// 直近の刻みの頭での各ソースの状態 (plan の slot 順)。
    #[must_use]
    pub fn heads(&self) -> &[SlotHead] {
        &self.heads
    }

    /// `install` した直後に、計画 `old` で走っていた刻み `tick` の頭の状態 `heads` ([`Self::heads`]) から続ける。
    ///
    /// ソースは id で引き当てる (slot は計画ごとに変わる)。新しく来たソースと、起点か拍の長さを変えたソースの位相だけは、次の
    /// 刻みが閉形式でシードする (拍に乗り直す。Hz を変えただけなら、合わせる拍が無いので続きのまま)。RT 安全: 二分探索と
    /// 代入だけ。
    pub fn continue_from(&mut self, plan: &ModPlan, old: &ModPlan, heads: &[SlotHead], tick: i64) {
        for (slot, node) in plan.nodes.iter().enumerate() {
            let was = old.slot_of(node.source_id).map(usize::from);
            let Some((before, &(phase, prev))) = was.and_then(|s| Some((old.nodes.get(s)?, heads.get(s)?))) else { continue };
            self.prev[slot] = prev;
            let new_beat = before.rate != node.rate && node.rate.is_some_and(|r| r.mode == ModRateMode::Sync);
            if node.tier != ModTier::Closed && before.retrigger == node.retrigger && !new_beat {
                self.phase[slot] = phase;
            }
        }
        self.next_tick = tick;
    }

    /// 位相表 (アレンジの線のとおりに鳴らした位相) と違って鳴っているソースを調べる。`off` = そのレーンが、いまアレンジの線
    /// でなく鳴っている (セル・停止中の行・録音中のつまみ)。`tempo` = テンポ宛の変調。音やノートで動くソースも、表とは違う。
    /// RT 安全: 確保済みの表への代入だけ。
    pub fn detach<'a>(&mut self, plan: &ModPlan, off: impl Fn(&PlanLane) -> bool, tempo: impl Iterator<Item = &'a ModRouting>) {
        let detached = &mut self.detached;
        detached.phase.fill(false);
        // 表は音もノートも無しで焼いてあるので、それで動くソースの出力は表に無い。
        for (value, node) in detached.value.iter_mut().zip(&plan.nodes) {
            *value = matches!(node.kind, ModSourceKind::EnvelopeFollower { .. }) || node.kind.is_per_note();
        }
        detached.depth.fill(false);
        detached.mark_lanes(plan, off);
        detached.spread(plan);
        // テンポが違えば、表とは拍も違う。拍を読むもの (拍に同期したソースと、すべてのレーン) とその下流が表と違う。
        let mut tempo = tempo.filter(|r| r.enabled);
        if tempo.any(|r| {
            plan.slot_of(r.source_id).is_some_and(|s| detached.value[usize::from(s)])
                || plan.depth_group_of(r.id).is_some_and(|g| detached.depth[usize::from(g)])
        }) {
            for (slot, node) in plan.nodes.iter().enumerate() {
                if node.rate.is_some_and(|r| r.mode == ModRateMode::Sync) {
                    (detached.phase[slot], detached.value[slot]) = (true, true);
                }
            }
            detached.mark_lanes(plan, |_| true);
            detached.spread(plan);
        }
    }

    /// 表に合わせ直したソース `slot` を、表のとおりに鳴っていない (`audio` = 音に依る) なら、合わせる前へ戻す。
    pub(super) fn keep_detached(&mut self, slot: usize, audio: bool) {
        let (phase, prev) = self.kept[slot];
        if audio || self.detached.phase[slot] {
            self.phase[slot] = phase;
        }
        if audio || self.detached.value[slot] {
            self.prev[slot] = prev;
        }
    }
}

/// 位相表と違って鳴っているもの ([`ModRuntime::detach`])。並びは plan の slot / `depth_groups`。
#[derive(Debug, Clone, Default)]
pub(super) struct Detached {
    /// 位相が違う (速さを動かすものが違う)。
    phase: Vec<bool>,
    /// 出力が違う。
    value: Vec<bool>,
    depth: Vec<bool>,
}

impl Detached {
    /// `off` のレーンが動かすもの。
    fn mark_lanes(&mut self, plan: &ModPlan, off: impl Fn(&PlanLane) -> bool) {
        for lane in plan.lanes.iter().filter(|l| off(l)) {
            match lane.to {
                LaneSlot::Param { slot, param } => {
                    self.value[usize::from(slot)] = true;
                    self.phase[usize::from(slot)] |= matches!(param, ModParam::Rate | ModParam::RateDiv);
                }
                LaneSlot::Depth(group) => self.depth[group] = true,
            }
        }
    }

    /// ソースの値を通して伝える (輪もあるので、増えなくなるまで回す)。
    fn spread(&mut self, plan: &ModPlan) {
        let Self { phase, value, depth } = self;
        let mut grew = true;
        while std::mem::take(&mut grew) {
            for (group, off) in plan.depth_groups.iter().zip(depth.iter_mut()) {
                if !*off && group.edges.iter().any(|e| value[usize::from(e.src_slot)]) {
                    (*off, grew) = (true, true);
                }
            }
            for (slot, node) in plan.nodes.iter().enumerate() {
                let off = |e: &&ModEdge| value[usize::from(e.src_slot)] || e.depth_group.is_some_and(|g| depth[usize::from(g)]);
                let by_rate = node.in_edges.iter().filter(off).any(|e| e.param == ModParam::Rate);
                let by_value = node.in_edges.iter().any(|e| off(&e));
                if (by_value && !value[slot]) || (by_rate && !phase[slot]) {
                    value[slot] = true;
                    phase[slot] |= by_rate;
                    grew = true;
                }
            }
        }
    }

    pub(super) fn resize(&mut self, plan: &ModPlan) {
        for (v, n) in [
            (&mut self.phase, plan.nodes.len()),
            (&mut self.value, plan.nodes.len()),
            (&mut self.depth, plan.depth_groups.len()),
        ] {
            v.clear();
            v.resize(n, false);
        }
    }
}
