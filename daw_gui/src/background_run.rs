//! 起動の条件 ([`RunProfile`])。検証用の起動 (headless の `--script` 等) は **背景** にし、ユーザーが使っている daw_gui と
//! 同時に走らせてよい形にする。
//!
//! per-user データ・IPC・共有メモリは起動ごとに別 (`IsolatedAppDirs` / PID 入りの名前) なので、残るぶつかり所は
//! 実物のオーディオデバイスと CPU の 2 つ。背景の起動は
//! - 実物のデバイスを開かない (`AudioCommand::OpenDevice` の `real_devices`)。script が既定のデバイスを選んでも、開けずに
//!   既定へ戻るときも、音の出ない合成デバイスになる。PipeWire の graph に加わらないので、ユーザーの DAW の quantum を
//!   動かさない。
//! - 音を描くスレッドを実時間スケジューリングへ入れない ([`common::rt_thread::NO_REALTIME_ENV`]) うえ、nice を上げ、
//!   worker を [`WORKERS`] 本に絞る。ユーザーの DAW の RT スレッドが常に先に走る。
//!
//! 検証用の起動 (人が使うのではない起動すべて。[`is_verification`]) は、さらに **プラグインをユーザーの画面につながせない**
//! ([`detach_plugin_host_from_session`])。プラグインは読み込まれただけで窓やエラーのダイアログを出すことがある。プラグインの一覧の控えが
//! 無くても自動では走査せず、頼まれて走査するときも環境変数で渡された場所だけを見る ([`common::plugin_db::SCAN_ONLY_ENV_PATHS`])。
//!
//! ログも人の起動と分け、3 プロセスとも `logs_check/` に書く ([`common::logging::log_dir`])。
//!
//! 人の起動と同じ形で本体の窓を検査するテストは `--background` で背景にする (実機の MIDI 機器も開かない)。負荷の計測や実機のデバイスの検査のように本番と同じ条件が要る起動は、`--realtime` で外す (`main.rs`)。

/// 検証用の起動か ([`mark_verification`])。
static VERIFICATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 検証用の起動 (`--script` / `--smoke-test` / `--background`) であることを宣言する (`main` が、子を起こす前に 1 度)。
pub fn mark_verification() {
    VERIFICATION.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// 検証用の起動か。
#[must_use]
pub fn is_verification() -> bool {
    VERIFICATION.load(std::sync::atomic::Ordering::Relaxed)
}

/// 検証用の起動の daw_plugin_host (常駐・走査・probe) と、プリセットの試聴のプロセスを、ユーザーの画面・session bus・ブラウザから切り離す
/// ([`common::verification::DETACHED_SESSION_ENV`])。
///
/// 本体の窓を出す起動では、入れ子の compositor だけが `DAW01_PARENT_WAYLAND_DISPLAY` で本体と同じ画面につなぐ。
pub fn detach_plugin_host_from_session(cmd: &mut std::process::Command) {
    cmd.envs(common::verification::DETACHED_SESSION_ENV).env_remove("WAYLAND_SOCKET");
    if !crate::display_backend::is_headless() {
        cmd.env("DAW01_PARENT_WAYLAND_DISPLAY", std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into()));
    }
    match path_without_browser() {
        Ok(path) => {
            cmd.env("PATH", path);
        }
        Err(e) => tracing::warn!(error = ?e, "plugins in this verification run can open the browser"),
    }
}

/// 何もしない `xdg-open` を先頭に置いた PATH。起動中のブラウザは、画面の変数がつながらない値でも URL を受け取ってタブを開く。
fn path_without_browser() -> anyhow::Result<std::ffi::OsString> {
    use std::os::unix::fs::PermissionsExt;
    let dir = common::ipc::runtime_dir()?.join("daw_01_verification_bin");
    std::fs::create_dir_all(&dir)?;
    // 同時に起動した別の daw_gui が使っている最中でも差し替えられるよう、rename で置く。
    let staged = dir.join(format!("xdg-open.{}", std::process::id()));
    std::fs::write(&staged, "#!/bin/sh\nexit 0\n")?;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&staged, dir.join("xdg-open"))?;
    let rest = std::env::var_os("PATH").unwrap_or_default();
    Ok(std::env::join_paths(std::iter::once(dir).chain(std::env::split_paths(&rest)))?)
}

/// 背景の起動の plugin worker の数 (`DAW_AUDIO_WORKERS` があればそちら)。
pub const WORKERS: u32 = 4;

/// 起動の条件。決めるのは `main` だけで、子の起こし直しも同じ条件で行う (`ChildSupervisor` が持つ)。
#[derive(Debug, Clone, Copy)]
pub struct RunProfile {
    /// 出力デバイスへ無音を出す (`AudioSession::mute_output`)。
    pub mute_output: bool,
    /// 背景で走らせる (module doc)。
    pub background: bool,
}

/// 呼んだスレッドの nice を上げる。後から作るスレッドと子プロセスが引き継ぐので、起こす前に main スレッドから呼ぶ。
pub fn lower_priority() {
    // SAFETY: pid 0 = 呼んだスレッド。上げる向きは権限が要らない。
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) } != 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), "background run: failed to raise nice");
    }
}
