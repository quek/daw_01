//! 音を描くスレッドを OS の実時間スケジューリングへ入れる口 (daw_audio の worker / 書き出しの描画、plugin_host の
//! worker、デバイスのコールバック)。
//!
//! - Windows: MMCSS の "Pro Audio" task class ([`crate::mmcss`]) + `THREAD_PRIORITY_TIME_CRITICAL`。
//! - Linux: `SCHED_RR` に入れる。まず自分で `sched_setscheduler` し (`RLIMIT_RTPRIO` を持つ = `audio` group 等で
//!   設定した音響向けの環境)、断られたら rtkit (D-Bus の `org.freedesktop.RealtimeKit1`、`audio_thread_priority`)
//!   に頼む — PipeWire の module-rt と同じ順。rtkit は 1 ユーザーに 25 スレッドまで (rtkit-daemon の
//!   `--threads-per-user-max` の既定) なので、worker の多い CPU では自分で入れられる環境の方が確実。どちらも
//!   断ると普通の優先度のまま動く (Windows で MMCSS が断ったときと同じ扱い。理由はログに出す)。
//!
//! **RT の中から昇格しない (Linux)**: rtkit への依頼は D-Bus の往復で確保もする。デバイスのコールバックは
//! [`check_callback_thread`] で「入っているか」を見るだけにし、入れるのは cpal (feature `realtime-dbus` が、
//! コールバックのスレッドを RT の外から昇格させる。ALSA の plug / ioplug の PCM は cpal が入れない)。
//!
//! **`RLIMIT_RTTIME`**: rtkit は条件として、RT のスレッドが寝ずに使える CPU 時間の上限をプロセス全体に掛けさせる
//! (`audio_thread_priority` が昇格のたびに soft = 1 buffer 分 (cpal) / 50 ms (ここ)、hard = rtkit の上限 (既定
//! 200 ms) に設定する)。kernel は soft を超えたスレッドがいるとプロセスに SIGXCPU を送って soft を +1 秒し、hard を
//! 超えると **プロセスごと SIGKILL** する (`kernel/time/posix-cpu-timers.c` の `check_thread_timers`)。過負荷で
//! コールバックが寝なくなる (ALSA の `poll` が即座に戻る) と、Windows なら音切れで済むところがプロセスの死になる。
//! そこで SIGXCPU を [`rttime`] の handler で受ける: 最初の警告 (soft = 1 buffer) では soft を hard の 3/4 に
//! 張り直すだけにし、そこまで寝ずに走り続けたスレッドを `SCHED_OTHER` へ降ろす (SIGKILL より先に)。降ろした数は
//! [`rttime_demotions`] で数え、RT の外で warn する。handler は昇格する口 ([`promote`] /
//! [`check_callback_thread`]) が入れるので、プロセスごとに呼び忘れることはない。

/// これが `1` のプロセスは、音を描くスレッドを実時間スケジューリングへ入れない (Linux だけ)。ユーザーが使っている DAW と
/// 並んで走る検証用の起動 (`daw_gui::background_run`) と、cargo から起こすもの全部 (`.cargo/config.toml` の `[env]`。
/// daw_gui は子へ渡す値を自分で決めるので、`make run` の DAW は RT に入る) に立つ。
pub const NO_REALTIME_ENV: &str = "DAW01_NO_REALTIME";

static NO_REALTIME: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// [`NO_REALTIME_ENV`] を読んで覚える。[`check_callback_thread`] は RT の中なので環境を読まない — コールバックを持つ
/// プロセスは、起動の頭で 1 回呼んでおく。
pub fn init_from_env() -> bool {
    *NO_REALTIME.get_or_init(|| std::env::var_os(NO_REALTIME_ENV).is_some_and(|v| v == "1"))
}

/// 実時間スケジューリングに入れた印。作ったスレッドの上で落とすと元に戻る (既に入っていたスレッドでは何もしない)。
/// 戻すのは「呼んだスレッド」なので、別のスレッドへ渡せない (`!Send`)。
pub struct RtGuard {
    #[cfg(windows)]
    _mmcss: Option<crate::mmcss::MmcssJoin>,
    #[cfg(target_os = "linux")]
    how: linux::Promoted,
    _not_send: std::marker::PhantomData<*const ()>,
}

