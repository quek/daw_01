//! r.md #61 の Linux 版: OS / 端末からの終了要求を、✕ と同じ通常の終了シーケンス ([`crate::shutdown`]) に流す。
//!
//! Linux の終了要求はシグナルで来る:
//! - ログアウト / シャットダウン: systemd がセッションのプロセスへ `SIGTERM` を送り、猶予の後 `SIGKILL`
//!   (`systemd.kill(5)` の既定 `KillSignal=SIGTERM`)。
//! - 端末: Ctrl+C が `SIGINT`、端末を閉じると `SIGHUP`。
//!
//! 既定の処理 (即死) では未保存確認も子プロセスの片付けも通らない。Windows 版 (`session_end.rs`) と同じく
//! `AppEvent::Quit(QuitRequest::USER)` を投げて通常のシーケンスに任せる (未保存なら確認が出る)。
//!
//! シグナルは handler で受けない (handler の中は async-signal-safe な処理しか書けず、event loop へ
//! 送れない)。[`block_termination_signals`] が `main` の頭 (スレッドを作る前) でプロセス全体の mask に入れ、
//! 専用スレッドが `sigwait` で受ける。mask は `std::process::Command` で起こした子にもそのまま引き継がれる
//! (std は mask を戻さない — `library/std/src/sys/process/unix/unix.rs` の "Inherit the signal mask from the
//! parent")。job の子は fork の後で空に戻す (`crate::job`)。
//!
//! event loop がまだ無い (起動途中 / 窓の無い `--script`) ときと、**終了シーケンスに入った後**の要求 (固まった
//! 終了シーケンスからの逃げ口) は待たずにプロセスを終える。未保存の確認を出している間の要求は確認に合流し
//! (`AppData::request_quit` が重ねて開かない)、確認を Cancel したら次の要求でまた確認が出る。子は job が片付ける
//! (`crate::job`)。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use winit::event_loop::EventLoopProxy;

use crate::event::AppEvent;
use crate::shutdown::QuitRequest;

/// 終了要求を流す先 (窓ができたら [`install`] が入れる)。
static PROXY: OnceLock<EventLoopProxy<AppEvent>> = OnceLock::new();
/// 終了シーケンス (未保存の確認の後) に入ったか ([`shutdown_began`])。戻らない。
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

fn signal_set() -> libc::sigset_t {
    // SAFETY: sigset_t を空で初期化してから足すだけ。
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        for s in SIGNALS {
            libc::sigaddset(&raw mut set, s);
        }
        set
    }
}

/// `main` の頭で 1 回 (**スレッドを作る前に**: mask はその後に作るスレッドへ引き継がれる。ログの書き手の
/// スレッドより前なので、失敗は戻り値で返し、呼び側がログを用意してから warn する)。終了シグナルを block し、
/// `sigwait` で受けるスレッドを立てる。
///
/// # Errors
/// block できない / スレッドを立てられない (終了シグナルで即死する — 既定の動作)。
pub fn block_termination_signals() -> Result<(), String> {
    let set = signal_set();
    // SAFETY: 呼んだスレッド (= main、まだ他のスレッドは無い) の mask を変えるだけ。
    let rc = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut()) };
    if rc != 0 {
        return Err(format!("pthread_sigmask: {}", std::io::Error::from_raw_os_error(rc)));
    }
    std::thread::Builder::new().name("termination signals".into()).spawn(move || {
        loop {
            let mut sig: libc::c_int = 0;
            // SAFETY: block 済みの集合を待つだけ。
            if unsafe { libc::sigwait(&raw const set, &raw mut sig) } != 0 {
                continue;
            }
            on_signal(sig);
        }
    })
    .map(drop)
    .map_err(|e| format!("termination signal thread: {e}"))
}

fn on_signal(sig: libc::c_int) {
    let name = match sig {
        libc::SIGTERM => "SIGTERM",
        libc::SIGINT => "SIGINT",
        libc::SIGHUP => "SIGHUP",
        _ => "signal",
    };
    let Some(proxy) = PROXY.get() else {
        tracing::info!(signal = name, "termination requested before the main window exists; exiting");
        std::process::exit(128 + sig);
    };
    if SHUTTING_DOWN.load(Ordering::Acquire) {
        tracing::warn!(signal = name, "termination requested again while shutting down; exiting now");
        std::process::exit(128 + sig);
    }
    tracing::info!(signal = name, "termination requested; starting the shutdown sequence");
    if proxy.send_event(AppEvent::Quit(QuitRequest::USER)).is_err() {
        std::process::exit(128 + sig);
    }
}

/// 窓ができたら、終了要求を event loop へ流すようにする。
pub fn install(proxy: EventLoopProxy<AppEvent>) {
    let _ = PROXY.set(proxy);
}

/// 終了シーケンス (`AppData::begin_shutdown`) に入った。以後の終了シグナルは待たずにプロセスを終える。
pub fn shutdown_began() {
    SHUTTING_DOWN.store(true, Ordering::Release);
}
