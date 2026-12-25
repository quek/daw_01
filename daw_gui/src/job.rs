//! 子プロセスの **backstop** (daw_audio / daw_plugin_host / VOICEVOX engine / plugin の scan・probe)。
//!
//! 子は必ず [`JobHandle::spawn`] / [`JobHandle::spawn_std`] で起こす (起こしてから入れる、ではない — Linux は
//! 起こすときにしか印を付けられない)。job を閉じる ([`JobHandle::close`] / drop) と中の子は全部殺され、daw_gui が
//! crash しても殺される。**子孫 (子が起こしたプロセス) の扱いは OS で違う** (下)。
//!
//! (r.md #61) **これは正常終了の主経路ではない**。正常終了では [`crate::shutdown`] のシーケンスが子へ
//! `Shutdown` を送り、子が自分でプラグインを畳んで exit する。job が実際に何かを殺すのは
//!
//! - daw_gui が crash / hang して [`JobHandle::close`] に到達しなかった場合
//! - 子が [`crate::shutdown::DRAIN_TIMEOUT`] 内に exit しなかった場合
//! - VOICEVOX engine (= 明示 kill の口を持たない経路で残ったとき)
//!
//! の 3 つだけ。
//!
//! # OS ごとの仕組み
//!
//! - **Windows**: Job Object に `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` を立てる。handle を閉じた瞬間 (daw_gui が
//!   落ちて OS が閉じたときも) に Job 内の全プロセスが `TerminateProcess` される (MSDN: "Causes all processes
//!   associated with the job to terminate when the last handle to the job is closed")。
//! - **Linux**: 子に `PR_SET_PDEATHSIG(SIGKILL)` を付ける (親が死んだら kernel が子を SIGKILL)。ただしこの「親」は
//!   **fork したスレッド**で (prctl(2): "the parent thread"、親プロセスではない)、VOICEVOX のように使い捨ての
//!   スレッドから起こすと、そのスレッドが終わった瞬間に子も殺される。だから spawn は job が持つ **専用の
//!   spawner スレッド** で行い、そのスレッドは job を閉じるまで終わらない。子はそれぞれ自分の process group を
//!   作り (`imp::enter_job`)、閉じるときはその group ごと SIGKILL する (子孫も、group を抜けていなければ死ぬ)。
//!   **daw_gui が crash したときに死ぬのは子だけ**: PDEATHSIG は子孫に届かないので、子が起こした子孫 (プラグインの
//!   helper、VOICEVOX のエディタが起こしたエンジン) は残りうる (Windows の Job Object は子孫も殺す。同じことを
//!   するには cgroup が要る — docs/linux.md)。

use anyhow::Result;

/// 子プロセスを入れる job。module doc。
pub struct JobHandle(imp::Job);

impl JobHandle {
    pub fn new() -> Result<Self> {
        imp::Job::new().map(Self)
    }

    /// `cmd` を job の中に起こす (tokio の子。tokio runtime の中から呼ぶこと)。job が閉じていれば起こさない (`Err`)。
    pub fn spawn(&self, cmd: tokio::process::Command) -> Result<tokio::process::Child> {
        self.0.spawn(cmd)
    }

    /// `cmd` を job の中に起こす (std の子 — VOICEVOX engine や scan のように tokio に依らないもの)。
    pub fn spawn_std(&self, cmd: std::process::Command) -> Result<std::process::Child> {
        self.0.spawn_std(cmd)
    }

    /// (r.md #61) job を閉じる = **残っているプロセスを強制終了する**。冪等 (2 度目以降は no-op)。
    ///
    /// 正常終了ではここに来る時点で daw_audio / daw_plugin_host は既に自力 exit しているので空振りする。
    /// 実際に効くのは VOICEVOX engine と、期限内に終われなかった子だけ。
    pub fn close(&self) {
        self.0.close();
    }
}

/// [`JobHandle::spawn_std`] の子が終わったか。**回収しない** ([`kill_with_descendants`] が後で要る)。
pub fn has_exited(child: &mut std::process::Child) -> std::io::Result<bool> {
    imp::has_exited(child)
}

/// [`JobHandle::spawn_std`] の、まだ回収していない子を、子孫 (子の process group を抜けていないもの) ごと殺して回収する。
/// 子がもう終わっていれば残った子孫だけ。Windows では子だけ。
pub fn kill_with_descendants(child: &mut std::process::Child) {
    imp::kill_descendants(child);
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        // 明示 `close()` を忘れた経路 (panic / script mode の早期 return) の保険。
        self.close();
    }
}

