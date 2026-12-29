//! r.md #156: オーディオデバイスの切り替えの headless smoke
//! (`tests/scripts/audio_device_switch.js` を `daw_gui --script` で実行)。
//!
//! daw_gui 本体を subprocess 起動し daw_audio / daw_plugin_host まで spawn する
//! (= `CARGO_BIN_EXE_daw_gui`、`make test-nolaunch` の対象外)。切り替え = daw_audio の起こし直しなので、
//! 実プロセスでないと確かめられない (デバイス情報・engine のレートとバッファ・再生位置・既定へ戻る経路)。
//!
//! 既定で開くのは合成デバイスだけ。OS 標準の既定の出力を開く検査は `#[ignore]` で、`make test-real-audio` が回す
//! (実物の開き方は script の冒頭)。窓なしの script は無音。

use std::path::Path;

#[allow(dead_code)]
mod real_vst3_support;
use real_vst3_support as rv;

fn switch_device(extra: &[&str]) {
    let exe = env!("CARGO_BIN_EXE_daw_gui");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join("audio_device_switch.js");

    let output = std::process::Command::new(exe)
        .args(["--script", script.to_str().unwrap()])
        .args(extra)
        .output()
        .expect("spawn daw_gui");

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        panic!("audio_device_switch.js failed: status={:?}\nstdout:\n{stdout}\nstderr:\n{stderr}", output.status);
    }
}

#[test]
fn audio_device_switch_via_script() {
    switch_device(&[]);
}

/// 実物の既定の出力デバイスを、本番と同じ条件で開く。
#[test]
#[ignore = "make test-real-audio"]
fn audio_device_switch_on_the_real_device() {
    switch_device(&["--realtime", "--arg", "real=1"]);
}

/// 起こし直した engine へ、読み込んだままの plugin の遅れの報告が届き直す (レートが同じ・違う・書き出しの後、2 つのタブとも)。
#[test]
fn plugin_latency_reaches_the_restarted_engine() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("out.wav");
    rv::run_script(env!("CARGO_BIN_EXE_daw_gui"), "device_switch_reports.js", &out, &[]);
}
