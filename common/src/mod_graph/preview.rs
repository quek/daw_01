//! 画面が、ソース 1 つだけを engine と同じ [`tick`](super::tick) で回すための口。

use super::{DepthGroup, LaneSlot, ModEdge, ModNode, ModPlan, ModRateMode, ModRuntime, ModTier, NoteParams, PlanLane};

impl ModPlan {
    /// `slot` のソースと、その値が依るソースだけの計画と、その中での `slot` の位置。評価順と輪の遅延は元のまま。
    #[must_use]
    pub fn upstream_of(&self, slot: u16) -> Option<(Self, u16)> {
        self.nodes.get(usize::from(slot))?;
        let group_edges = |e: &ModEdge| {
            let group: Option<&DepthGroup> = e.depth_group.and_then(|g| self.depth_groups.get(usize::from(g)));
            group.into_iter().flat_map(|g| g.edges.iter().map(|d| usize::from(d.src_slot)))
        };
        let needed = super::flood(self.nodes.len(), usize::from(slot), |v| {
            self.nodes[v].in_edges.iter().flat_map(move |e| std::iter::once(usize::from(e.src_slot)).chain(group_edges(e)))
        });
        let kept = |on: &[bool]| -> Vec<u16> { (0u16..).zip(on).filter_map(|(old, &on)| on.then_some(old)).collect() };
        let slots = kept(&needed);
        let mut group_used = vec![false; self.depth_groups.len()];
        for e in slots.iter().flat_map(|&s| &self.nodes[usize::from(s)].in_edges) {
            if let Some(g) = e.depth_group {
                group_used[usize::from(g)] = true;
            }
        }
        let groups = kept(&group_used);
        // どちらも昇順なので、新しい位置は二分探索で引ける。
        let new_of = |kept: &[u16], old: u16| kept.binary_search(&old).ok().and_then(|i| u16::try_from(i).ok());
        let slot_of = |old: u16| new_of(&slots, old).unwrap_or(u16::MAX);
        let nodes = slots.iter().map(|&s| {
            let mut node: ModNode = self.nodes[usize::from(s)].clone();
            for e in &mut node.in_edges {
                e.src_slot = slot_of(e.src_slot);
                e.depth_group = e.depth_group.and_then(|g| new_of(&groups, g));
            }
            node
        });
        let depth_groups = groups.iter().map(|&g| {
            let mut group = self.depth_groups[usize::from(g)].clone();
            for e in &mut group.edges {
                e.src_slot = slot_of(e.src_slot);
            }
            group
        });
        let lanes = self.lanes.iter().filter_map(|l| {
            let to = match l.to {
                LaneSlot::Param { slot, param } => LaneSlot::Param { slot: new_of(&slots, slot)?, param },
                LaneSlot::Depth(g) => LaneSlot::Depth(usize::from(new_of(&groups, u16::try_from(g).ok()?)?)),
            };
            Some(PlanLane { to, ..l.clone() })
        });
        let slot_ids: Vec<u32> = slots.iter().map(|&s| self.slot_ids[usize::from(s)]).collect();
        let mut slot_index: Vec<(u32, u16)> = slot_ids.iter().copied().zip(0u16..).collect();
        slot_index.sort_unstable_by_key(|&(id, _)| id);
        let plan = Self {
            nodes: nodes.collect(),
            generation: self.generation,
            lanes: lanes.collect(),
            depth_groups: depth_groups.collect(),
            slot_ids,
            slot_index,
        };
        Some((plan, slot_of(slot)))
    }

    /// `slot` のソースのつまみを、変調かレーンが動かしているか。
    #[must_use]
    pub fn is_moved(&self, slot: u16) -> bool {
        let by_lane = |l: &PlanLane| matches!(l.to, LaneSlot::Param { slot: at, .. } if at == slot);
        self.nodes.get(usize::from(slot)).is_some_and(|n| !n.in_edges.is_empty()) || self.lanes.iter().any(by_lane)
    }
}

impl ModRuntime {
    /// 次の刻みの番号と、その頭での各ソースの位相 (plan の slot 順)。
    #[must_use]
    pub fn phases(&self) -> (i64, &[f64]) {
        (self.next_tick, &self.phase)
    }

