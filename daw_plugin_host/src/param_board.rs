//! param の今の値を、plugin-main と `process()` の間で渡す表 (ロックなし)。
//!
//! 値が変わったと知らされたら、plugin-main がプラグインに聞き直し、変調を畳む基準値 ([`FoldedParam::base`]) を入れ直す。
//! ただし、変調を畳んで渡した値をそのまま答えるプラグインでは、答えは「基準値 + 変調」で、基準値ではない。`process()` が
//! 最近渡した値を控えておき、答えがその範囲なら、プラグインの中では変わっていないとみなす。
//!
//! [`FoldedParam::base`]: crate::param_fold::FoldedParam::base

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// 値が無い枠 (NaN の 1 つなので、有限の値とは重ならない)。
const NONE: u64 = u64::MAX;

fn copy(bits: &AtomicU64) -> AtomicU64 {
    AtomicU64::new(bits.load(Ordering::Relaxed))
}

/// 1 つの buffer で渡した値の範囲。
struct Sent {
    /// buffer の番号 (`ModLedger::begin`)。0 = まだ無い。
    at: AtomicU64,
    low: AtomicU64,
    high: AtomicU64,
}

impl Sent {
    fn new() -> Self {
        Self { at: AtomicU64::new(0), low: AtomicU64::new(0), high: AtomicU64::new(0) }
    }

    fn copy(&self) -> Self {
        Self { at: copy(&self.at), low: copy(&self.low), high: copy(&self.high) }
    }

    fn holds(&self, now: u64, value: f64, tolerance: f64) -> bool {
        let edge = |bits: &AtomicU64| f64::from_bits(bits.load(Ordering::Relaxed));
        let at = self.at.load(Ordering::Acquire);
        at != 0 && at + 2 >= now && (edge(&self.low) - tolerance..=edge(&self.high) + tolerance).contains(&value)
    }
}

struct Row {
    id: u32,
    /// 渡した値と答えが、これだけ違っても同じとみなす (f32 で持つ・段に丸めるプラグイン)。
    tolerance: f64,
    /// plugin-main → `process()`: 聞き直した値。
    fresh: AtomicU64,
    /// `process()` → plugin-main: 変調を畳んでいる間の基準値と、直近 2 つの buffer で渡した値。
    base: AtomicU64,
    sent: [Sent; 2],
}

/// 確保は作るときだけ。行は、作ったときの param の並び。
pub struct ParamBoard {
    rows: Box<[Row]>,
    has_fresh: AtomicBool,
    /// `process()` が始めた最後の buffer の番号。
    now: AtomicU64,
    /// プラグインが、渡した値をそのまま答えるか (VST3 で controller が別の物なら、変調を畳んだ値は controller に届かない)。
    echoes: bool,
}

impl ParamBoard {
    /// `params` = (id, 同じとみなす幅)。
    pub fn new(params: impl Iterator<Item = (u32, f64)>, echoes: bool) -> Self {
        let row = |(id, tolerance)| Row {
            id,
            tolerance,
            fresh: AtomicU64::new(NONE),
            base: AtomicU64::new(NONE),
            sent: [Sent::new(), Sent::new()],
        };
        Self { rows: params.map(row).collect(), has_fresh: AtomicBool::new(false), now: AtomicU64::new(0), echoes }
    }

    /// 新しい並びの表。前からある param は、途中の値と控えを引き継ぐ (`process()` の来ない間に作る)。
    pub fn refitted(&self, params: impl Iterator<Item = (u32, f64)>) -> Self {
        let mut next = Self::new(params, self.echoes);
        let old: HashMap<u32, &Row> = self.rows.iter().map(|row| (row.id, row)).collect();
        for row in &mut next.rows {
            if let Some(old) = old.get(&row.id) {
                (row.fresh, row.base) = (copy(&old.fresh), copy(&old.base));
                row.sent = [old.sent[0].copy(), old.sent[1].copy()];
            }
        }
        next.has_fresh = AtomicBool::new(self.has_fresh.load(Ordering::Acquire));
        next.now = copy(&self.now);
        next
    }

    /// プラグインの答え `value` の、変調を畳む前の値 (`process()` の来ない間に聞く)。
    pub fn unmodulated(&self, id: u32, value: f64) -> f64 {
        let now = self.now.load(Ordering::Acquire);
        let echo = |row: &&Row| self.echoes && row.id == id && row.sent.iter().any(|s| s.holds(now, value, row.tolerance));
        self.rows.iter().find(echo).map_or(value, |row| f64::from_bits(row.base.load(Ordering::Relaxed)))
    }

