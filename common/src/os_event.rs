//! auto-reset event — Win32 の auto-reset event と同じ意味の、スレッド / プロセス間の起こし。
//!
//! `set` は寝ている待ち手を 1 人起こし、誰も寝ていなければ次の `wait` まで signal を残す (1 つまで。積み増さない)。
//! `wait` は signal を消費して戻る。**待ち手は 1 つの event につき 1 人に限る** — Linux の実装は、起こされた待ち手が
//! signal を消費する前に来た 2 回目の `set` を 1 回にまとめる (Win32 の `SetEvent` は待ち手を 1 人ずつ原子的に
//! 解放するので、待ち手が 2 人なら 2 回の `set` で 2 人起きる)。使っている箇所 (worker の wake / done) はどれも
//! 待ち手 1 人。待つ側は「寝る印を立ててから条件を見直す」、起こす側は「条件を書いてから印を
//! 読む」(Dekker 型) の組で使う前提で、起きた後の判定は必ず条件で行う (残った signal で空振りしても寝直すだけ)。
//!
//! - [`Event`]: 同じプロセスの中だけ (名前なし)。
//! - [`NamedEvent`]: 名前でプロセスをまたぐ。**名前の持ち主 (`create`) は 1 人**で、その世代の間ずっと持ち続ける
//!   (daw_gui の worker pool の世代 — `common::plugin_ref` の命名契約)。子は `open` する。
//!
//! 実装: Windows は Event object (`CreateEventA` の auto-reset)。Linux は 32 bit の word を futex で待つ
//! (0 = signal なし / 1 = あり)。`NamedEvent` の word は名前つき共有メモリ ([`crate::shmem::NamedShmem`]) に置き、
//! 共有 mapping の futex はプロセスをまたいで効く (`FUTEX_PRIVATE_FLAG` を付けない)。[`Event`] (プロセスの中だけ)
//! は `FUTEX_PRIVATE_FLAG` を付ける (kernel が mapping を引かずに済む。std の `Mutex` / `Condvar` と同じ)。
//!
//! RT から呼んでよい: `set` / `wait` は確保もロックもしない (Linux は atomic と futex の syscall だけ)。

/// [`Event::wait`] / [`NamedEvent::wait`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    /// signal を受けた (消費した)。
    Signaled,
    /// 期限までに signal が来なかった。
    TimedOut,
    /// 待ち自体が失敗した (handle の故障など)。
    Failed,
}

#[cfg(windows)]
mod imp {
    use std::ffi::CString;

    use anyhow::{Context, Result};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{CreateEventA, INFINITE, SetEvent, WaitForSingleObject};
    use windows::core::PCSTR;

    use super::WaitOutcome;

    /// auto-reset / 初期状態は signal なし。名前なしなら `name` = None。既存名なら同じ object を開く
    /// (`CreateEventA` は既存名でも成功して同じ kernel object の handle を返す)。
    fn create_event(name: Option<&str>) -> Result<HANDLE> {
        let cname = name
            .map(|n| CString::new(n).with_context(|| format!("event name has interior NUL: {n}")))
            .transpose()?;
        let pname = cname.as_ref().map_or(PCSTR::null(), |c| PCSTR(c.as_ptr().cast()));
        unsafe { CreateEventA(None, false, false, pname) }
            .with_context(|| format!("CreateEventA({})", name.unwrap_or("<anonymous>")))
    }

    pub struct Raw(HANDLE);

    // kernel object の handle はスレッドに縛られない。中身の同期は kernel が持つ。
    unsafe impl Send for Raw {}
    unsafe impl Sync for Raw {}

    impl Raw {
        pub fn anonymous() -> Result<Self> {
            create_event(None).map(Self)
        }

        pub fn create_named(name: &str) -> Result<Self> {
            create_event(Some(name)).map(Self)
        }

        /// Windows の named event は create-or-open なので開く側も同じ呼び出し。
        pub fn open_named(name: &str) -> Result<Self> {
            create_event(Some(name)).map(Self)
        }

        pub fn handle(&self) -> HANDLE {
            self.0
        }

        pub fn set(&self) {
            unsafe {
                let _ = SetEvent(self.0);
            }
        }

        pub fn wait(&self, timeout_ms: u32) -> WaitOutcome {
            // INFINITE (0xFFFF_FFFF) は「待ち続ける」の特殊値なので、実数の期限はその手前で頭打ちにする。
            let r = unsafe { WaitForSingleObject(self.0, timeout_ms.min(INFINITE - 1)) };
            if r == WAIT_OBJECT_0 {
                WaitOutcome::Signaled
            } else if r == WAIT_TIMEOUT {
                WaitOutcome::TimedOut
            } else {
                WaitOutcome::Failed
            }
        }

