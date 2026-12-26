use std::env;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use common::plugin_format::PluginFormat;
use common::port_config::PluginProbe;
use tokio::process::{Child, Command};

use crate::dispatcher::JobDispatcher;

/// Windows: 子プロセスのコンソール窓を抑制する creation flag。 release では
/// `CREATE_NO_WINDOW` (親が windows-subsystem で console を持たないとき、
/// console-subsystem の子が新しいコンソール窓を開くのを防ぐ belt-and-suspenders。
/// 子も release では windows-subsystem 化済み)。 debug では 0 (= フラグ無し。
/// 子を standalone 起動したとき stdout/tracing が見える)。 どちらでも
/// `Stdio::piped()` の stdout 取得は壊れない。 docs/plan_icon_and_console.md (#48)。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CHILD_CREATION_FLAGS: u32 = if cfg!(debug_assertions) { 0 } else { CREATE_NO_WINDOW };

/// 子プロセスを起動し、 `timeout` 内の完了を待ちつつ **stdout を専用スレッドで
/// 読み切って** 文字列で返す。 stdout を wait 完了後にまとめて読む naive 実装は、
/// 子の出力が OS の pipe buffer (~4-64KB) を超えると子が `write()` でブロックして
/// 終了できず、 `try_wait` が永久に `Ok(None)` を返して timeout まで deadlock する
/// (plugin DB JSON は容易に超える)。 並行 reader が buffer を drain し続けることで
/// これを回避する。 `cmd` の stdout / stderr / creation_flags は本関数が設定する。
/// timeout / spawn 失敗 / I/O 異常はすべて `None`。
///
/// 待ちは必ず有界: 子が起こした孫 (プラグインが出したエラーのダイアログ等) は stdout を引き継ぐので、子が終わっても
/// パイプは閉じないことがある。読み取りは [`DRAIN_GRACE`] で見切り、残った孫は殺す。
///
/// 子は `job` (daw_gui の job — `crate::job`) の中に起こす。入れないと daw_gui を閉じても子が残り、
/// scan / probe を最後まで続けてしまう (scan は最長 `TIMEOUT` = 120 s)。job が閉じた後 (終了処理) は
/// 起こさずに `None` を返す。
fn run_capture_stdout(
    mut cmd: std::process::Command,
    timeout: Duration,
    label: &str,
    job: &dyn JobDispatcher,
) -> Option<String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CHILD_CREATION_FLAGS);
    }
    let mut child = match job.spawn_std(cmd) {
        Ok(child) => child,
        Err(e) => {
            tracing::warn!(label, error = ?e, "failed to spawn child in the job");
            return None;
        }
    };
    // stdout を take して専用スレッドで drain する (pipe-buffer deadlock 回避)。
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut stdout = stdout;
        let mut chunk = [0; 16 * 1024];
        while let Ok(n @ 1..) = stdout.read(&mut chunk) {
            if tx.send(chunk[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    let exited = loop {
        match crate::job::has_exited(&mut child) {
            Ok(false) if start.elapsed() <= timeout => std::thread::sleep(Duration::from_millis(10)),
            result => break matches!(result, Ok(true)),
        }
    };
    // 終わった子が書いた分はもうパイプにある。閉じる (= 読み切った) か、見切りの時間まで受け取る。
    let mut out = Vec::new();
    if exited {
        let deadline = Instant::now() + DRAIN_GRACE;
        while Instant::now() < deadline
            && let Ok(chunk) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            out.extend(chunk);
        }
    }
    // 残っている孫も片付ける (パイプが閉じて、読むスレッドも終わる)。
    crate::job::kill_with_descendants(&mut child);
    if !exited {
        tracing::warn!(label, "child process timed out");
        return None;
    }
    // 雑音 (プラグインが stdout に書いたもの) に壊れた文字があっても、呼び元は行ごとに読み飛ばせる。
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// 終わった子の stdout を読み切るのを待つ上限 (孫がパイプを握っているときだけ、ここまで待つ)。
const DRAIN_GRACE: Duration = Duration::from_secs(1);

/// daw_plugin_host を `--probe-vst3` / `--probe-clap` 使い捨て
/// プロセスとして起動し、 プラグインの port 構成 (note in/out・audio out) を読む。
/// **sync** (= rescan の std::thread から呼ぶので tokio Command は使わない)。
/// timeout (= ハングするプラグイン) / spawn 失敗 / 異常終了 / parse 失敗はすべて
/// **`None`** を返す — 呼び元は scan-time 暫定値を保持するので退行しない。 probe は
/// 成功時のみ port 行を 1 行出すので、 ログ等の雑音行は `parse_line` が弾く。
/// builtin は code が SSoT、LV2 は scan が TTL から確定する (`daw_plugin_host::lv2::scan`) ので probe しない (`None`)。
pub fn probe_plugin_ports(
    format: PluginFormat,
    path: &Path,
    target_id: &str,
    job: &dyn JobDispatcher,
) -> Option<PluginProbe> {
    const TIMEOUT: Duration = Duration::from_secs(8);
    let flag = match format {
        PluginFormat::Vst3 => "--probe-vst3",
        PluginFormat::Clap => "--probe-clap",
        PluginFormat::Builtin | PluginFormat::Lv2 => return None,
    };
    let exe = resolve_sibling_binary("daw_plugin_host").ok()?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.args([flag, &path.display().to_string(), target_id]);
    // stdout を並行 drain して読む (pipe-buffer deadlock 回避、 scan と共通経路)。
    let out = run_capture_stdout(cmd, TIMEOUT, "plugin port probe", job)?;
    out.lines().find_map(PluginProbe::parse_line)
}

/// daw_plugin_host を `--scan-plugins` 使い捨てプロセスとして起動し、システムのプラグイン DB
/// (builtin + CLAP + VST3 の enumerated descriptors) を得る。**sync** (cold-start / rescan の
/// `std::thread` から呼ぶ)。プラグイン DLL の実ロードは **このサブプロセス** が行い、GUI プロセスは
/// dlopen しない (arch-refactor S5-3。probe subprocess と同じ crash 隔離)。timeout / spawn 失敗 /
/// 異常終了 / JSON parse 失敗はすべて `None` を返す (呼び元は builtin fallback で退行しない)。
pub fn scan_plugins(job: &dyn JobDispatcher) -> Option<common::plugin_db::PluginDatabase> {
    // scan は多数の DLL を load するので probe より長い timeout。
    const TIMEOUT: Duration = Duration::from_secs(120);
    let exe = resolve_sibling_binary("daw_plugin_host").ok()?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["--scan-plugins"]);
    // stdout を並行 drain して読む。 旧実装は wait 完了後に read していたため、
    // plugin DB JSON が pipe buffer を超える (プラグイン多数の) 環境で子が write で
    // block → timeout まで cold-start が deadlock していた (H1)。
    let out = run_capture_stdout(cmd, TIMEOUT, "plugin scan", job)?;
    // scan は最後に DB を 1 行 JSON で出す。 雑音行を弾いて JSON 行を探す (probe と同 idiom)。
    out.lines()
        .find_map(|line| serde_json::from_str::<common::plugin_db::PluginDatabase>(line).ok())
}

/// daw_plugin_host が「入れ子の compositor を失った」で終わるときの exit code (`daw_plugin_host::plugin_thread` と同じ値)。
pub const EXIT_EDITOR_SHELL_LOST: i32 = 3;

/// 入れ子の compositor が落ちた後は `none` で起こす (再生は続け、エディタだけ出さない)。
static EDITOR_SHELL_DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 入れ子の compositor が落ちて、エディタを出さない形で動いているか。
#[must_use]
pub fn editor_shell_disabled() -> bool {
    EDITOR_SHELL_DISABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn disable_editor_shell() {
    EDITOR_SHELL_DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// 同じディレクトリの子 (daw_audio / daw_plugin_host) を `job` の中に起こす。tokio runtime の中から呼ぶこと。
pub fn spawn_sibling<I, S>(name: &str, args: I, job: &crate::job::JobHandle, background: bool) -> Result<Child>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let path = resolve_sibling_binary(name)?;
    tracing::info!(binary = %path.display(), "spawning child process");
    let mut cmd = Command::new(&path);
    cmd.args(args);
    // Wayland の本体のエディタは、plugin_host の中の入れ子 compositor に出して本体の子にする (docs/plan_wayland_native.md)。
    #[cfg(target_os = "linux")]
    if name == "daw_plugin_host" && crate::display_backend::DisplayBackend::selected().is_wayland() {
        let mode = if EDITOR_SHELL_DISABLED.load(std::sync::atomic::Ordering::Relaxed) { "none" } else { "nested" };
        cmd.args(["--editor-shell", mode]);
        // 本体の中に出すエディタの絵の口。
        if let Some(path) = crate::editor_link::socket_path() {
            cmd.env(editor_wire::SOCKET_ENV, path);
        }
    }
    // 人の起動と `--realtime` は本番の条件。cargo が立てた値を引き継がせず、必ずこちらで決める。
    cmd.env(common::rt_thread::NO_REALTIME_ENV, if background { "1" } else { "0" });
    // launcher の activation token は本体窓の前面化のための 1 回きりの値。子へ渡さない
    // (winit の `reset_activation_token_env` は `env::remove_var` でマルチスレッドでは安全でないので使わない)。
    cmd.env_remove("XDG_ACTIVATION_TOKEN").env_remove("DESKTOP_STARTUP_ID");
    // tokio::process::Command::creation_flags は Windows の inherent method
    // (trait import 不要)。 tokio が CREATE_UNICODE_ENVIRONMENT を OR する。
    #[cfg(windows)]
    cmd.creation_flags(CHILD_CREATION_FLAGS);
    job.spawn(cmd).with_context(|| format!("failed to spawn {}", path.display()))
}

fn resolve_sibling_binary(name: &str) -> Result<PathBuf> {
    let exe = env::current_exe().context("failed to get current_exe")?;
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow::anyhow!("current_exe has no parent: {}", exe.display()))?;
    Ok(binary_path_with_ext(dir, name, env::consts::EXE_EXTENSION))
}

fn binary_path_with_ext(dir: &Path, name: &str, exe_ext: &str) -> PathBuf {
    let mut path = dir.join(name);
    if !exe_ext.is_empty() {
        path.set_extension(exe_ext);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 孫が stdout を握ったまま残っても待ち続けない (VCV Rack のエラーのダイアログが、起動時の走査を止めていた)。
    /// 残った孫は殺す。
    #[cfg(target_os = "linux")]
    #[test]
    fn a_grandchild_holding_stdout_does_not_block() {
        let job = crate::dispatcher::JobHandleDispatcher::new(std::sync::Arc::new(crate::job::JobHandle::new().unwrap()));
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        for (rest, timeout, expected) in [("printf 'x\\377'", 10_000, Some("x\u{fffd}")), ("wait", 500, None)] {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg("-c").arg(format!("sleep 20 & echo $! > '{}'; {rest}", pid_file.display()));
            let start = Instant::now();
            let out = run_capture_stdout(cmd, Duration::from_millis(timeout), "test", &job);
            assert_eq!(out.as_deref(), expected);
            let pid = std::fs::read_to_string(&pid_file).unwrap();
            // 殺された孫は init が回収するまで zombie で残りうる。
            let alive = || std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).is_ok_and(|s| !s.contains(") Z "));
            while alive() {
                assert!(start.elapsed() < Duration::from_secs(8), "孫が残っている");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn appends_extension_when_non_empty() {
        let path = binary_path_with_ext(Path::new("anywhere"), "daw_audio", "exe");
        assert_eq!(path.file_name(), Some(OsStr::new("daw_audio.exe")));
    }

    #[test]
    fn no_extension_when_empty() {
        let path = binary_path_with_ext(Path::new("anywhere"), "daw_audio", "");
        assert_eq!(path.file_name(), Some(OsStr::new("daw_audio")));
    }

    #[test]
    fn preserves_parent_directory() {
        let path = binary_path_with_ext(Path::new("/some/dir"), "daw_audio", "exe");
        assert_eq!(path.parent(), Some(Path::new("/some/dir")));
    }
}
