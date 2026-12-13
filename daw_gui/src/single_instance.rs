//! 対話 GUI プロセスの single-instance ゲート。
//!
//! 2 つ目の daw_gui を起動しようとしたら、 既に開いているウィンドウを前面化
//! して新プロセスは即終了する (VS Code / 一般的なデスクトップアプリと同じ)。
//!
//! 仕組み (Windows):
//! - **ゲート**: per-session の named mutex を `main()` 冒頭で取得する。
//!   `CreateMutexW` は同名なら既存オブジェクトへのハンドルを返し
//!   `GetLastError() == ERROR_ALREADY_EXISTS` になる (race-free)。 既存ありなら
//!   2 つ目だと判定する。 名前は prefix 無し = session-local namespace なので、
//!   別ユーザー / RDP セッションはそれぞれ 1 つ立てられる (= per-session)。
//! - **前面化チャネル**: named auto-reset event。 2 つ目はこの event を `SetEvent`
//!   して終了し、 primary 側の listener スレッドが `WaitForSingleObject` で受けて
//!   ウィンドウを前面化する (winit `focus_window`)。 既存 IPC が named pipe /
//!   OS event を使う流儀 (`common::win_sem` / `plugin_ref` の `win_event`) に倣う。
//!
//! `--script` / `--smoke-test[-text]` は **ゲート対象外**。 開発インスタンスを
//! 開いたまま書き出し / CI 検証を並行実行できる必要があるため (呼び出し側
//! `main.rs` で interactive 判定して acquire を skip する)。
//!
//! Linux の仕組みは `platform` (unix) の doc。

#[cfg(windows)]
mod platform {
    use anyhow::{Context, Result};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject,
    };
    use windows::core::HSTRING;

    /// per-session の単一インスタンスを表す mutex 名 (prefix 無し = session-local)。
    const MUTEX_NAME: &str = "daw_01_single_instance";
    /// 「前面に出てこい」を primary へ伝える auto-reset event 名。
    const RAISE_EVENT_NAME: &str = "daw_01_raise_main_window";

    /// `acquire` の結果。
    pub enum SingleInstance {
        /// 自分が最初のインスタンス。 `Guard` を `main` の寿命だけ生かしておくと
        /// mutex がプロセス終了まで保持され、 ゲートとして機能する。
        Primary(Guard),
        /// 既に別インスタンスが動いていた (= 既存を前面化して signal 済み)。
        /// 呼び出し側はそのまま終了する。
        AlreadyRunning,
    }

    /// 取得した単一インスタンス資源の RAII ガード。 Drop で mutex / event を閉じる。
    /// `main` のスタックに置いてプロセス寿命のあいだ保持する。
    pub struct Guard {
        mutex: HANDLE,
        event: HANDLE,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.event);
                // mutex ハンドルを閉じる = singleton の放棄 (プロセス終了時)。
                let _ = CloseHandle(self.mutex);
            }
        }
    }

    /// auto-reset・初期非シグナルの named event を create-or-open する。
    /// 同名なら既存オブジェクトへのハンドルが返る (`plugin_ref::win_event` と同流儀)。
    fn create_or_open_event(name: &str) -> Result<HANDLE> {
        unsafe { CreateEventW(None, false, false, &HSTRING::from(name)) }
            .with_context(|| format!("CreateEventW {name}"))
    }

    /// 単一インスタンスゲートを取得する。 詳細はモジュール doc を参照。
    pub fn acquire() -> Result<SingleInstance> {
        // bInitialOwner=false: 所有権は要らない。 存在フラグとしてのみ使う。
        let mutex = unsafe { CreateMutexW(None, false, &HSTRING::from(MUTEX_NAME)) }
            .context("CreateMutexW daw_01 single-instance")?;
        // GetLastError は CreateMutexW の直後に読む (間に Win32 を挟まない)。
        let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

        if already_running {
            // 自分は 2 つ目。 mutex ハンドルは閉じ (ゲートは primary が握っている)、
            // primary に前面化を要求してから呼び出し側で終了する。
            unsafe {
                let _ = CloseHandle(mutex);
            }
            match create_or_open_event(RAISE_EVENT_NAME) {
                Ok(ev) => unsafe {
                    let _ = SetEvent(ev);
                    let _ = CloseHandle(ev);
                },
                Err(e) => {
                    tracing::warn!(error = ?e, "couldn't signal existing instance to foreground")
                }
            }
            return Ok(SingleInstance::AlreadyRunning);
        }

        // 自分が primary。 2 つ目の起動が SetEvent できるよう、 event を先に作る。
        let event = create_or_open_event(RAISE_EVENT_NAME).context("create raise event")?;
        Ok(SingleInstance::Primary(Guard { mutex, event }))
    }

    /// 前面化の要求の受け口 ([`spawn_raise_listener`] に渡す)。Windows は event を listener が自分で開くので
    /// 中身は無い。
    pub struct RaiseListener;

    impl Guard {
        /// 受け口を 1 度だけ取り出す (event loop を作る closure へ move できるように `Guard` から分ける)。
        pub fn raise_listener(&mut self) -> Option<RaiseListener> {
            Some(RaiseListener)
        }
    }

    /// primary 専用。 別インスタンスが前面化を要求するたびに `on_raise` を呼ぶ
    /// listener スレッドを起動する。 自前で event ハンドルを開く (create-or-open)
    /// ので `Guard` の寿命から独立している。
    pub fn spawn_raise_listener<F: Fn(Option<String>) + Send + 'static>(_listener: RaiseListener, on_raise: F) -> Result<()> {
        let event = create_or_open_event(RAISE_EVENT_NAME).context("open raise event for listener")?;
        // HANDLE は Send でないのでスレッドへ移すため wrap。 この listener
        // スレッドがこのハンドルの唯一の所有者なので安全。
        struct SendHandle(HANDLE);
        unsafe impl Send for SendHandle {}
        let ev = SendHandle(event);

        std::thread::Builder::new()
            .name("singleton-raise".into())
            .spawn(move || {
                let ev = ev;
                loop {
                    let r = unsafe { WaitForSingleObject(ev.0, INFINITE) };
                    if r != WAIT_OBJECT_0 {
                        tracing::warn!(result = ?r, "singleton raise listener stopping");
                        break;
                    }
                    on_raise(None);
                }
                unsafe {
                    let _ = CloseHandle(ev.0);
                }
            })
            .context("spawn singleton-raise thread")?;
        Ok(())
    }
}

/// 仕組み (Linux): ゲートは `$XDG_RUNTIME_DIR/daw_01_gui.lock` の `flock(LOCK_EX | LOCK_NB)` (本人だけの
/// tmpfs、セッションごと。プロセスが死ねば kernel が外すので stale にならない)。前面化チャネルは同じ場所の
/// Unix socket `daw_01_gui.sock`: primary が listen し、2 つ目は繋いで 1 byte 送って終わる。
#[cfg(unix)]
mod platform {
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

    /// 前面化の要求 1 本を読み切るまでの上限。何も送らない相手 1 つで受け口が詰まらないように。
    /// 前面化の要求 1 行の上限 (token は数十バイト)。
    const RAISE_MAX_BYTES: u64 = 512;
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
}

pub use platform::{Guard, RaiseListener, SingleInstance, acquire, spawn_raise_listener};
