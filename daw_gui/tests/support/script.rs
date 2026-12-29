//! daw_gui 本体を `--script` で起動する (窓なし。daw_audio / daw_plugin_host まで spawn する)。
//!
//! 起動は 1 つずつ。同じプログラムの中のテストは並んで走るが、合成デバイスのスレッドが時計を刻み、script は実時間で待つので、
//! 並べると互いの負荷で録音の取りこぼしや時間切れが出る。

use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, PoisonError};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// `tests/scripts/<script>` を走らせる。`configure` で引数を足す。失敗したら script の stdout / stderr を付けて panic する。
/// 返り値は stdout (3 プロセスのログ)。
pub fn run_with(script: &str, configure: impl FnOnce(&mut Command)) -> String {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts").join(script);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_daw_gui"));
    cmd.arg("--script").arg(path);
    configure(&mut cmd);
    let out = cmd.output().expect("spawn daw_gui");
    assert!(
        out.status.success(),
        "{script} failed: status={:?} ({cmd:?})\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// [`run_with`] に `--arg k=v ...` を渡す。
pub fn run(script: &str, args: &[(&str, String)]) {
    let _ = run_with(script, |cmd| add_args(cmd, args));
}

/// [`run`] に `--output <output>` も渡す。
pub fn run_to(script: &str, output: &Path, args: &[(&str, String)]) {
    let _ = run_with(script, |cmd| {
        cmd.arg("--output").arg(output);
        add_args(cmd, args);
    });
}

fn add_args(cmd: &mut Command, args: &[(&str, String)]) {
    for (key, value) in args {
        cmd.arg("--arg").arg(format!("{key}={value}"));
    }
}

/// `--arg` に渡すパス。
pub fn path_arg(key: &'static str, path: &Path) -> (&'static str, String) {
    (key, path.display().to_string())
}
