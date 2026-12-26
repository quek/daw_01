//! plugin-main の周期 timer。期限を持つだけで、plugin-main の `poll(2)` が [`ThreadTimer::deadline`] までで起き、
//! [`ThreadTimer::take_due`] で発火を拾う (`crate::os_loop`)。

use std::time::{Duration, Instant};

pub struct ThreadTimer {
    interval: Duration,
    /// 次に発火する時刻。`None` = 止まっている。
    next: Option<Instant>,
}

impl ThreadTimer {
    pub const fn new(interval_ms: u32) -> Self {
        Self { interval: Duration::from_millis(interval_ms as u64), next: None }
    }

    /// `want` に合わせて回す / 止める (既にその状態なら何もしない)。
    pub fn sync(&mut self, want: bool) {
        if want && self.next.is_none() {
            self.next = Some(Instant::now() + self.interval);
        } else if !want {
            self.next = None;
        }
    }

    /// 次に起きるべき時刻 (止まっていれば `None`)。
    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }

    /// `now` で発火したか。発火したら次の期限を `now` から数え直す (寝過ごした分を連打しない)。
    pub fn take_due(&mut self, now: Instant) -> bool {
        match self.next {
            Some(at) if at <= now => {
                self.next = Some(now + self.interval);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 止まっている間は発火せず_期限を過ぎたら_1_回だけ発火する() {
        let mut t = ThreadTimer::new(10);
        assert_eq!(t.deadline(), None);
        assert!(!t.take_due(Instant::now() + Duration::from_secs(1)));
        t.sync(true);
        let at = t.deadline().unwrap();
        assert!(!t.take_due(at - Duration::from_millis(1)));
        let late = at + Duration::from_millis(100);
        assert!(t.take_due(late));
        assert!(!t.take_due(late), "寝過ごした分を連打しない");
        assert_eq!(t.deadline(), Some(late + Duration::from_millis(10)));
        t.sync(false);
        assert_eq!(t.deadline(), None);
    }
}