    /// 次の刻み `tick` を、積分するソースの位相が `phase_of(ソースの id)` の所から続ける。1 つでも分からなければ何もしない
    /// (次の刻みが閉形式でシードする)。`install` した直後に呼ぶ。
    pub fn resume(&mut self, plan: &ModPlan, tick: i64, phase_of: impl Fn(u32) -> Option<f64>) {
        let integrated = |n: &ModNode| n.tier != ModTier::Closed;
        if plan.nodes.iter().any(|n| integrated(n) && phase_of(n.source_id).is_none()) {
            return;
        }
        for (phase, node) in self.phase.iter_mut().zip(&plan.nodes).filter(|(_, n)| integrated(n)) {
            *phase = phase_of(node.source_id).unwrap_or(0.0);
        }
        self.next_tick = tick;
    }
}

impl NoteParams {
    /// 変調が掛かる前 (レーンは入れたもの) の速さ (Hz)。速さの欄が無い種類は `None`。
    #[must_use]
    pub fn base_hz(&self, bpm: f64) -> Option<f64> {
        self.speed.map(|s| match s.rate.mode {
            ModRateMode::Sync => s.rate.base_hz(bpm),
            ModRateMode::Free => s.hz,
        })
    }

    /// ADSR の `[Attack ms, Decay ms, Sustain, Release ms]`。
    #[must_use]
    pub fn adsr(&self) -> [f32; 4] {
        self.knobs.adsr
    }
}

#[cfg(test)]
mod tests {
    use crate::mod_graph::{ModRuntime, TickCtx, build_plan, tick};
    use crate::model::{
        AutomationLane, AutomationTarget, LfoConfig, ModParam, ModRate, ModRateMode, ModRouting, ModSource, ModSourceKind,
        Polarity, Song, Track,
    };

    /// 切り出した計画は、輪・深さの変調・レーンがあっても、元の計画と同じ値と位相を出す。関係ないソースは入らない。
    #[test]
    fn 切り出した計画は元と同じに動く() {
        let lfo = |id: u32| {
            let rate = ModRate { mode: ModRateMode::Free, hz: 0.7 * id as f32, ..ModRate::default() };
            let kind = ModSourceKind::Lfo(LfoConfig { rate, ..LfoConfig::default() });
            ModSource { id, owner_track_id: 1, color: [1.0; 3], kind, enabled: true }
        };
        let knob = |source_id, param| AutomationTarget::ModSourceParam { source_id, param };
        let routing = |id, source_id, target| ModRouting { id, target, source_id, depth: 0.3, polarity: Polarity::Bipolar, enabled: true };
        let mod_routings = vec![
            routing(1, 2, knob(1, ModParam::Rate)),
            routing(2, 1, knob(2, ModParam::Rate)),
            routing(3, 3, AutomationTarget::ModRoutingDepth { routing_id: 1 }),
            routing(4, 1, knob(5, ModParam::LfoPhase)),
        ];
        let automation_lanes = vec![
            AutomationLane::new(knob(3, ModParam::Rate), 4.0),
            AutomationLane::new(knob(4, ModParam::Rate), 9.0),
            AutomationLane::new(AutomationTarget::ModRoutingDepth { routing_id: 2 }, 0.2),
            AutomationLane::new(AutomationTarget::ModRoutingDepth { routing_id: 4 }, 0.6),
        ];
        let track = Track { id: 1, mod_routings, automation_lanes, ..Track::default() };
        let song = Song { mod_sources: [5, 4, 3, 2, 1].map(lfo).to_vec(), tracks: vec![track], ..Song::default() };
        let plan = build_plan(&song, 1, |b| b * 0.5);
        let (sub, slot) = plan.upstream_of(plan.slot_of(1).expect("元の slot")).expect("切り出し");
        let mut ids = sub.slot_ids.clone();
        ids.sort_unstable();
        assert_eq!((ids, sub.slot_ids[usize::from(slot)]), (vec![1, 2, 3], 1));
        let (mut whole, mut part) = (ModRuntime::default(), ModRuntime::default());
        whole.install(&plan);
        part.install(&sub);
        for k in 0..2000_i64 {
            let secs = k as f64 / 750.0;
            let ctx = TickCtx { beat: secs * 2.0, secs, bpm: 120.0, dt_beats: 2.0 / 750.0, dt_secs: 1.0 / 750.0, tick_index: k };
            let lane = |owner, target: &AutomationTarget| song.param_stores(owner)?.0.iter().find(|l| l.target == *target).map(|l| l.default_value);
            tick(&plan, &mut whole, None, ctx, lane);
            tick(&sub, &mut part, None, ctx, lane);
            for (new, &id) in (0u16..).zip(&sub.slot_ids) {
                let old = plan.slot_of(id).expect("元の slot");
                assert_eq!((part.value(new), part.phase(new)), (whole.value(old), whole.phase(old)), "刻み {k} ソース {id}");
            }
        }
    }
}