    pub fn ids(&self) -> impl Iterator<Item = u32> {
        self.rows.iter().map(|row| row.id)
    }

    /// 全 param の今の値を `get` で聞き、変わった分を `process()` へ渡す (plugin-main)。戻り値の値は、変調を畳む前。
    pub fn ask(&self, get: impl Fn(u32) -> Option<f64>) -> Vec<(u32, f64)> {
        let values = self.rows.iter().filter_map(|row| Some((row.id, self.ask_row(row, &get)?))).collect();
        self.has_fresh.store(true, Ordering::Release);
        values
    }

    fn ask_row(&self, row: &Row, get: &impl Fn(u32) -> Option<f64>) -> Option<f64> {
        // 聞く間に 2 つより多くの buffer が進むと、答えに当たる buffer の控えがもう無い。
        for _ in 0..4 {
            let before = self.now.load(Ordering::Acquire);
            let value = get(row.id).filter(|v| v.is_finite())?;
            let now = self.now.load(Ordering::Acquire);
            if self.echoes && row.sent.iter().any(|s| s.holds(before, value, row.tolerance)) {
                return Some(f64::from_bits(row.base.load(Ordering::Relaxed)));
            }
            if now <= before + 1 {
                row.fresh.store(value.to_bits(), Ordering::Relaxed);
                return Some(value);
            }
        }
        None
    }

    /// buffer の頭 (`process()`)。聞き直した値があれば、1 つずつ渡す。
    pub fn begin(&self, epoch: u64, mut fresh: impl FnMut(u32, f64)) {
        self.now.store(epoch, Ordering::Release);
        if !self.has_fresh.swap(false, Ordering::Acquire) {
            return;
        }
        for row in &self.rows {
            let bits = row.fresh.swap(NONE, Ordering::Relaxed);
            if bits != NONE {
                fresh(row.id, f64::from_bits(bits));
            }
        }
    }

    /// 変調を畳んだ `value` を渡す (`process()`)。
    pub fn folded(&self, row: usize, epoch: u64, base: f64, value: f64) {
        if !self.echoes {
            return;
        }
        let Some(row) = self.rows.get(row) else { return };
        row.base.store(base.to_bits(), Ordering::Relaxed);
        let sent = &row.sent[(epoch % 2) as usize];
        let (mut low, mut high) = (value, value);
        if sent.at.load(Ordering::Relaxed) == epoch {
            low = low.min(f64::from_bits(sent.low.load(Ordering::Relaxed)));
            high = high.max(f64::from_bits(sent.high.load(Ordering::Relaxed)));
        }
        sent.low.store(low.to_bits(), Ordering::Relaxed);
        sent.high.store(high.to_bits(), Ordering::Relaxed);
        sent.at.store(epoch, Ordering::Release);
    }

    /// ユーザーが窓で動かした値の方が新しい: まだ渡していない古い値を捨てる (`process()`)。
    pub fn forget(&self, row: usize) {
        if let Some(row) = self.rows.get(row) {
            row.fresh.store(NONE, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh(board: &ParamBoard, epoch: u64) -> Vec<(u32, f64)> {
        let mut got = Vec::new();
        board.begin(epoch, |id, value| got.push((id, value)));
        got
    }

    /// 畳んだ値がそのまま返ってきたら、変わっていない。それ以外の値と、畳んだのが昔のときは、プラグインの中で変わった。
    #[test]
    fn an_echo_of_the_folded_value_is_not_a_new_value() {
        let board = ParamBoard::new([(7, 0.01)].into_iter(), true);
        assert!(fresh(&board, 2).is_empty());
        board.folded(0, 2, 5.0, 4.0);
        board.folded(0, 2, 5.0, 6.0);
        assert_eq!(board.ask(|_| Some(4.5)), [(7, 5.0)]);
        assert!(fresh(&board, 3).is_empty());
        assert_eq!(board.ask(|_| Some(9.0)), [(7, 9.0)]);
        assert_eq!(fresh(&board, 4), [(7, 9.0)]);
        assert!(fresh(&board, 5).is_empty(), "1 度だけ");
        assert_eq!(board.ask(|_| Some(4.5)), [(7, 4.5)]);
        assert_eq!(fresh(&board, 6), [(7, 4.5)]);
    }

    #[test]
    fn a_plugin_with_its_own_controller_always_answers_the_base() {
        let board = ParamBoard::new([(7, 0.01)].into_iter(), false);
        fresh(&board, 2);
        board.folded(0, 2, 0.5, 0.6);
        assert_eq!(board.ask(|_| Some(0.6)), [(7, 0.6)]);
        assert_eq!(fresh(&board, 3), [(7, 0.6)]);
    }
}