        pub fn wait_forever(&self) -> WaitOutcome {
            let r = unsafe { WaitForSingleObject(self.0, INFINITE) }; // arch-lint: allow-infinite
            if r == WAIT_OBJECT_0 { WaitOutcome::Signaled } else { WaitOutcome::Failed }
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use anyhow::Result;

    use super::WaitOutcome;
    use crate::shmem::NamedShmem;

    /// futex で待つ word の置き場。
    enum Word {
        /// 同じプロセスの中。`Box` でアドレスを固定する (待ち手は `&Raw` 越しに同じ word を見る)。
        Local(Box<AtomicU32>),
        /// 名前つき共有メモリの先頭 4 byte (page 境界 = 4 byte 境界)。
        Shared(NamedShmem),
    }

    pub struct Raw(Word);

    impl Raw {
        pub fn anonymous() -> Result<Self> {
            Ok(Self(Word::Local(Box::new(AtomicU32::new(0)))))
        }

        /// 名前の持ち主として作る (既存名なら失敗。drop で名前を消す — `NamedShmem` の寿命)。
        pub fn create_named(name: &str) -> Result<Self> {
            let shmem = NamedShmem::create(name, std::mem::size_of::<AtomicU32>())?;
            // 作りたての共有メモリは 0 埋め (ftruncate) = signal なし。
            Ok(Self(Word::Shared(shmem)))
        }

        pub fn open_named(name: &str) -> Result<Self> {
            Ok(Self(Word::Shared(NamedShmem::open(name, std::mem::size_of::<AtomicU32>())?)))
        }

        fn word(&self) -> &AtomicU32 {
            match &self.0 {
                Word::Local(w) => w,
                // SAFETY: mapping は 4 byte 以上 (create / open が確かめた) で page 境界に置かれ、`self` より長く
                // 生きる。中身は atomic としてだけ読み書きする (相手のプロセスも同じ)。
                Word::Shared(shmem) => unsafe { &*shmem.as_ptr().cast::<AtomicU32>() },
            }
        }

        /// プロセスの中だけの word か (`FUTEX_PRIVATE_FLAG` を付けてよいか)。
        fn private(&self) -> bool {
            matches!(self.0, Word::Local(_))
        }

        pub fn set(&self) {
            let w = self.word();
            // 0 → 1 にしたときだけ起こす: word が 1 の間は誰も寝られない (futex は値が 0 のときだけ寝る)。
            if w.swap(1, Ordering::SeqCst) == 0 {
                futex::wake_one(w, self.private());
            }
        }

        pub fn wait(&self, timeout_ms: u32) -> WaitOutcome {
            self.wait_until(Some(Instant::now() + Duration::from_millis(u64::from(timeout_ms))))
        }

        pub fn wait_forever(&self) -> WaitOutcome {
            self.wait_until(None)
        }

        fn wait_until(&self, deadline: Option<Instant>) -> WaitOutcome {
            let w = self.word();
            loop {
                if w.compare_exchange(1, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                    return WaitOutcome::Signaled;
                }
                let left = match deadline {
                    Some(d) => match d.checked_duration_since(Instant::now()) {
                        Some(left) if !left.is_zero() => Some(left),
                        _ => return WaitOutcome::TimedOut,
                    },
                    None => None,
                };
                // 値が変わった (EAGAIN) / 起こされた / signal 割り込み (EINTR) / 時間切れ はどれも頭の見直しへ戻る。
                if futex::wait_while(w, 0, left, self.private()).is_err() {
                    return WaitOutcome::Failed;
                }
            }
        }
    }

    /// Linux の futex(2)。`private` = `FUTEX_PRIVATE_FLAG` を付ける (プロセスの中だけの word)。付けない word は
    /// 共有 mapping 越しにプロセスをまたいで効く。
    mod futex {
        use std::sync::atomic::AtomicU32;
        use std::time::Duration;

        fn op(base: libc::c_int, private: bool) -> libc::c_int {
            if private { base | libc::FUTEX_PRIVATE_FLAG } else { base }
        }

        /// `*word == expected` の間だけ寝る (最長 `timeout`)。値が違う / 起こされた / 割り込み / 時間切れは `Ok`
        /// (呼び側が word を見直す)。それ以外の失敗だけ `Err`。
        pub fn wait_while(word: &AtomicU32, expected: u32, timeout: Option<Duration>, private: bool) -> Result<(), ()> {
            let ts = timeout.map(|t| libc::timespec {
                tv_sec: libc::time_t::try_from(t.as_secs()).unwrap_or(libc::time_t::MAX),
                tv_nsec: libc::c_long::from(t.subsec_nanos() as i32),
            });
            let ts_ptr = ts.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
            // SAFETY: `word` は生きた 4 byte の atomic。timeout は相対時間 (FUTEX_WAIT は CLOCK_MONOTONIC)。
            let r = unsafe {
                libc::syscall(libc::SYS_futex, word.as_ptr(), op(libc::FUTEX_WAIT, private), expected, ts_ptr, std::ptr::null::<u32>(), 0)
            };
            if r == 0 {
                return Ok(());
            }
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EAGAIN | libc::EINTR | libc::ETIMEDOUT) => Ok(()),
                _ => Err(()),
            }
        }