#[cfg(target_os = "linux")]
impl Drop for RtGuard {
    fn drop(&mut self) {
        match std::mem::replace(&mut self.how, linux::Promoted::Already) {
            linux::Promoted::Already => {}
            linux::Promoted::Direct => linux::demote_current_thread(),
            linux::Promoted::Rtkit(h) => {
                if let Err(e) = audio_thread_priority::demote_current_thread_from_real_time(h) {
                    tracing::warn!(error = %e, "real-time scheduling: demote failed");
                }
            }
        }
    }
}

/// 呼んだスレッドを実時間スケジューリングへ入れる (自分で作ったスレッドの頭で 1 回。RT の中から呼ばない)。
/// `None` = OS (MMCSS / rtkit) が断った (`label` と理由を warn 済み。普通の優先度のまま動く) か、
/// [`NO_REALTIME_ENV`] で入れないことにしている。
/// 既に入っているスレッド (ASIO ドライバーのコールバック等) は失敗ではなく、何もしない印を返す。
///
/// Windows は加えて `THREAD_PRIORITY_TIME_CRITICAL` に上げる (失敗は `label` 付きで warn して続ける)。
#[must_use]
pub fn promote(label: &str) -> Option<RtGuard> {
    #[cfg(windows)]
    {
        boost_time_critical(label);
        let mmcss = match crate::mmcss::join_pro_audio_or_already() {
            crate::mmcss::Joined::Now(join) => Some(join),
            crate::mmcss::Joined::Already => None,
            crate::mmcss::Joined::Failed => {
                tracing::warn!("{label}: real-time scheduling refused (MMCSS Pro Audio join failed)");
                return None;
            }
        };
        Some(RtGuard { _mmcss: mmcss, _not_send: std::marker::PhantomData })
    }
    #[cfg(target_os = "linux")]
    {
        rttime::install_guard();
        if init_from_env() {
            return None;
        }
        match linux::promote_current_thread() {
            Ok(how) => Some(RtGuard { how, _not_send: std::marker::PhantomData }),
            Err(why) => {
                tracing::warn!("{label}: real-time scheduling refused ({why})");
                None
            }
        }
    }
}

/// [`check_callback_thread`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackRt {
    Ok,
    /// 実時間スケジューリングに入っていない (呼び側は flag を立て、RT の外で 1 回だけ warn する)。
    NotRealtime,
}

/// デバイスのコールバックのスレッド (自分で作っていない) を、コールバックの中から実時間スケジューリングへ。
/// **RT から呼ぶ**: Windows は MMCSS の join (確保しない system call)、Linux は入っているかを見るだけ
/// (入れるのは cpal — module doc)。入れた印は戻さない (スレッドの持ち主はドライバー側)。
#[must_use]
pub fn check_callback_thread() -> CallbackRt {
    #[cfg(windows)]
    {
        match crate::mmcss::join_pro_audio_or_already() {
            crate::mmcss::Joined::Now(join) => {
                // コールバックのスレッドが生きている間ずっと入れておく (戻すとドライバーの優先度を崩す)。
                std::mem::forget(join);
                CallbackRt::Ok
            }
            crate::mmcss::Joined::Already => CallbackRt::Ok,
            crate::mmcss::Joined::Failed => CallbackRt::NotRealtime,
        }
    }
    #[cfg(target_os = "linux")]
    {
        // cpal が rtkit で入れたスレッドにも SIGXCPU の handler が要る (呼ぶのはスレッドごとに 1 回なので、
        // 最初の 1 回の `sigaction` だけが system call)。
        rttime::install_guard();
        // 入れないと決めた起動では「入っていない」は異常ではない (cpal はこの指定を知らずに入れるので、上の handler は要る)。
        if NO_REALTIME.get() == Some(&true) || linux::is_realtime() { CallbackRt::Ok } else { CallbackRt::NotRealtime }
    }
}

