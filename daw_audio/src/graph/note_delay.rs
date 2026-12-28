//! ノートの遅延: 受け取る所 (ノートを受ける plugin / ノートを置き換えた chain の出口) が 1 つずつ持ち、流れてくるノートを
//! 自分の遅れで受け取る。device へ流れる列そのものは遅らせないので、手前に遅れのある device を足しても外しても、待っている
//! ノートは変わらない。遅れが 0 でも通すので、遅れが変わっても鳴っている音は切れない。
//! RT 規約: 容量は確保済み。確保・ロック・I/O なし。

use std::collections::VecDeque;

use crate::mixer::MAX_EVENTS;
use crate::sequencer::{NoteTransition, TimedNoteEvent};

/// 届いてからまだ受け取っていないノートの列。再 compile を跨ぐ移送の鍵は持ち主 (plugin / chain) の id。
pub struct NoteDelay {
    /// 遅らせる量 (samples)。
    pub frames: u32,
    /// 待っているノートの経路 (`voices::path_through`)。
    path: u64,
    /// 処理した buffer の頭の位置 (この列だけの時計、samples)。
    now: u64,
    /// `(届いた位置, ノート)` を届いた順に。
    waiting: VecDeque<(u64, NoteTransition)>,
    /// この buffer で受け取るノート。
    due: Vec<TimedNoteEvent>,
}

impl NoteDelay {
    #[must_use]
    pub fn new(frames: u32) -> Self {
        Self { frames, path: 0, now: 0, waiting: VecDeque::with_capacity(MAX_EVENTS), due: Vec::with_capacity(MAX_EVENTS) }
    }

    /// `path` を通って流れてきた `notes` を入れ、この buffer (長さ `n`) で受け取るノートを返す。
    ///
    /// 経路が変わったら、待っていたノートは捨てる: note-on だけが後から届くと、対の note-off はもう来ない。もう鳴っている
    /// ノートは、経路が変わったことを見た `VoiceTable::hear` が離す。
    /// 待ちきれない数が溜まったら、古いものから早めに出す — note-off を失くすと鳴りっぱなしになる。
    pub fn pass(&mut self, path: u64, notes: &[TimedNoteEvent], n: usize) -> &[TimedNoteEvent] {
        if self.path != path {
            self.waiting.clear();
            self.path = path;
        }
        self.due.clear();
        for ev in notes {
            if self.waiting.len() >= MAX_EVENTS
                && let Some((_, event)) = self.waiting.pop_front()
                && self.due.len() < self.due.capacity()
            {
                self.due.push(TimedNoteEvent { time: 0, event });
            }
            let at = self.now + u64::from(ev.time);
            let i = self.waiting.partition_point(|&(t, _)| t <= at);
            self.waiting.insert(i, (at, ev.event));
        }
        let end = self.now + n as u64;
        while let Some(&(at, event)) = self.waiting.front()
            && at + u64::from(self.frames) < end
            && self.due.len() < self.due.capacity()
        {
            let time = (at + u64::from(self.frames)).saturating_sub(self.now) as u32;
            self.due.push(TimedNoteEvent { time, event });
            self.waiting.pop_front();
        }
        self.now = end;
        &self.due
    }

    /// 再 compile 跨ぎの移送 (RT 上、ポインタの交換だけ)。遅れが変わっていれば、待っているノートは新しい遅れで出る。
    pub fn adopt_state_from(&mut self, old: &mut Self) {
        (self.path, self.now) = (old.path, old.now);
        std::mem::swap(&mut self.waiting, &mut old.waiting);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: usize = 10;

    fn on(time: u32, note_id: u32) -> TimedNoteEvent {
        TimedNoteEvent { time, event: NoteTransition::On { note_id, key: 60, velocity: 1.0 } }
    }

    /// buffer を 1 つ通し、出てきた `(時刻, note_id)`。
    fn pass(d: &mut NoteDelay, input: &[TimedNoteEvent]) -> Vec<(u32, u32)> {
        let due = d.pass(0, input, N).iter();
        due.map(|ev| match ev.event {
            NoteTransition::On { note_id, .. } | NoteTransition::Off { note_id, .. } => (ev.time, note_id),
        })
        .collect()
    }

    #[test]
    fn ノートは_buffer_を跨いで遅れぶん後に出る() {
        let mut d = NoteDelay::new(13);
        assert_eq!(pass(&mut d, &[on(0, 1), on(6, 2), on(7, 3)]), []);
        assert_eq!(pass(&mut d, &[]), [(3, 1), (9, 2)]);
        assert_eq!(pass(&mut d, &[on(9, 4)]), [(0, 3)]);
        // 遅れが無くなったら、もう過ぎた時刻のノートは次の頭で出る。
        let mut next = NoteDelay::new(0);
        next.adopt_state_from(&mut d);
        assert_eq!(pass(&mut next, &[on(5, 5)]), [(0, 4), (5, 5)]);
    }

    /// 手前の MIDI FX が入れ替わると、待っていた note-on の対の note-off はもう来ない。
    #[test]
    fn 経路が変わったら待っていたノートは届かない() {
        let mut d = NoteDelay::new(13);
        assert_eq!(pass(&mut d, &[on(0, 1)]), []);
        assert!(d.pass(5, &[on(9, 2)], 10).is_empty());
        assert_eq!(d.pass(5, &[], 20).len(), 1, "新しい経路のノートだけ");
    }

    #[test]
    fn 待ちきれないノートは捨てずに早めに出す() {
        let mut d = NoteDelay::new(100);
        let burst: Vec<_> = (0..MAX_EVENTS as u32).map(|i| on(0, i)).collect();
        assert_eq!(pass(&mut d, &burst), []);
        assert_eq!(pass(&mut d, &[on(4, 900), on(5, 901)]), [(0, 0), (0, 1)]);
    }
}
