//! 走れるようになった job の待ち行列 (固定容量の MPMC、Vyukov の bounded queue)。確保・ロックなし。
//! <https://www.1024cores.net/home/lock-free-algorithms/queues/bounded-mpmc-queue>
//!
//! 走っている間は一度も戻さない (席ごとの番号が周回を数える) ので、ブロックの頭を揃えるための停止点が要らない。

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, Ordering};

/// どのブロックのどの job か。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub lane: u8,
    pub slot: u8,
    pub job: u32,
}

struct Cell {
    seq: AtomicU32,
    entry: UnsafeCell<Entry>,
}

#[repr(align(64))]
struct Pos(AtomicU32);

pub struct ReadyQueue {
    cells: Box<[Cell]>,
    head: Pos,
    tail: Pos,
}

// SAFETY: `entry` は席の番号 (`seq`) が「書き手の番」「読み手の番」を示している 1 本のスレッドだけが触る。
unsafe impl Sync for ReadyQueue {}
unsafe impl Send for ReadyQueue {}

impl ReadyQueue {
    /// `capacity` は 2 の冪に切り上げる。
    pub fn new(capacity: usize) -> Self {
        let cells = (0..capacity.next_power_of_two() as u32)
            .map(|i| Cell { seq: AtomicU32::new(i), entry: UnsafeCell::new(Entry { lane: 0, slot: 0, job: 0 }) })
            .collect();
        Self { cells, head: Pos(AtomicU32::new(0)), tail: Pos(AtomicU32::new(0)) }
    }

    fn cell(&self, at: u32) -> &Cell {
        &self.cells[at as usize & (self.cells.len() - 1)]
    }

    /// 満杯なら `false`。
    pub fn push(&self, entry: Entry) -> bool {
        let mut at = self.tail.0.load(Ordering::Relaxed);
        loop {
            let cell = self.cell(at);
            let ahead = cell.seq.load(Ordering::Acquire).wrapping_sub(at) as i32;
            if ahead == 0 {
                match self.tail.0.compare_exchange_weak(at, at.wrapping_add(1), Ordering::SeqCst, Ordering::Relaxed) {
                    Ok(_) => {
                        // SAFETY: 席を取ったのはこのスレッドだけ。読み手は下の store を見るまで触らない。
                        unsafe { *cell.entry.get() = entry };
                        cell.seq.store(at.wrapping_add(1), Ordering::SeqCst);
                        return true;
                    }
                    Err(now) => at = now,
                }
            } else if ahead < 0 {
                return false;
            } else {
                at = self.tail.0.load(Ordering::Relaxed);
            }
        }
    }

    /// 空か、先頭の席がまだ書かれていなければ `None` (後者は [`Self::has_work`] が真)。
    pub fn pop(&self) -> Option<Entry> {
        let mut at = self.head.0.load(Ordering::Relaxed);
        loop {
            let cell = self.cell(at);
            let ahead = cell.seq.load(Ordering::SeqCst).wrapping_sub(at.wrapping_add(1)) as i32;
            if ahead == 0 {
                match self.head.0.compare_exchange_weak(at, at.wrapping_add(1), Ordering::SeqCst, Ordering::Relaxed) {
                    Ok(_) => {
                        // SAFETY: 書き手は書き終えていて、席を取った読み手はこのスレッドだけ。
                        let entry = unsafe { *cell.entry.get() };
                        cell.seq.store(at.wrapping_add(self.cells.len() as u32), Ordering::Release);
                        return Some(entry);
                    }
                    Err(now) => at = now,
                }
            } else if ahead < 0 {
                return None;
            } else {
                at = self.head.0.load(Ordering::Relaxed);
            }
        }
    }

    pub fn has_work(&self) -> bool {
        self.head.0.load(Ordering::SeqCst) != self.tail.0.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 何周しても、積んだ物が 1 回ずつ取り出される (並行)。
    #[test]
    fn 並行に積んで取り出しても失くさず重複しない() {
        const N: u32 = 40_000;
        let q = ReadyQueue::new(64);
        let seen: Vec<AtomicU32> = (0..N).map(|_| AtomicU32::new(0)).collect();
        let next = AtomicU32::new(0);
        let left = AtomicU32::new(N);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    loop {
                        let job = next.fetch_add(1, Ordering::SeqCst);
                        if job >= N {
                            break;
                        }
                        while !q.push(Entry { lane: 1, slot: 2, job }) {
                            std::thread::yield_now();
                        }
                    }
                });
                s.spawn(|| {
                    while left.load(Ordering::SeqCst) > 0 {
                        match q.pop() {
                            Some(e) => {
                                seen[e.job as usize].fetch_add(1, Ordering::SeqCst);
                                left.fetch_sub(1, Ordering::SeqCst);
                            }
                            None => std::thread::yield_now(),
                        }
                    }
                });
            }
        });
        assert!(seen.iter().all(|n| n.load(Ordering::SeqCst) == 1));
        assert!(!q.has_work());
    }
}
