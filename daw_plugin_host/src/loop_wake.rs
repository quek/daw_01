//! plugin-main スレッドを他のスレッド (pipe の受信 = tokio) から起こす口。
//!
//! - Windows: plugin-main は自分のスレッドの message queue を `GetMessageW` で待つので、そこへ
//!   [`crate::WM_COMMAND_WAKE`] を post する。
//! - Linux: plugin-main は `poll(2)` で待つ (`crate::os_loop`) ので、その集合に入れた eventfd を書く。
//!
//! [`pair`] は **plugin-main スレッドの上で** 呼ぶ (Windows はそのスレッドの id を宛先にする)。[`Wake`] を他の
//! スレッドへ渡し、[`Inbox`] は plugin-main が持つ。

use anyhow::Result;

/// 他のスレッドから plugin-main を起こす口 (何度 clone してもよい)。
#[derive(Clone)]
pub(crate) struct Wake(imp::Wake);

impl Wake {
    pub(crate) fn wake(&self) {
        self.0.wake();
    }
}

/// plugin-main が待つ側 (Windows は message queue そのものなので中身が無い)。
pub(crate) struct Inbox(#[cfg_attr(windows, allow(dead_code))] imp::Inbox);

#[cfg(target_os = "linux")]
impl Inbox {
    /// poll の集合に入れる fd (読めるようになったら [`Self::drain`])。
    pub(crate) fn fd(&self) -> std::os::fd::RawFd {
        self.0.fd()
    }

    /// 溜まった起こしを読み捨てる (何回起こされても 1 回の見直しで足りる)。
    pub(crate) fn drain(&self) {
        self.0.drain();
    }
}

/// 呼んだスレッド (plugin-main) を起こす口と、待つ側の組を作る。
pub(crate) fn pair() -> Result<(Wake, Inbox)> {
    let (w, i) = imp::pair()?;
    Ok((Wake(w), Inbox(i)))
}

#[cfg(windows)]
mod imp {
    use anyhow::Result;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;

    #[derive(Clone)]
    pub struct Wake {
        thread_id: u32,
    }

    impl Wake {
        pub fn wake(&self) {
            // SAFETY: スレッド id と値渡しの引数だけ。宛先が既に終わっていれば失敗するだけ。
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, crate::WM_COMMAND_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub struct Inbox;

    pub fn pair() -> Result<(Wake, Inbox)> {
        // SAFETY: TEB を読むだけの呼び出し。
        let thread_id = unsafe { GetCurrentThreadId() };
        Ok((Wake { thread_id }, Inbox))
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::sync::Arc;

    use anyhow::Result;

    #[derive(Clone)]
    pub struct Wake(Arc<OwnedFd>);

    impl Wake {
        pub fn wake(&self) {
            let one: u64 = 1;
            // SAFETY: 生きた eventfd に 8 byte 書くだけ (counter が溢れる手前なら EAGAIN で、起こしは既に溜まっている)。
            unsafe {
                libc::write(self.0.as_raw_fd(), std::ptr::from_ref(&one).cast(), 8);
            }
        }
    }

    pub struct Inbox(Arc<OwnedFd>);

    impl Inbox {
        pub fn fd(&self) -> RawFd {
            self.0.as_raw_fd()
        }

        pub fn drain(&self) {
            let mut n: u64 = 0;
            // SAFETY: 非 blocking の eventfd から 8 byte 読むだけ (空なら EAGAIN)。
            unsafe {
                libc::read(self.0.as_raw_fd(), std::ptr::from_mut(&mut n).cast(), 8);
            }
        }
    }

    pub fn pair() -> Result<(Wake, Inbox)> {
        // SAFETY: 引数は flag だけ。戻り値は新しい fd か -1。
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: いま作った fd の所有権を移す。
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        Ok((Wake(Arc::clone(&fd)), Inbox(fd)))
    }
}
