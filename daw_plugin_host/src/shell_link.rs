//! エディタの出し方 (`--editor-shell <nested|none|x11>`) と、入れ子の compositor (editor_shell) と plugin-main の
//! つなぎ (docs/plan_wayland_native.md §9.4 / §11 / §13.4)。
//!
//! - `x11`: 今の直接 X11 の経路 (既定。daw_gui が X11 の間)。
//! - `nested`: 私設の rootless Xwayland と入れ子の compositor でエディタを受ける。DISPLAY はプラグインが読み込まれる前に
//!   決まっている必要があり、Rust 2024 の `set_var` はスレッドが無いときしか安全でないので、[`early_init`] は
//!   **main thread しか無い間に** (tokio の runtime より前に) 呼ぶ。
//! - `none`: エディタを開かない。DSP とプラグインの読み込みは今のまま。nested が使えないときの行き先 (§11)。

use std::sync::OnceLock;

/// エディタの出し方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditorShellMode {
    X11,
    Nested,
    None,
}

static MODE: OnceLock<EditorShellMode> = OnceLock::new();

/// このプロセスのエディタの出し方 ([`early_init`] の後で決まる。決まる前は X11)。
pub(crate) fn mode() -> EditorShellMode {
    MODE.get().copied().unwrap_or(EditorShellMode::X11)
}

/// [`early_init`] の結果。
pub(crate) struct Early {
    /// `--editor-shell` を除いた argv (先頭は実行ファイル)。残りは今の位置解釈へ渡す。
    pub args: Vec<String>,
    /// nested のときの wl-shell の口。plugin-main (または selftest) へ渡す。
    pub shell: Option<ShellLink>,
    /// log の初期化の前に起きたこと (初期化の後に書く。§13.4 の 6)。
    pub notes: Vec<Note>,
}

/// log の初期化の前に起きたことの 1 行。
pub(crate) enum Note {
    /// 入れ子が動いたときの報告 (Linux でしか起きない)。
    #[cfg(target_os = "linux")]
    Info(String),
    Warn(String),
}

/// argv から `--editor-shell <mode>` を (どこにあっても) 取り除き、nested なら wl-shell を起こす。
pub(crate) fn early_init() -> Early {
    let mut args: Vec<String> = std::env::args().collect();
    let mut notes = Vec::new();
    let mut requested = EditorShellMode::X11;
    if let Some(i) = args.iter().position(|a| a == "--editor-shell") {
        let value = args.get(i + 1).cloned().unwrap_or_default();
        args.drain(i..(i + 2).min(args.len()));
        requested = match value.as_str() {
            "nested" => EditorShellMode::Nested,
            "none" => EditorShellMode::None,
            "x11" => EditorShellMode::X11,
            other => {
                notes.push(Note::Warn(format!("--editor-shell の値が不明 ({other:?})。x11 で動く")));
                EditorShellMode::X11
            }
        };
    }
    let (mode, shell) = match requested {
        EditorShellMode::Nested => start_nested(&mut notes),
        m => (m, None),
    };
    let _ = MODE.set(mode);
    Early { args, shell, notes }
}

#[cfg(not(target_os = "linux"))]
fn start_nested(notes: &mut Vec<Note>) -> (EditorShellMode, Option<ShellLink>) {
    notes.push(Note::Warn("--editor-shell nested は Linux だけ。none で動く".into()));
    (EditorShellMode::None, None)
}

/// §13.4 の 1〜5。set_var の前に分かる失敗は DISPLAY に触らず none へ (§11 の 1 行目)。
#[cfg(target_os = "linux")]
fn start_nested(notes: &mut Vec<Note>) -> (EditorShellMode, Option<ShellLink>) {
    let prepared = match editor_shell::prepare(std::env::var_os("DAW01_XWAYLAND").map(Into::into)) {
        Ok(p) => p,
        Err(e) => {
            notes.push(Note::Warn(format!("入れ子のエディタを使えない ({e})。エディタを開かずに動く")));
            return (EditorShellMode::None, None);
        }
    };
    let n = prepared.display_number();
    set_nested_env(n);
    let wake: std::sync::Arc<OnceLock<crate::loop_wake::Wake>> = Default::default();
    let wake_for_shell = wake.clone();
    let wake_fn = Box::new(move || {
        if let Some(w) = wake_for_shell.get() {
            w.wake();
        }
    });
    match prepared.spawn(wake_fn) {
        Ok(handle) => {
            let _ = COMMANDER.set(handle.commander());
            notes.push(Note::Info(format!("入れ子のエディタ: DISPLAY=:{n}")));
            (EditorShellMode::Nested, Some(ShellLink { handle, wake, ready: false, pointer_change: None, catch_up: None }))
        }
        Err(e) => {
            // DISPLAY は既に :N。プラグインが X に繋ぐと止まるので、エディタは開かない。
            notes.push(Note::Warn(format!("wl-shell のスレッドを起こせない ({e})。エディタを開かずに動く")));
            (EditorShellMode::None, None)
        }
    }
}

