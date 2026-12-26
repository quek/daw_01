//! plugin-main スレッドを他のスレッド (pipe の受信 = tokio) から起こす口。plugin-main は `poll(2)` で待つ
//! (`crate::os_loop`) ので、その集合に入れた eventfd を書く。
//!
//! [`Wake`] を他のスレッドへ渡し、[`Inbox`] は plugin-main が持つ。

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

use anyhow::Result;

/// 他のスレッドから plugin-main を起こす口 (何度 clone してもよい)。
#[derive(Clone)]
pub(crate) struct Wake(Arc<OwnedFd>);

impl Wake {
    pub(crate) fn wake(&self) {
        let one: u64 = 1;
        // SAFETY: 生きた eventfd に 8 byte 書くだけ (counter が溢れる手前なら EAGAIN で、起こしは既に溜まっている)。
        unsafe {
            libc::write(self.0.as_raw_fd(), std::ptr::from_ref(&one).cast(), 8);
        }
    }
}

/// plugin-main が待つ側。
pub(crate) struct Inbox(Arc<OwnedFd>);

impl Inbox {
    /// poll の集合に入れる fd (読めるようになったら [`Self::drain`])。
    pub(crate) fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// 溜まった起こしを読み捨てる (何回起こされても 1 回の見直しで足りる)。
    pub(crate) fn drain(&self) {
        let mut n: u64 = 0;
        // SAFETY: 非 blocking の eventfd から 8 byte 読むだけ (空なら EAGAIN)。
        unsafe {
            libc::read(self.0.as_raw_fd(), std::ptr::from_mut(&mut n).cast(), 8);
        }
    }
}

/// plugin-main を起こす口と、待つ側の組を作る。
pub(crate) fn pair() -> Result<(Wake, Inbox)> {
    // SAFETY: 引数は flag だけ。戻り値は新しい fd か -1。
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: いま作った fd の所有権を移す。
    let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    Ok((Wake(Arc::clone(&fd)), Inbox(fd)))
}