/// `RLIMIT_RTTIME` の守り (module doc) が実時間スケジューリングから降ろしたスレッドの数 (プロセスの起動から
/// 増える一方)。RT の外で前回の値と比べて warn する。Windows は常に 0。
#[must_use]
pub fn rttime_demotions() -> u32 {
    #[cfg(target_os = "linux")]
    {
        rttime::demotions()
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// 呼んだスレッドの OS の id (コールバックのスレッドが替わったかを見る用)。RT から呼んでよい (Linux は
/// スレッドごとに最初の 1 回だけ `gettid` の system call、以後は thread local を読む)。
#[must_use]
pub fn current_thread_id() -> u64 {
    #[cfg(windows)]
    {
        u64::from(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() })
    }
    #[cfg(target_os = "linux")]
    {
        thread_local! {
            static TID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        }
        TID.with(|tid| {
            if tid.get() == 0 {
                // SAFETY: 引数なしの system call。
                tid.set(u64::try_from(unsafe { libc::gettid() }).unwrap_or(0));
            }
            tid.get()
        })
    }
}

/// 呼んだスレッドのスタックの範囲 `[low, high)` (debug の検査用 — 「この値は呼び側のスタックに居るか」)。
/// Windows は TEB を読むだけ。Linux は glibc の `pthread_getattr_np` で、中で affinity 用の小さな確保をする
/// (**RT の検査に使うのは debug build だけ**にすること)。取れなければ `(0, 0)` (= 何も含まない範囲)。
#[must_use]
pub fn current_thread_stack() -> (usize, usize) {
    #[cfg(windows)]
    {
        let (mut low, mut high) = (0usize, 0usize);
        // SAFETY: 呼ぶスレッド自身のスタックの範囲を読むだけ (確保も待ちもしない)。
        unsafe { windows::Win32::System::Threading::GetCurrentThreadStackLimits(&raw mut low, &raw mut high) };
        (low, high)
    }
    #[cfg(target_os = "linux")]
    // SAFETY: 自スレッドの attr を取り、読んで、壊す。出力先はどれも有効な局所変数。
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &raw mut attr) != 0 {
            return (0, 0);
        }
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let ok = libc::pthread_attr_getstack(&raw const attr, &raw mut addr, &raw mut size) == 0;
        libc::pthread_attr_destroy(&raw mut attr);
        if ok { (addr as usize, addr as usize + size) } else { (0, 0) }
    }
}