/// DISPLAY を私設の :N に、プラグインが起こす GTK / Qt / SDL を X11 に向け、HiDPI の env を外す (§6.5 / §9.4)。
#[cfg(target_os = "linux")]
fn set_nested_env(n: u32) {
    debug_assert_eq!(thread_count(), Some(1), "set_var はスレッドが main 1 本のときしか安全でない");
    // SAFETY: ここまでスレッドは main 1 本だけ (early_init は tokio の runtime より前に呼ぶ。debug build で上の assert)。
    unsafe {
        std::env::set_var("DISPLAY", format!(":{n}"));
        for k in ["WAYLAND_DISPLAY", "GDK_SCALE", "GDK_DPI_SCALE", "QT_SCALE_FACTOR", "QT_SCREEN_SCALE_FACTORS"] {
            std::env::remove_var(k);
        }
        std::env::set_var("GDK_BACKEND", "x11");
        std::env::set_var("QT_QPA_PLATFORM", "xcb");
        std::env::set_var("SDL_VIDEODRIVER", "x11");
    }
}

#[cfg(target_os = "linux")]
fn thread_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/task").ok().map(|d| d.count())
}

/// plugin-main の command handler が wl-shell へ指示を送る口 (nested のときだけ入る)。
#[cfg(target_os = "linux")]
static COMMANDER: OnceLock<editor_shell::ShellCommander> = OnceLock::new();

