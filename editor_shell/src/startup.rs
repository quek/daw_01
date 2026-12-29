//! wl-shell の起動 (§13.4)。DISPLAY はプラグインが読み込まれる前に決まっている必要があり、Rust 2024 の
//! `set_var` はスレッドが無いときしか安全でないので、[`prepare`] は main thread しか無い間に呼ぶ。

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc;

use smithay::reexports::wayland_server::{Client, Display};
use smithay::xwayland::XWayland;
use smithay_client_toolkit::reexports::client::globals::{GlobalList, registry_queue_init};
use smithay_client_toolkit::reexports::client::{Connection, EventQueue};

use crate::ShellHandle;
use crate::shell::{self, Shell};

/// :N を探す範囲。smithay の自動選択 (`None`) は 0..=32 しか見ないので自分で回す (§13.4 の 3)。
const DISPLAY_RANGE: std::ops::Range<u32> = 32..96;

/// 親 (session の compositor) に必須の global。
const REQUIRED_GLOBALS: [&str; 4] = ["wl_compositor", "xdg_wm_base", "wl_shm", "wl_seat"];

/// 入れ子にできない理由。呼び出し側は `none` で動き、理由を通知する (§11)。
#[derive(Debug)]
pub enum Unavailable {
    /// session の Wayland へ繋げない (WAYLAND_DISPLAY が無い、など)。
    NoWayland(String),
    /// 親に必須の global が無い。
    MissingGlobal(&'static str),
    /// Xwayland を起動できない (見つからない、など)。
    Xwayland(String),
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoWayland(e) => write!(f, "session の Wayland に繋げない: {e}"),
            Self::MissingGlobal(g) => write!(f, "compositor に {g} が無い"),
            Self::Xwayland(e) => write!(f, "Xwayland を起動できない: {e}"),
        }
    }
}

/// [`prepare`] の結果。[`Prepared::spawn`] で wl-shell のスレッドへ move する。
pub struct Prepared {
    pub(crate) conn: Connection,
    pub(crate) globals: GlobalList,
    pub(crate) queue: EventQueue<Shell>,
    pub(crate) display: Display<Shell>,
    pub(crate) xwayland: XWayland,
    pub(crate) xwayland_client: Client,
    display_number: u32,
}

/// §13.4 の 1〜3: 接続 B を張って必須の global を確かめ、入れ子の Display を作り、私設の Xwayland を spawn する。
///
/// `xwayland_dir` は `Xwayland` という実行ファイルがあるディレクトリ (`DAW01_XWAYLAND`)。PATH の先頭に足す (§13.3)。
pub fn prepare(xwayland_dir: Option<PathBuf>) -> Result<Prepared, Unavailable> {
    let conn = connect_parent().map_err(Unavailable::NoWayland)?;
    let (globals, queue) =
        registry_queue_init::<Shell>(&conn).map_err(|e| Unavailable::NoWayland(e.to_string()))?;
    let names: Vec<String> = globals
        .contents()
        .with_list(|l| l.iter().map(|g| g.interface.clone()).collect());
    if let Some(missing) = REQUIRED_GLOBALS
        .iter()
        .find(|g| !names.iter().any(|n| n == *g))
    {
        return Err(Unavailable::MissingGlobal(missing));
    }
    let display = Display::<Shell>::new().map_err(|e| Unavailable::Xwayland(e.to_string()))?;
    let (xwayland, xwayland_client, display_number) = spawn_xwayland(&display, xwayland_dir)?;
    Ok(Prepared {
        conn,
        globals,
        queue,
        display,
        xwayland,
        xwayland_client,
        display_number,
    })
}