#[cfg(windows)]
mod imp {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Mutex;

    use anyhow::{Context, Result};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    pub struct Job {
        /// `close()` を `&self` で呼べるように内部可変。**閉じたら `None`** になるので二重 `CloseHandle` が起きない。
        ///
        /// 旧実装は `handle: HANDLE` を素で持ち Drop でのみ閉じていたため、「いつ子が kill されるか」が
        /// `Arc<JobHandle>` の refcount という暗黙知に依存していた。明示 `close()` でその依存を消す。
        handle: Mutex<Option<HANDLE>>,
    }

    // `HANDLE` は `*mut c_void`。Mutex で排他しており、Win32 の job API は我々が行う操作についてスレッドセーフ。
    // handle をデリファレンスすることは無い。
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    pub fn has_exited(child: &mut std::process::Child) -> std::io::Result<bool> {
        child.try_wait().map(|status| status.is_some())
    }

    /// 子孫は job を閉じるときに死ぬ。
    pub fn kill_descendants(_: &std::process::Child) {}

    impl Job {
        pub fn new() -> Result<Self> {
            let handle = unsafe { CreateJobObjectW(None, None) }.context("CreateJobObjectW failed")?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let info_size = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                .expect("JOBOBJECT_EXTENDED_LIMIT_INFORMATION size fits in u32");
            unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&info).cast(),
                    info_size,
                )
            }
            .context("SetInformationJobObject failed")?;
            Ok(Self { handle: Mutex::new(Some(handle)) })
        }

        /// 起こした子 (`raw` = プロセスの handle) を job に入れる。入れられなければ `Err` (呼び側が子を殺す)。
        fn assign(&self, raw: HANDLE) -> Result<()> {
            let guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
            let job = guard.ok_or_else(|| anyhow::anyhow!("job object already closed"))?;
            unsafe { AssignProcessToJobObject(job, raw) }.context("AssignProcessToJobObject failed")
        }

        pub fn spawn(&self, mut cmd: tokio::process::Command) -> Result<tokio::process::Child> {
            let mut child = cmd.spawn().context("failed to spawn child process")?;
            let raw = child.raw_handle().ok_or_else(|| anyhow::anyhow!("child has no Windows HANDLE"));
            if let Err(e) = raw.and_then(|raw| self.assign(HANDLE(raw))) {
                // job に入れられない子を残すと backstop が効かない孤児になる。
                let _ = child.start_kill();
                return Err(e);
            }
            Ok(child)
        }

        pub fn spawn_std(&self, mut cmd: std::process::Command) -> Result<std::process::Child> {
            let mut child = cmd.spawn().context("failed to spawn child process")?;
            if let Err(e) = self.assign(HANDLE(child.as_raw_handle())) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            Ok(child)
        }

        pub fn close(&self) {
            let mut guard = self.handle.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(handle) = guard.take() {
                tracing::info!("closing job object (backstop kill for anything still alive)");
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::sync::Mutex;
    use std::sync::mpsc;

    use anyhow::{Context, Result};

    type Reply<T> = mpsc::SyncSender<std::io::Result<T>>;

    /// spawner スレッドへの依頼。
    enum Request {
        Std(std::process::Command, Reply<std::process::Child>),
        Tokio(tokio::process::Command, tokio::runtime::Handle, Reply<tokio::process::Child>),
    }

    pub struct Job {
        /// 閉じたら `None`。spawn はこの lock の中で行う (閉じている最中に起こした子を取りこぼさない)。
        live: Mutex<Option<Live>>,
    }

    struct Live {
        /// spawner スレッドへの口。落とすとスレッドが終わる (= その子に PDEATHSIG が飛ぶ)。
        tx: mpsc::Sender<Request>,
        /// 起こした子。閉じるときに、その process group ごと SIGKILL する。
        members: Vec<Member>,
    }

    /// 起こした子 1 つ。子は自分の process group の主 (pgid = pid、fork の後で `setpgid(0, 0)`)。
    struct Member {
        pid: libc::pid_t,
        /// 子が終わったかを pid の再利用と無関係に見る口 (終わると読めるようになる — pidfd_open(2))。
        pidfd: OwnedFd,
    }

    pub fn has_exited(child: &std::process::Child) -> std::io::Result<bool> {
        // SAFETY: siginfo_t は全 0 が有効な値。
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `WNOWAIT` = 回収せずに見るだけ、`WNOHANG` = 待たない。
        let res = unsafe {
            libc::waitid(libc::P_PID, child.id(), &raw mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT)
        };
        if res != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: waitid が埋めた (まだ終わっていなければ 0 のまま)。
        Ok(unsafe { info.si_pid() } != 0)
    }

    /// `child` は回収前であること: 回収するまで pid = pgid が別のプロセスの番号になることは無い。
    pub fn kill_descendants(child: &std::process::Child) {
        if let Ok(pid) = libc::pid_t::try_from(child.id()) {
            kill_group(pid);
        }
    }

    /// 子の process group ([`enter_job`] で主 = 子) ごと SIGKILL。`pid` がまだその子の番号である間だけ呼ぶ。
    fn kill_group(pid: libc::pid_t) {
        // SAFETY: signal を送るだけ。
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }

    impl Member {
        fn track(pid: u32) -> std::io::Result<Self> {
            let pid = libc::pid_t::try_from(pid).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            Ok(Self { pid, pidfd: pidfd_open(pid)? })
        }

        fn exited(&self) -> bool {
            let mut p = libc::pollfd { fd: self.pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: 長さ 1 の pollfd、待たない。
            let ready = unsafe { libc::poll(&raw mut p, 1, 0) };
            ready > 0 && p.revents & libc::POLLIN != 0
        }

        /// 子の process group (子が起こした子孫も、group を抜けていなければ入る) ごと SIGKILL。**group 宛ては主が
        /// 生きている間だけ**: 主が終わった後の pgid は、group が空になれば別のプロセスの番号になりうる。主が
        /// 終わっていれば pidfd 宛てだけ (何も起きない)。
        fn kill(&self) {
            if !self.exited() {
                kill_group(self.pid);
            }
            // SAFETY: pidfd 宛て (pid の再利用と無関係)。group を作れなかった子 (setpgid の前に死んだ等) の保険。
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    libc::c_long::from(self.pidfd.as_raw_fd()),
                    libc::c_long::from(libc::SIGKILL),
                    std::ptr::null::<libc::siginfo_t>(),
                    0 as libc::c_ulong,
                );
            }
        }
    }

    impl Job {
        pub fn new() -> Result<Self> {
            let (tx, rx) = mpsc::channel::<Request>();
            std::thread::Builder::new()
                .name("job spawner".into())
                .spawn(move || serve(&rx))
                .context("failed to spawn the job spawner thread")?;
            Ok(Self { live: Mutex::new(Some(Live { tx, members: Vec::new() })) })
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, Option<Live>> {
            self.live.lock().unwrap_or_else(|e| e.into_inner())
        }

        pub fn spawn(&self, cmd: tokio::process::Command) -> Result<tokio::process::Child> {
            let handle = tokio::runtime::Handle::try_current().context("JobHandle::spawn needs a tokio runtime")?;
            let mut guard = self.lock();
            let live = guard.as_mut().ok_or_else(|| anyhow::anyhow!("job already closed"))?;
            live.forget_exited();
            let (reply, got) = mpsc::sync_channel(1);
            live.tx.send(Request::Tokio(cmd, handle, reply)).context("job spawner thread is gone")?;
            let mut child = got.recv().context("job spawner thread is gone")?.context("failed to spawn child process")?;
            match child.id().map(Member::track) {
                Some(Ok(member)) => {
                    live.members.push(member);
                    Ok(child)
                }
                other => {
                    let _ = child.start_kill();
                    let why = match other {
                        Some(Err(e)) => e.to_string(),
                        _ => "the child exited before it could be tracked".to_owned(),
                    };
                    Err(anyhow::anyhow!("failed to track the child in the job: {why}"))
                }
            }
        }

        pub fn spawn_std(&self, cmd: std::process::Command) -> Result<std::process::Child> {
            let mut guard = self.lock();
            let live = guard.as_mut().ok_or_else(|| anyhow::anyhow!("job already closed"))?;
            live.forget_exited();
            let (reply, got) = mpsc::sync_channel(1);
            live.tx.send(Request::Std(cmd, reply)).context("job spawner thread is gone")?;
            let mut child = got.recv().context("job spawner thread is gone")?.context("failed to spawn child process")?;
            match Member::track(child.id()) {
                Ok(member) => {
                    live.members.push(member);
                    Ok(child)
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    Err(e).context("failed to track the child in the job")
                }
            }
        }

        pub fn close(&self) {
            let Some(live) = self.lock().take() else { return };
            tracing::info!("closing job (backstop kill for anything still alive)");
            for member in &live.members {
                member.kill();
            }
            // `live.tx` が落ちて spawner スレッドが終わる。
        }
    }

    impl Live {
        /// 終わった子の pidfd を閉じる (plugin の scan / probe は使い捨ての子を何度も起こす)。pidfd は子が終わると
        /// 読めるようになる (pidfd_open(2))。
        fn forget_exited(&mut self) {
            self.members.retain(|member| !member.exited());
        }
    }

    /// spawner スレッド: 依頼を順に spawn する。job が閉じる (送り口が落ちる) まで終わらない。
    ///
    /// 子はどれも fork の後・exec の前に [`enter_job`] を通り、stdin は持たない (端末の前面に居ない process group
    /// が端末を読むと SIGTTIN で止まる。子はどれも stdin を使わない)。
    fn serve(rx: &mpsc::Receiver<Request>) {
        let parent = libc::pid_t::try_from(std::process::id()).unwrap_or(libc::pid_t::MAX);
        let mut empty: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: 局所の sigset_t を空にするだけ。
        unsafe { libc::sigemptyset(&raw mut empty) };
        let enter = move || enter_job(parent, &empty);
        while let Ok(request) = rx.recv() {
            match request {
                Request::Std(mut cmd, reply) => {
                    cmd.stdin(std::process::Stdio::null());
                    // SAFETY: closure は async-signal-safe な呼び出しだけ ([`enter_job`])。
                    unsafe { cmd.pre_exec(enter) };
                    let _ = reply.send(cmd.spawn());
                }
                Request::Tokio(mut cmd, handle, reply) => {
                    let _enter = handle.enter();
                    cmd.stdin(std::process::Stdio::null());
                    // SAFETY: 同上。
                    unsafe { cmd.pre_exec(enter) };
                    let _ = reply.send(cmd.spawn());
                }
            }
        }
    }

    /// fork の後、exec の前に子の中で走る (**async-signal-safe な system call だけ**: prctl / getppid / setpgid /
    /// sigprocmask / _exit)。
    ///
    /// 1. 親 (このスレッドではなく daw_gui — spawner スレッドは job が閉じるまで生きる) が死んだら SIGKILL。prctl の
    ///    前に親が死んでいたら signal は来ない (prctl(2)) ので、もう親が替わっていれば自分で終わる。
    /// 2. 自分の process group を作る: 端末の Ctrl+C / 端末を閉じた SIGHUP は前面の group (= daw_gui だけ) に届き、
    ///    daw_gui の終了シーケンスが子を順に畳む。job を閉じるときは group ごと (子孫も) 殺せる。
    /// 3. signal mask を空に戻す: daw_gui は終了シグナルを block している (`session_end`) が、std はそれを子へ
    ///    引き継ぐので、戻さないと子と孫が SIGTERM を永久に受け取らない。
    fn enter_job(parent: libc::pid_t, empty: &libc::sigset_t) -> std::io::Result<()> {
        // SAFETY: どれも async-signal-safe な system call。引数は局所変数か定数。
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                libc::_exit(1);
            }
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::sigprocmask(libc::SIG_SETMASK, empty, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// pidfd_open(2) (Linux 5.3 以降 — docs/linux.md)。
    fn pidfd_open(pid: libc::pid_t) -> std::io::Result<OwnedFd> {
        // SAFETY: 引数は pid と flag だけ。戻り値は新しい fd か -1。
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, libc::c_long::from(pid), 0 as libc::c_ulong) };
        let fd = libc::c_int::try_from(fd).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: いま開いた fd の所有権を移す。
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// job で起こした子は、job を閉じると殺される (使い捨てのスレッドから起こしても、そのスレッドの終了では死なない)。
    #[test]
    fn 閉じると子が殺され_起こしたスレッドが終わっても子は生きている() {
        let job = std::sync::Arc::new(JobHandle::new().unwrap());
        let job2 = std::sync::Arc::clone(&job);
        let mut child = std::thread::spawn(move || {
            let mut cmd = std::process::Command::new("sleep");
            cmd.arg("30");
            job2.spawn_std(cmd).unwrap()
        })
        .join()
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(child.try_wait().unwrap().is_none(), "起こしたスレッドが終わっても子は生きている");
        job.close();
        let status = child.wait().unwrap();
        assert!(!status.success());
        // 閉じた job では起こさない。
        assert!(job.spawn_std(std::process::Command::new("true")).is_err());
    }
}