        pub fn wake_one(word: &AtomicU32, private: bool) {
            // SAFETY: 同上。起こす相手が居なくても害は無い。
            unsafe {
                libc::syscall(libc::SYS_futex, word.as_ptr(), op(libc::FUTEX_WAKE, private), 1, std::ptr::null::<libc::timespec>(), std::ptr::null::<u32>(), 0);
            }
        }
    }
}

/// 同じプロセスの中の auto-reset event (名前なし)。module doc。
pub struct Event(imp::Raw);

impl Event {
    pub fn new() -> anyhow::Result<Self> {
        imp::Raw::anonymous().map(Self)
    }

    pub fn set(&self) {
        self.0.set();
    }

    pub fn wait(&self, timeout_ms: u32) -> WaitOutcome {
        self.0.wait(timeout_ms)
    }

    /// 期限なしで待つ。arch 不変条件 4: RT が **他プロセスの完了** をこれで待ってはいけない。
    pub fn wait_forever(&self) -> WaitOutcome {
        self.0.wait_forever()
    }

    /// Windows: 他の待ち (`MsgWaitForMultipleObjectsEx` で message と一緒に待つ等) に渡す handle。`self` より長く
    /// 使わないこと。
    #[cfg(windows)]
    pub fn raw_handle(&self) -> windows::Win32::Foundation::HANDLE {
        self.0.handle()
    }
}

/// 名前でプロセスをまたぐ auto-reset event。module doc。
pub struct NamedEvent(imp::Raw);

impl NamedEvent {
    /// 名前の持ち主として作る。持ち主が落とすと名前が消える (開いている側の event は生き続ける)。
    /// Linux では既存名なら失敗する (名前は世代入りで再利用しない — `common::plugin_ref` の命名契約)。
    pub fn create(name: &str) -> anyhow::Result<Self> {
        imp::Raw::create_named(name).map(Self)
    }

    /// 持ち主が作った event を開く。
    pub fn open(name: &str) -> anyhow::Result<Self> {
        imp::Raw::open_named(name).map(Self)
    }

    pub fn set(&self) {
        self.0.set();
    }

    pub fn wait(&self, timeout_ms: u32) -> WaitOutcome {
        self.0.wait(timeout_ms)
    }

    /// 期限なしで待つ。arch 不変条件 4: RT が **他プロセスの完了** をこれで待ってはいけない。
    pub fn wait_forever(&self) -> WaitOutcome {
        self.0.wait_forever()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn signal_は次の_wait_まで残り_1_回で消費される() {
        let ev = Event::new().unwrap();
        ev.set();
        ev.set(); // 積み増さない
        assert_eq!(ev.wait(0), WaitOutcome::Signaled);
        assert_eq!(ev.wait(10), WaitOutcome::TimedOut);
    }

    #[test]
    fn 寝ている待ち手を起こす() {
        let ev = Arc::new(Event::new().unwrap());
        let waiter = {
            let ev = Arc::clone(&ev);
            std::thread::spawn(move || ev.wait(5_000))
        };
        std::thread::sleep(Duration::from_millis(20));
        let t0 = Instant::now();
        ev.set();
        assert_eq!(waiter.join().unwrap(), WaitOutcome::Signaled);
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn 期限で戻る() {
        let ev = Event::new().unwrap();
        let t0 = Instant::now();
        assert_eq!(ev.wait(30), WaitOutcome::TimedOut);
        assert!(t0.elapsed() >= Duration::from_millis(25));
    }

    /// 持ち主と開いた側が同じ event を見る (同一プロセス内で 2 つ開いて代用 — 共有 mapping の futex は
    /// mapping が別でも同じ物理ページで効く)。
    #[test]
    fn named_は持ち主と開いた側で同じ_event() {
        let name = format!("daw01_os_event_test_{}", std::process::id());
        let owner = NamedEvent::create(&name).unwrap();
        let opened = Arc::new(NamedEvent::open(&name).unwrap());
        let waiter = {
            let opened = Arc::clone(&opened);
            std::thread::spawn(move || opened.wait(5_000))
        };
        std::thread::sleep(Duration::from_millis(20));
        owner.set();
        assert_eq!(waiter.join().unwrap(), WaitOutcome::Signaled);
        opened.set();
        assert_eq!(owner.wait(0), WaitOutcome::Signaled);
    }
}
