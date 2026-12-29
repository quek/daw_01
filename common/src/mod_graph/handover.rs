//! 計画を差し替えたとき、続きを鳴らしているソースの走行状態を新しい計画へ移す。

use super::{ModPlan, ModRuntime, ModTier};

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
    /// ソースは id で引き当てる (slot は計画ごとに変わる)。新しく来たソースと、起点を変えたソースの位相だけは、次の刻みが閉形式で
    /// シードする。RT 安全: 二分探索と代入だけ。
    pub fn continue_from(&mut self, plan: &ModPlan, old: &ModPlan, heads: &[SlotHead], tick: i64) {
        for (slot, node) in plan.nodes.iter().enumerate() {
            let was = old.slot_of(node.source_id).map(usize::from);
            let Some((before, &(phase, prev))) = was.and_then(|s| Some((old.nodes.get(s)?, heads.get(s)?))) else { continue };
            self.prev[slot] = prev;
            if node.tier != ModTier::Closed && before.retrigger == node.retrigger {
                self.phase[slot] = phase;
            }
        }
        self.next_tick = tick;
    }
}