/// Best-effort: 権限が無いと黙って効かないことがあるが、開発では害がない (MMCSS が本命)。
#[cfg(windows)]
fn boost_time_critical(label: &str) {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
    unsafe {
        if let Err(e) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) {
            tracing::warn!(error = ?e, "{label}: failed to raise thread priority");
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    /// `audio_thread_priority` が rtkit に頼む優先度 (`rt_linux.rs` の `RT_PRIO_DEFAULT`) と揃える — どちらの道で
    /// 入っても同じ優先度になる。
    const RT_PRIORITY: libc::c_int = 10;

    /// どう入れたか (戻し方が違う)。
    pub enum Promoted {
        /// 最初から入っていた (何もしない)。
        Already,
        /// 自分で `sched_setscheduler` した。
        Direct,
        /// rtkit に頼んだ。
        Rtkit(audio_thread_priority::RtPriorityHandle),
    }

    /// 呼んだスレッドを `SCHED_RR` へ。自分で → rtkit の順 (module doc)。`Err` = 両方の断り文句。
    pub fn promote_current_thread() -> Result<Promoted, String> {
        if is_realtime() {
            return Ok(Promoted::Already);
        }
        let param = libc::sched_param { sched_priority: RT_PRIORITY };
        // SAFETY: pid 0 = 呼んだスレッド自身、param は有効な局所変数。fork した子は SCHED_OTHER に戻る (rtkit と同じ)。
        if unsafe { libc::sched_setscheduler(0, libc::SCHED_RR | libc::SCHED_RESET_ON_FORK, &raw const param) } == 0 {
            return Ok(Promoted::Direct);
        }
        let direct = std::io::Error::last_os_error();
        // 0 frame = 「buffer の大きさは決まっていない」(crate は 1/20 秒ぶんを `RLIMIT_RTTIME` の soft limit に使う。
        // 48 kHz はその計算にしか使わない)。
        audio_thread_priority::promote_current_thread_to_real_time(0, 48_000)
            .map(Promoted::Rtkit)
            .map_err(|rtkit| format!("RLIMIT_RTPRIO: {direct}; rtkit: {rtkit}"))
    }

    /// 呼んだスレッドを `SCHED_OTHER` へ。**async-signal-safe** (system call 1 回。SIGXCPU の handler からも呼ぶ)。
    pub fn demote_current_thread() {
        let param = libc::sched_param { sched_priority: 0 };
        // SAFETY: pid 0 = 呼んだスレッド自身。下げる向きは権限が要らない。
        unsafe { libc::sched_setscheduler(0, libc::SCHED_OTHER, &raw const param) };
    }

    /// 呼んだスレッドが SCHED_FIFO / SCHED_RR に居るか。RT から呼んでよい (確保しない system call 1 回)。
    /// rtkit は `SCHED_RR | SCHED_RESET_ON_FORK` で入れ、`sched_getscheduler` はその印を OR して返す
    /// (sched_setscheduler(2)) ので、落としてから比べる。
    pub fn is_realtime() -> bool {
        // SAFETY: pid 0 = 呼んだスレッド自身。
        let policy = unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
        policy == libc::SCHED_FIFO || policy == libc::SCHED_RR
    }
}

/// `RLIMIT_RTTIME` の守り (module doc)。
#[cfg(target_os = "linux")]
mod rttime {
    use std::sync::atomic::{AtomicU32, Ordering};

    static DEMOTIONS: AtomicU32 = AtomicU32::new(0);

    pub fn demotions() -> u32 {
        DEMOTIONS.load(Ordering::Relaxed)
    }

    /// SIGXCPU の handler を入れる (プロセスで 1 回。2 回目以降は atomic を 1 つ読むだけ)。
    pub fn install_guard() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            // SAFETY: zeroed の sigaction に handler と空の mask を入れて登録するだけ。
            let failed = unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = on_sigxcpu as extern "C" fn(libc::c_int) as libc::sighandler_t;
                sa.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&raw mut sa.sa_mask);
                libc::sigaction(libc::SIGXCPU, &raw const sa, std::ptr::null_mut()) != 0
            };
            if failed {
                tracing::warn!(error = %std::io::Error::last_os_error(), "SIGXCPU handler を入れられない");
            }
        });
    }

    /// kernel は soft を超えたスレッドの上で (`current` 宛て、`PIDTYPE_TGID`) SIGXCPU を送り、soft を +1 秒して
    /// 書き戻してから届ける (`posix-cpu-timers.c` の `check_rlimit` / `check_thread_timers`) ので、handler は
    /// 超えたスレッドの上で走り、`rlim_cur - 1 秒` が今回の閾値。**async-signal-safe なものだけ**: system call
    /// (`getrlimit` / `setrlimit` / `sched_setscheduler`) と atomic。errno は戻す。
    extern "C" fn on_sigxcpu(_signal: libc::c_int) {
        // SAFETY: errno は thread local。読んで最後に戻す。
        let saved_errno = unsafe { *libc::__errno_location() };
        let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: 出力先は有効な局所変数。
        if unsafe { libc::getrlimit(libc::RLIMIT_RTTIME, &raw mut lim) } == 0 && lim.rlim_max != libc::RLIM_INFINITY {
            let late = lim.rlim_max - lim.rlim_max / 4;
            let fired_at = lim.rlim_cur.saturating_sub(1_000_000);
            if fired_at >= late {
                // 張り直した閾値まで寝ずに走った: hard (SIGKILL) より先に、このスレッドを降ろす。
                super::linux::demote_current_thread();
                DEMOTIONS.fetch_add(1, Ordering::Relaxed);
            }
            // 次の警告を hard の 3/4 で受ける (最初の警告 = 1 buffer 分は、1 回の重い buffer で来うるので降ろさない)。
            let rearm = libc::rlimit { rlim_cur: late, rlim_max: lim.rlim_max };
            // SAFETY: 入力は有効な局所変数。
            unsafe { libc::setrlimit(libc::RLIMIT_RTTIME, &raw const rearm) };
        }
        // SAFETY: 上で読んだ値を戻すだけ。
        unsafe { *libc::__errno_location() = saved_errno };
    }
}