/// 接続 B を張る。検証用の起動の daw_gui は、WAYLAND_DISPLAY につながらない名前を入れ、元の値を `DAW01_PARENT_WAYLAND_DISPLAY`
/// で渡す (プラグインがユーザーの画面に出ないように。`daw_gui::background_run`)。無ければ WAYLAND_DISPLAY。
fn connect_parent() -> Result<Connection, String> {
    let Some(name) = std::env::var_os("DAW01_PARENT_WAYLAND_DISPLAY") else {
        return Connection::connect_to_env().map_err(|e| e.to_string());
    };
    // libwayland と同じ解決: 絶対パスならそのまま、それ以外は XDG_RUNTIME_DIR からの相対。
    let path = PathBuf::from(&name);
    let path = if path.is_absolute() {
        path
    } else {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR が無い")?;
        PathBuf::from(dir).join(path)
    };
    let stream = std::os::unix::net::UnixStream::connect(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Connection::from_socket(stream).map_err(|e| e.to_string())
}

/// SIGTERM / SIGINT / SIGHUP を塞いだまま spawn する (Xwayland は塞がれた mask を継ぐので、端末の Ctrl+C や
/// process group への SIGTERM で先に死なない。終わるのは接続 B 側の wl-shell が落ちたとき)。
fn spawn_xwayland(
    display: &Display<Shell>,
    xwayland_dir: Option<PathBuf>,
) -> Result<(XWayland, Client, u32), Unavailable> {
    let path = xwayland_path(xwayland_dir);
    let _mask = SignalMaskGuard::block();
    let dh = display.handle();
    for n in DISPLAY_RANGE {
        let envs = [("PATH", path.clone())];
        let spawned = XWayland::spawn(
            &dh,
            Some(n),
            envs,
            std::iter::empty::<&str>(),
            true,
            Stdio::null(),
            Stdio::inherit(),
            |_| (),
        );
        match spawned {
            Ok((xw, client)) => return Ok((xw, client, n)),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(e) => return Err(Unavailable::Xwayland(e.to_string())),
        }
    }
    Err(Unavailable::Xwayland(format!(
        "空いている X の display が無い ({DISPLAY_RANGE:?})"
    )))
}

fn xwayland_path(dir: Option<PathBuf>) -> OsString {
    let base = std::env::var_os("PATH").unwrap_or_default();
    match dir {
        Some(d) => {
            let mut parts = vec![d];
            parts.extend(std::env::split_paths(&base));
            std::env::join_paths(parts).unwrap_or(base)
        }
        None => base,
    }
}

/// spawn の間だけ終了系の signal を塞ぎ、drop で元に戻す。
struct SignalMaskGuard {
    old: libc::sigset_t,
}

impl SignalMaskGuard {
    fn block() -> Self {
        // SAFETY: sigset_t は zero 初期化してから sigemptyset で正しい値にする。pthread_sigmask は
        // 呼んだスレッドの mask だけを変え、old に元の値を書く。
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::sigaddset(&mut set, s);
            }
            let mut old: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut old);
            Self { old }
        }
    }
}

impl Drop for SignalMaskGuard {
    fn drop(&mut self) {
        // SAFETY: block() で保存した mask に戻すだけ。
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.old, std::ptr::null_mut());
        }
    }
}

impl Prepared {
    /// Xwayland の display 番号 (`DISPLAY=:N` の N)。
    pub fn display_number(&self) -> u32 {
        self.display_number
    }

    /// §13.4 の 5: wl-shell のスレッドを起こす。`wake` は通知を積んだ後に plugin-main を起こす口。
    pub fn spawn(self, wake: impl Fn() + Send + Sync + 'static) -> std::io::Result<ShellHandle> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, events) = mpsc::channel();
        let (ping, ping_source) = calloop::ping::make_ping()?;
        let link = shell::Link { tx: evt_tx, wake: std::sync::Arc::new(wake) };
        let thread = std::thread::Builder::new()
            .name("wl-shell".into())
            .spawn(move || shell::run_guarded(self, cmd_rx, ping_source, link))?;
        Ok(ShellHandle {
            cmd_tx,
            ping,
            events,
            thread: Some(thread),
        })
    }
}
