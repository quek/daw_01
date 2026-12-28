//! r.md #61: OS / 端末からの終了要求を、✕ と同じ通常の終了シーケンス ([`crate::shutdown`]) に流す。
//!
//! 終了要求はシグナルで来る:
//! - ログアウト / シャットダウン: systemd がセッションのプロセスへ `SIGTERM` を送り、猶予の後 `SIGKILL`
//!   (`systemd.kill(5)` の既定 `KillSignal=SIGTERM`)。
//! - 端末: Ctrl+C が `SIGINT`、端末を閉じると `SIGHUP`。
//!
//! 既定の処理 (即死) では未保存確認も子プロセスの片付けも通らないので、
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
//! (`AppData::request_quit` が重ねて開かない)、確認を Cancel したら次の要求でまた確認が出る。event loop がエラーで
//! 終わった後の要求は、控えを書く時間 ([`arm_backstop`] が上限を持つ) を残すために見送る。子は親の死で終わる
//! (`crate::job` の PDEATHSIG。子孫は残りうる)。
//!
//! 待たずに終えるときと、期限を過ぎた終了シーケンスの最後は [`terminate_now`] (`_exit(2)`) で終える。普通の
//! `exit(3)` は共有ライブラリの終了処理を呼び、動画の encoder (NVENC) を閉じている途中だと NVIDIA のライブラリが
//! それと待ち合って、プロセスが残る。終了シーケンスに入っていれば、未保存の中身は書き終えている
//! (`handler::hold_over` / 確認モーダルの保存) ので、飛ばしても失わない。入る前なら最後の autosave が残る。

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, mpsc};
use std::time::Duration;

use crate::app_event_sender::AppEventSender;

use crate::event::AppEvent;
use crate::shutdown::QuitRequest;

/// 終了要求を流す先 (窓ができたら [`install`] が入れる)。
static PROXY: OnceLock<AppEventSender> = OnceLock::new();
/// 終了シーケンス (未保存の確認の後) に入ったか ([`shutdown_began`])。戻らない。
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
/// ログの書き手 ([`hold_log_guard`])。落とすと書き切る。
static LOG: Mutex<Option<Box<dyn Any + Send>>> = Mutex::new(None);

/// 子を待つ期限 ([`crate::shutdown::DRAIN_TIMEOUT`]) の後、残りの片付け (復旧ファイルの削除 / 子の強制終了 / 共有メモリ /
/// 窓の位置の保存) に与える時間。これも過ぎたら片付けの途中でも終える。
const CLEANUP_GRACE: Duration = Duration::from_secs(2);
/// 終える直前のログを待つ上限。
const LAST_LOG_LIMIT: Duration = Duration::from_millis(1500);
/// 終了が固まって打ち切ったときの終了コード (`--smoke-test` の watchdog と同じ)。失敗のコードで終わる途中だったら、そちら。
const EXIT_STUCK: i32 = 2;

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
        terminate_now(128 + sig, move || {
            tracing::info!(signal = name, "termination requested before the main window exists; exiting");
        });
    };
    if SHUTTING_DOWN.load(Ordering::Acquire) {
        terminate_now(128 + sig, move || {
            tracing::warn!(signal = name, "termination requested again while shutting down; exiting now");
        });
    }
    tracing::info!(signal = name, "termination requested; starting the shutdown sequence");
    if proxy.send_event(AppEvent::Quit(QuitRequest::USER)).is_err() {
        terminate_now(128 + sig, || ());
    }
}

/// 窓ができたら、終了要求を event loop へ流すようにする。
pub fn install(proxy: AppEventSender) {
    let _ = PROXY.set(proxy);
}

/// 終了シーケンス (`AppData::begin_shutdown`) に入った。以後の終了シグナルは待たずにプロセスを終える。
pub fn shutdown_began(exit_code: u8) {
    SHUTTING_DOWN.store(true, Ordering::Release);
    arm_backstop(exit_code, crate::shutdown::DRAIN_TIMEOUT);
}

/// main thread が片付けの途中で何かを待ったまま戻らなくても、今から `limit` + [`CLEANUP_GRACE`] でプロセスを終える。窓が無い
/// (`--script` / テスト) ときは見張らない: 終わった後もプロセスは続き、終了コードは呼び出し側が決める。
pub fn arm_backstop(exit_code: u8, limit: Duration) {
    if PROXY.get().is_none() {
        return;
    }
    let watch = move || {
        std::thread::sleep(limit + CLEANUP_GRACE);
        terminate_now(if exit_code == 0 { EXIT_STUCK } else { i32::from(exit_code) }, || {
            tracing::error!("shutdown is stuck past its deadline; exiting without the remaining cleanup");
        });
    };
    if let Err(e) = std::thread::Builder::new().name("shutdown backstop".into()).spawn(watch) {
        tracing::warn!(error = %e, "no backstop for a stuck shutdown");
    }
}

/// ログの書き手を預かる。返した値を `main` の終わりまで持つ (落とすと書き切る)。[`terminate_now`] もここから書き切る。
#[must_use]
pub fn hold_log_guard(guard: impl Any + Send) -> LogGuard {
    *LOG.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(guard));
    LogGuard(())
}

/// [`hold_log_guard`]。
pub struct LogGuard(());

impl Drop for LogGuard {
    fn drop(&mut self) {
        flush_log();
    }
}

fn flush_log() {
    drop(LOG.lock().unwrap_or_else(PoisonError::into_inner).take());
}

/// 後始末 (`atexit` / 共有ライブラリの終了処理 / drop) を通さずにプロセスを終える。どのスレッドからでも呼べる。戻らない。
/// `last_words` = 最後に出すログ。書き切ってから終えるが、ログの出力先が詰まっていれば [`LAST_LOG_LIMIT`] で諦める。
pub fn terminate_now(code: i32, last_words: impl FnOnce() + Send + 'static) -> ! {
    let (written, wait) = mpsc::channel::<()>();
    let _ = std::thread::Builder::new().name("last words".into()).spawn(move || {
        last_words();
        flush_log();
        drop(written);
    });
    let _ = wait.recv_timeout(LAST_LOG_LIMIT);
    // SAFETY: 後始末を通さずにプロセスを終える (戻らない)。
    unsafe { libc::_exit(code) }
}
