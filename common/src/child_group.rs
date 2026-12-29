//! 起こした子プロセスを、その子孫ごと片付けるための部品。子は [`enter`] で自分の process group の主になる。daw_gui の job
//! (`daw_gui::job`) と、daw_plugin_host の走査 (`daw_plugin_host::scan_worker`) が使う。

/// 子が終わったか。**回収しない** ([`kill_with_descendants`] が後で要る)。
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

/// まだ回収していない子を、子孫 (子の process group を抜けていないもの) ごと殺して回収する。
/// 子がもう終わっていれば残った子孫だけ。
///
/// `child` は回収前であること: 回収するまで pid = pgid が別のプロセスの番号になることは無い。
pub fn kill_with_descendants(child: &mut std::process::Child) {
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        kill_group(pid);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 子の process group ([`enter`] で主 = 子) ごと SIGKILL。`pid` がまだその子の番号である間だけ呼ぶ。
pub fn kill_group(pid: libc::pid_t) {
    // SAFETY: signal を送るだけ。
    unsafe { libc::kill(-pid, libc::SIGKILL) };
}

/// fork の後、exec の前に子の中で走る (**async-signal-safe な system call だけ**: prctl / getppid / setpgid /
/// sigprocmask / _exit)。
///
/// 1. 親 (正確には fork したスレッド) が死んだら SIGKILL。prctl の
///    前に親が死んでいたら signal は来ない (prctl(2)) ので、もう親が替わっていれば自分で終わる。
/// 2. 自分の process group を作る: 端末の Ctrl+C / 端末を閉じた SIGHUP は前面の group にだけ届き、子には届かない。殺すときは
///    group ごと (子孫も) 殺せる。
/// 3. signal mask を空に戻す: daw_gui は終了シグナルを block している (`session_end`) が、std はそれを子へ
///    引き継ぐので、戻さないと子と孫が SIGTERM を永久に受け取らない。
pub fn enter(parent: libc::pid_t, empty: &libc::sigset_t) -> std::io::Result<()> {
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
