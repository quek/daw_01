//! Launchpad Pro MK3 でセッションを操作する smoke test (`docs/plan_midi_devices_launchpad.md`)。
//!
//! `tests/scripts/launchpad_session.js` を `daw_gui --script` で headless 実行する。JS は仮想の Launchpad を
//! つなぎ、DAW ポートから届くのと同じバイト列でパッド / ボタンを押して、Song (セルの主導権 / ノート / セル) と
//! LED (送るはずだったもの) と再生状態を assert する (exit code 0 で pass)。daw_audio まで起こすので、
//! パッドから撃った操作が engine への送信まで通る。

use std::path::Path;

#[test]
fn launchpad_session_via_script() {
    let exe = env!("CARGO_BIN_EXE_daw_gui");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join("launchpad_session.js");

    let output = std::process::Command::new(exe)
        .args(["--script", script.to_str().unwrap()])
        .output()
        .expect("spawn daw_gui");

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        panic!("launchpad_session.js failed: status={:?}\nstdout:\n{stdout}\nstderr:\n{stderr}", output.status);
    }
}