/// エディタの親にする本体窓の xdg-foreign の handle を wl-shell へ伝える (変わったときだけ送る)。nested でなければ何もしない。
#[cfg(target_os = "linux")]
pub(crate) fn set_owner(handle: Option<String>) {
    static LAST: std::sync::Mutex<Option<Option<String>>> = std::sync::Mutex::new(None);
    let Some(commander) = COMMANDER.get() else { return };
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if last.as_ref() != Some(&handle) {
        *last = Some(handle.clone());
        commander.send(editor_shell::ShellCmd::SetOwner(handle));
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn set_owner(_handle: Option<String>) {}

/// エディタの窓 `window` (X の Window id) の出し先を wl-shell へ伝える。nested でなければ何もしない (自分の窓に出る)。
#[cfg(target_os = "linux")]
pub(crate) fn set_route(device: common::protocol::DeviceAddr, window: u64, route: common::protocol::EditorRoute) {
    if let (Some(commander), Ok(xid)) = (COMMANDER.get(), u32::try_from(window)) {
        let route = editor_shell::Route { editor: editor_shell::EditorId(device.project.0, device.device_id), window: route.window, panel: route.panel };
        commander.send(editor_shell::ShellCmd::SetRoute { xid, route });
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn set_route(_: common::protocol::DeviceAddr, _: u64, _: common::protocol::EditorRoute) {}

/// エディタの窓を壊した。
#[cfg(target_os = "linux")]
pub(crate) fn forget_route(window: u32) {
    if let Some(commander) = COMMANDER.get() {
        commander.send(editor_shell::ShellCmd::ForgetRoute { xid: window });
    }
}

/// プラグインの画面を音に追いつかせる頼みの、plugin-main の番 (書き出しの 1 コマごとに [`Self::Draw`]、
/// [`Self::Settle`] の順)。
#[derive(Debug, Clone, Copy)]
pub(crate) enum CatchUp {
    /// プラグインの画面の仕事を 1 周させる。
    Draw(u64),
    /// 描いた絵を X server が出し終えるのを待つ。
    Settle(u64),
}

impl CatchUp {
    /// 仕事が済んだ。X server が受け終えてから、wl-shell へ返す。
    #[cfg(target_os = "linux")]
    pub(crate) fn done(self) {
        crate::editor_window::settle();
        if let Some(commander) = COMMANDER.get() {
            commander.send(match self {
                Self::Draw(seq) => editor_shell::ShellCmd::PluginDrew { seq },
                Self::Settle(seq) => editor_shell::ShellCmd::CaughtUp { seq },
            });
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn done(self) {}
}

/// Ready を待つ上限 (§13.4 の 7)。
#[cfg(target_os = "linux")]
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// plugin-main (または selftest) が持つ wl-shell の口。
#[cfg(target_os = "linux")]
pub(crate) struct ShellLink {
    handle: editor_shell::ShellHandle,
    wake: std::sync::Arc<OnceLock<crate::loop_wake::Wake>>,
    ready: bool,
    /// 直近の `EditorPointer` (まだ daw_gui へ知らせていない変化)。
    pointer_change: Option<bool>,
    /// まだ応えていない、最後の頼み。
    catch_up: Option<CatchUp>,
}

#[cfg(not(target_os = "linux"))]
pub(crate) struct ShellLink;

#[cfg(target_os = "linux")]
impl ShellLink {
    /// :N の XWM が動くまで待つ。来なければ理由を返す (呼び出し側はプロセスを終える。§11 の 2 行目)。
    /// plugin-main はこれが返るまで :N に触らない (Ready の前に繋ぐと X の handshake で止まる)。
    /// `wake` は以後の通知で起こす plugin-main の口 (selftest のように待ちの loop を持たなければ None)。
    pub(crate) fn wait_ready(&mut self, wake: Option<crate::loop_wake::Wake>) -> Result<(), String> {
        if let Some(w) = wake {
            let _ = self.wake.set(w);
        }
        if self.ready {
            return Ok(());
        }
        // Ready が来るまで待つ。その間に来た他の通知 (押下の変化) は溜めて読み進める。
        loop {
            match self.handle.recv_timeout(READY_TIMEOUT) {
                Some(editor_shell::ShellEvent::Ready) => {
                    self.ready = true;
                    tracing::info!("editor shell ready");
                    return Ok(());
                }
                Some(editor_shell::ShellEvent::EditorPointer { down }) => self.pointer_change = Some(down),
                Some(editor_shell::ShellEvent::CatchUp { seq }) => self.catch_up = Some(CatchUp::Draw(seq)),
                Some(editor_shell::ShellEvent::Settle { seq }) => self.catch_up = Some(CatchUp::Settle(seq)),
                Some(editor_shell::ShellEvent::Exited { reason }) => {
                    return Err(format!("wl-shell が Ready の前に終わった: {}", reason.as_deref().unwrap_or("(理由なし)")));
                }
                None => return Err(format!("wl-shell が {READY_TIMEOUT:?} 以内に Ready にならない")),
            }
        }
    }

    /// 溜まった通知を見る。wl-shell が終わっていれば理由を返す (Xwayland の死 / panic。§11 の 3 行目)。
    pub(crate) fn poll(&mut self) -> Option<String> {
        while let Some(ev) = self.handle.try_recv() {
            match ev {
                editor_shell::ShellEvent::Ready => self.ready = true,
                editor_shell::ShellEvent::EditorPointer { down } => self.pointer_change = Some(down),
                editor_shell::ShellEvent::CatchUp { seq } => self.catch_up = Some(CatchUp::Draw(seq)),
                editor_shell::ShellEvent::Settle { seq } => self.catch_up = Some(CatchUp::Settle(seq)),
                editor_shell::ShellEvent::Exited { reason } => {
                    return Some(reason.unwrap_or_else(|| "wl-shell が終わった".into()));
                }
            }
        }
        None
    }

    /// 主ボタンの押下 / 離しの変化 (`poll` が溜めたもの)。
    pub(crate) fn take_pointer_change(&mut self) -> Option<bool> {
        self.pointer_change.take()
    }

    /// 画面を音に追いつかせる頼み (`poll` が溜めたもの)。
    pub(crate) fn take_catch_up(&mut self) -> Option<CatchUp> {
        self.catch_up.take()
    }

    /// 止めて終わりを待つ (Xwayland も道連れに終わる)。
    pub(crate) fn shutdown(self) {
        self.handle.shutdown();
    }
}

#[cfg(not(target_os = "linux"))]
impl ShellLink {
    pub(crate) fn wait_ready(&mut self, _wake: Option<crate::loop_wake::Wake>) -> Result<(), String> {
        Ok(())
    }
    pub(crate) fn poll(&mut self) -> Option<String> {
        None
    }
    pub(crate) fn take_pointer_change(&mut self) -> Option<bool> {
        None
    }
    pub(crate) fn take_catch_up(&mut self) -> Option<CatchUp> {
        None
    }
    pub(crate) fn shutdown(self) {}
}
