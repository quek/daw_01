//! 対話 GUI プロセスの single-instance ゲート。
//!
//! 2 つ目の daw_gui を起動しようとしたら、 既に開いているウィンドウを前面化
//! して新プロセスは即終了する (VS Code / 一般的なデスクトップアプリと同じ)。
//!
//! 仕組み:
//! - **ゲート**: `$XDG_RUNTIME_DIR/daw_01_gui.lock` の `flock(LOCK_EX | LOCK_NB)` (本人だけの tmpfs、
//!   セッションごと。プロセスが死ねば kernel が外すので stale にならない)。
//! - **前面化チャネル**: 同じ場所の Unix socket `daw_01_gui.sock`。primary が listen し、2 つ目は繋いで
//!   1 行送って終わる。primary 側の listener スレッドが受けてウィンドウを前面化する。
//!
//! `--script` / `--smoke-test[-text]` は **ゲート対象外**。 開発インスタンスを
//! 開いたまま書き出し / CI 検証を並行実行できる必要があるため (呼び出し側
//! `main.rs` で interactive 判定して acquire を skip する)。

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use anyhow::{Context, Result};

/// 置き場は IPC と同じ本人だけのディレクトリ (`common::ipc::runtime_dir`)。共有の `/tmp` に lock を置くと、
/// 他のユーザーが同じ名前の lock を握るだけでこちらが「もう起動している」と思って黙って終わる。
fn lock_path() -> Result<PathBuf> {
    Ok(common::ipc::runtime_dir()?.join("daw_01_gui.lock"))
}

fn socket_path() -> Result<PathBuf> {
    Ok(common::ipc::runtime_dir()?.join("daw_01_gui.sock"))
}

/// 前面化の要求 1 行の上限 (token は数十バイト)。
const RAISE_MAX_BYTES: u64 = 512;
/// 前面化の要求 1 本を読み切るまでの上限。何も送らない相手 1 つで受け口が詰まらないように。
const RAISE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// primary の印: lock を握り、前面化の要求を受ける socket を持つ。
pub struct Guard {
    _lock: std::fs::File,
    socket: PathBuf,
    listener: Option<UnixListener>,
}

/// 前面化の要求の受け口 ([`spawn_raise_listener`] に渡す)。
pub struct RaiseListener(UnixListener);

impl Guard {
    /// 受け口を 1 度だけ取り出す (event loop を作る closure へ move できるように `Guard` から分ける)。
    pub fn raise_listener(&mut self) -> Option<RaiseListener> {
        self.listener.take().map(RaiseListener)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

pub enum SingleInstance {
    Primary(Guard),
    AlreadyRunning,
}

pub fn acquire() -> Result<SingleInstance> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path()?)
        .context("open the single-instance lock file")?;
    let socket = socket_path()?;
    // SAFETY: 開いた fd への flock。
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(err).context("flock the single-instance lock file");
        }
        // 既に primary が居る: 前面化を頼んで終わる (繋げなくても 2 つ目は起動しない)。
        match UnixStream::connect(&socket) {
            Ok(mut s) => {
                // 'r' + (あれば) 前面化の token + 改行。token は launcher が環境変数で渡す xdg-activation の token。
                let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
                let _ = s.write_all(format!("r{token}\n").as_bytes());
            }
            Err(e) => tracing::warn!(error = %e, "another daw_gui holds the lock but its raise socket is unreachable"),
        }
        return Ok(SingleInstance::AlreadyRunning);
    }
    // lock を握った = 他に primary は居ない。前の primary が落ちて残した socket を消してから listen する。
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).context("bind the single-instance raise socket")?;
    Ok(SingleInstance::Primary(Guard { _lock: lock, socket, listener: Some(listener) }))
}

/// primary の socket で前面化の要求を待つスレッドを立てる。
pub fn spawn_raise_listener<F: Fn(Option<String>) + Send + 'static>(listener: RaiseListener, on_raise: F) -> Result<()> {
    let RaiseListener(listener) = listener;
    std::thread::Builder::new()
        .name("singleton-raise".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                if let Err(e) = stream.set_read_timeout(Some(RAISE_READ_TIMEOUT)) {
                    tracing::warn!(error = %e, "single-instance raise socket: set_read_timeout failed");
                    continue;
                }
                // 要求は 1 行 (上限つき)。先頭が 'r' でなければ捨てる。
                let mut line = String::new();
                let read = std::io::BufRead::read_line(
                    &mut std::io::BufReader::new(stream.take(RAISE_MAX_BYTES)),
                    &mut line,
                );
                if read.is_ok() && line.starts_with('r') {
                    tracing::info!("another daw_gui launch asked us to come to the front");
                    let token = line[1..].trim();
                    on_raise((!token.is_empty()).then(|| token.to_owned()));
                }
            }
        })
        .context("spawn singleton-raise thread")?;
    Ok(())
}
