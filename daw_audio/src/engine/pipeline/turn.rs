//! 描き溜めを「デバイスの 1 回」で数える。
//!
//! ループの端 (`loop_edge`) と count-in の終わりは、1 回分を何個かのブロックに割る。先読みの深さ・出す順番
//! (`RenderCtx::due`)・留めた手を流す時・止めるときに残してフェードする範囲は、どれも回が単位で、ブロックはその中身。

use super::*;

impl Pipeline {
    /// 描き溜めにある回の数 (捨てたブロックと、まだ途中までしか計画していない回は数えない)。
    pub(super) fn turns(&self) -> u64 {
        let whole = |q: &u64| !self.slot(*q).is_cancelled() && self.slot(*q).left == 0;
        (self.play..self.next).filter(whole).count() as u64
    }

    /// `seq` と同じ回の最後のブロック (計画してある物まで)。
    pub(super) fn turn_last(&self, seq: u64) -> u64 {
        let mut last = seq;
        while self.slot(last).left > 0
            && let Some(next) = self.first_live(last + 1).filter(|&q| self.slot(q).rest > 0)
        {
            last = next;
        }
        last
    }
}

impl ProjectRt {
    /// 操作の遅れを短く保つときに描き溜める回の数。
    pub(super) fn ahead_interactive(&self, frames: usize) -> u64 {
        self.turns_in(AHEAD_INTERACTIVE_MS, frames)
    }

    /// `ms` に入る、`frames` フレームの回の数 (描き溜めの下限と上限に収める)。
    fn turns_in(&self, ms: u64, frames: usize) -> u64 {
        let want = u64::from(self.last_sample_rate) * ms / 1000 / (frames as u64).max(1);
        want.clamp(AHEAD_MIN, BLOCK_SLOTS as u64 - 1)
    }

    /// 描き溜める回の数 (`0` = 先読みしない)。
    pub(super) fn ahead(&self, wanted: bool, frames: usize) -> u64 {
        if !wanted || self.pipe.pool().is_none() {
            0
        } else if !self.playing || self.launcher.awaits_launch() {
            // セルは今の拍から次の境界で鳴り始める: 深く描き溜めると、境界の直前に撃ったセルが 1 小節遅れる。
            self.ahead_interactive(frames)
        } else {
            self.turns_in(AHEAD_MS, frames)
        }
    }

    /// 巻き戻す前に、`head` から回の終わりまでを残して fade-out する (フェードはブロックをまたいで続く)。
    /// 戻り値 = 捨てる最初のブロック。
    pub(super) fn keep_turn(&mut self, head: u64) -> Option<u64> {
        let last = self.pipe.turn_last(head);
        let offset = self.pipe.offset;
        let kept: usize = (head..=last).map(|q| self.pipe.slot(q).frames).sum::<usize>() - offset;
        let len = (self.last_sample_rate as usize * FADE_MS / 1000).clamp(1, kept.max(1));
        let first = self.pipe.first_live(last + 1);
        // 捨てるブロックの手はもう走っていて、プラグインの状態は先へ進んでいる: 続きの音とはつながらない。
        let fades = (first.is_some() || self.pipe.rest > 0) && self.pipe.slot(head).playing;
        let mut at = 0;
        for seq in head..=last {
            let from = if seq == head { offset } else { 0 };
            let s = self.pipe.slot_mut(seq);
            s.last = true;
            if fades && s.fade_out.is_none() {
                s.fade_out = Some((at, len));
                if from > 0 {
                    // もう出し始めている (`present_block` は済んだ)。
                    s.fade_tail(from, at, len);
                }
            }
            at += s.frames - from;
        }
        self.pipe.fade_in_next |= fades;
        if first.is_none() {
            self.pipe.rest = 0;
        }
        first
    }
}
