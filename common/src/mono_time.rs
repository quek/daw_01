//! プロセスをまたいで比べられる時計 (`CLOCK_MONOTONIC`)。弾いた瞬間 (daw_gui) と、その音が聞こえた瞬間 (daw_audio) を
//! 突き合わせるのに使う。

/// 今の時刻 (ナノ秒)。vDSO で読むので RT から呼んでよい。
#[must_use]
pub fn now_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `t` は書き込める timespec。`CLOCK_MONOTONIC` は Linux に必ずある。
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    let ns = i128::from(t.tv_sec) * 1_000_000_000 + i128::from(t.tv_nsec);
    u64::try_from(ns).unwrap_or(0)
}
