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

/// 子プロセスを起動し、 `timeout` 内の完了を待ちつつ **stdout を専用スレッドで
/// 読み切って** 文字列で返す。 stdout を wait 完了後にまとめて読む naive 実装は、
/// 子の出力が OS の pipe buffer (64KB) を超えると子が `write()` でブロックして
/// 終了できず、 `try_wait` が永久に `Ok(None)` を返して timeout まで deadlock する
/// (plugin DB JSON は容易に超える)。 並行 reader が buffer を drain し続けることで
/// これを回避する。 `cmd` の stdout / stderr は本関数が設定する。
/// timeout なら子を殺し、そこまでに書いた分を返す (呼び元は、要る行が無ければ失敗として扱う)。spawn 失敗は `None`。
///
/// 待ちは必ず有界: 子が起こした孫 (プラグインが出したエラーのダイアログ等) は stdout を引き継ぐので、子が終わっても
/// パイプは閉じないことがある。読み取りは [`DRAIN_GRACE`] で見切り、残った孫は殺す。
///
/// 子は `job` (daw_gui の job — `crate::job`) の中に起こす。入れないと daw_gui を閉じても子が残り、
/// scan / probe を最後まで続けてしまう (scan は最長 `TIMEOUT` = 10 分)。job が閉じた後 (終了処理) は
/// 起こさずに `None` を返す。
fn run_capture_stdout(
    mut cmd: std::process::Command,
    timeout: Duration,
    label: &str,
    job: &dyn JobDispatcher,
) -> Option<String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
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
        match common::child_group::has_exited(&child) {
            Ok(false) if start.elapsed() <= timeout => std::thread::sleep(Duration::from_millis(10)),
            result => break matches!(result, Ok(true)),
        }
    };
    // 残っている孫も片付ける (パイプが閉じて、読むスレッドも終わる)。
    common::child_group::kill_with_descendants(&mut child);
    if !exited {
        tracing::warn!(label, "child process timed out");
    }
    // 子が書いた分はもうパイプにある。閉じる (= 読み切った) か、見切りの時間まで受け取る。
    let mut out = Vec::new();
    let deadline = Instant::now() + DRAIN_GRACE;
    while Instant::now() < deadline
        && let Ok(chunk) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        out.extend(chunk);
    }
    // 雑音 (プラグインが stdout に書いたもの) に壊れた文字があっても、呼び元は行ごとに読み飛ばせる。
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// 終わった子の stdout を読み切るのを待つ上限 (孫がパイプを握っているときだけ、ここまで待つ)。
const DRAIN_GRACE: Duration = Duration::from_secs(1);

/// 同じディレクトリの子の起動の共通部分。検証用の起動では、子のログも人の起動の置き場から分ける。
fn sibling_command(name: &str) -> Result<std::process::Command> {
    let mut cmd = std::process::Command::new(resolve_sibling_binary(name)?);
    if crate::background_run::is_verification() {
        cmd.env(common::logging::LOG_DIR_ENV, common::logging::log_dir(true));
    }
    Ok(cmd)
}

/// daw_plugin_host の起動の共通部分。常駐・走査・probe のどれも必ずここから作る (プラグインを読み込むので、検証用の起動では
/// ユーザーの画面から切り離す)。
fn plugin_host_command() -> Result<std::process::Command> {
    let mut cmd = sibling_command("daw_plugin_host")?;
    if crate::background_run::is_verification() {
        crate::background_run::detach_plugin_host_from_session(&mut cmd);
    }
    Ok(cmd)
}

/// daw_plugin_host を `--probe-vst3` / `--probe-clap` 使い捨て
/// プロセスとして起動し、 プラグインの port 構成 (note in/out・audio out) を読む。
/// **sync** (= rescan の std::thread から呼ぶので tokio Command は使わない)。
/// probe は、port を読んだ時点とエディタの有無まで調べた後に 1 行ずつ出す。最後の行を採るので、途中で落ちた・ハングした
/// plugin も、読めたところまでは残る。1 行も無ければ **`None`** — 呼び元は scan-time 暫定値を保持するので退行しない。
/// ログ等の雑音行は `parse_line` が弾く。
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
    let mut cmd = plugin_host_command().ok()?;
    cmd.args([flag, &path.display().to_string(), target_id]);
    // stdout を並行 drain して読む (pipe-buffer deadlock 回避、 scan と共通経路)。
    let out = run_capture_stdout(cmd, TIMEOUT, "plugin port probe", job)?;
    out.lines().rev().find_map(PluginProbe::parse_line)
}

/// daw_plugin_host を走査の使い捨てプロセスとして起こす形 (`mode` = `--scan-plugins` / `--scan-presets`)。
fn scan_command(mode: &str, skip: &[PathBuf]) -> Option<std::process::Command> {
    let mut cmd = plugin_host_command().ok()?;
    cmd.arg(mode);
    for path in skip {
        cmd.arg("--skip").arg(path);
    }
    if crate::background_run::is_verification() {
        cmd.env(common::plugin_db::SCAN_ONLY_ENV_PATHS, "1");
    }
    Some(cmd)
}

