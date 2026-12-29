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

/// 検証用の起動の daw_plugin_host (常駐・走査・probe) を、ユーザーの画面と session bus から切り離す。
///
/// 変数は消さずに、つながらない値を入れる。消すと既定の行き先 (`$XDG_RUNTIME_DIR` の `wayland-0` と `bus`) = ユーザーの画面へ
/// つながる。DISPLAY は、名前解決に行かないよう `:` を含めない。本体の窓を出す起動では、入れ子の compositor だけが
/// `DAW01_PARENT_WAYLAND_DISPLAY` で本体と同じ画面につなぐ。
pub fn detach_plugin_host_from_session(cmd: &mut std::process::Command) {
    const NOWHERE: &str = "/nonexistent/daw01-verification";
    let parent = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    cmd.env("DAW01_PARENT_WAYLAND_DISPLAY", if crate::display_backend::is_headless() { NOWHERE.into() } else { parent });
    cmd.env("DISPLAY", "daw01-verification").env("WAYLAND_DISPLAY", NOWHERE).env_remove("WAYLAND_SOCKET");
    cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={NOWHERE}"));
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