/// daw_plugin_host を `--scan-plugins` 使い捨てプロセスとして起動し、システムのプラグイン DB
/// (builtin + CLAP + VST3 の enumerated descriptors) を得る。**sync** (cold-start / rescan の
/// `std::thread` から呼ぶ)。プラグインの実ロードは **このサブプロセス** が行い、GUI プロセスは
/// dlopen しない (arch-refactor S5-3。probe subprocess と同じ crash 隔離)。timeout / spawn 失敗 /
/// 異常終了 / JSON parse 失敗はすべて `None` を返す (呼び元は builtin fallback で退行しない)。`skip` のファイルは読まない。
/// `patient` = 1 つのファイルを長く待つ (初回の準備に時間のかかるプラグインを、ユーザーが頼んで読み直すとき)。
pub fn scan_plugins(job: &dyn JobDispatcher, skip: &[PathBuf], patient: bool) -> Option<common::plugin_db::PluginDatabase> {
    const PATIENT_LIMIT: Duration = Duration::from_secs(120);
    // 固まるファイルは 1 つずつ走査の側が見切る (`daw_plugin_host::scan_worker::LIMIT`)。ここは、走査ごと戻らないときの上限。
    let timeout = Duration::from_secs(if patient { 3600 } else { 600 });
    let mut cmd = scan_command("--scan-plugins", skip)?;
    if patient {
        cmd.args(["--limit-ms", &PATIENT_LIMIT.as_millis().to_string()]);
    }
    // stdout を並行 drain して読む。 旧実装は wait 完了後に read していたため、
    // plugin DB JSON が pipe buffer を超える (プラグイン多数の) 環境で子が write で
    // block → timeout まで cold-start が deadlock していた (H1)。
    let out = run_capture_stdout(cmd, timeout, "plugin scan", job)?;
    // scan は最後に DB を 1 行 JSON で出す。 雑音行を弾いて JSON 行を探す (probe と同 idiom)。
    out.lines()
        .find_map(|line| serde_json::from_str::<common::plugin_db::PluginDatabase>(line).ok())
}

/// プラグインが自分で持つプリセットを集める (`--scan-presets` の使い捨てプロセス)。失敗なら `None`。`skip` のファイルは読まない。
pub fn scan_plugin_presets(job: &dyn JobDispatcher, skip: &[PathBuf]) -> Option<Vec<common::plugin_preset::PluginPreset>> {
    const TIMEOUT: Duration = Duration::from_secs(1800);
    let cmd = scan_command("--scan-presets", skip)?;
    let out = run_capture_stdout(cmd, TIMEOUT, "plugin preset scan", job)?;
    out.lines().find_map(|line| serde_json::from_str(line).ok())
}

/// プリセットの試聴の音を作るプロセス (`daw_plugin_host::audition`)。選んだだけで起きるので、プラグインが出そうとする窓やブラウザは
/// ユーザーの画面に出さない。
pub fn spawn_audition(job: &dyn JobDispatcher) -> Result<std::process::Child> {
    let mut cmd = plugin_host_command()?;
    crate::background_run::detach_plugin_host_from_session(&mut cmd);
    cmd.arg(common::plugin_preset::AUDITION_MODE).stdout(Stdio::piped()).stderr(Stdio::null());
    job.spawn_listening(cmd)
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
    let mut cmd = match name {
        "daw_plugin_host" => Command::from(plugin_host_command()?),
        _ => Command::from(sibling_command(name)?),
    };
    tracing::info!(binary = %cmd.as_std().get_program().display(), "spawning child process");
    cmd.args(args);
    // Wayland の本体のエディタは、plugin_host の中の入れ子 compositor に出して本体の子にする (docs/plan_wayland_native.md)。
    if name == "daw_plugin_host" && !crate::display_backend::is_headless() {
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
    job.spawn(cmd).with_context(|| format!("failed to spawn {name}"))
}

fn resolve_sibling_binary(name: &str) -> Result<PathBuf> {
    let exe = env::current_exe().context("failed to get current_exe")?;
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow::anyhow!("current_exe has no parent: {}", exe.display()))?;
    Ok(dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 孫が stdout を握ったまま残っても待ち続けない (VCV Rack のエラーのダイアログが、起動時の走査を止めていた)。
    /// 残った孫は殺す。時間切れでも、そこまでに書いた分は返す。
    #[test]
    fn a_grandchild_holding_stdout_does_not_block() {
        let job = crate::dispatcher::JobHandleDispatcher::new(std::sync::Arc::new(crate::job::JobHandle::new().unwrap()));
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        for (rest, timeout, expected) in [("printf 'x\\377'", 10_000, Some("x\u{fffd}")), ("printf x; wait", 500, Some("x"))] {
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
}
