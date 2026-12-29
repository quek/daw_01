//! r.md #156: オーディオデバイスの切り替えの headless smoke
//! (`tests/scripts/audio_device_switch.js` を `daw_gui --script` で実行)。
//!
//! daw_gui 本体を subprocess 起動し daw_audio / daw_plugin_host まで spawn する
//! 切り替え = daw_audio の起こし直しなので、
//! 実プロセスでないと確かめられない (デバイス情報・engine のレートとバッファ・再生位置・既定へ戻る経路)。
//!
//! 既定で開くのは合成デバイスだけ。OS 標準の既定の出力を開く検査は `#[ignore]` で、`make test-real-audio` が回す
//! (実物の開き方は script の冒頭)。窓なしの script は無音。

use crate::script;

#[test]
fn audio_device_switch_via_script() {
    script::run("audio_device_switch.js", &[]);
}

/// 実物の既定の出力デバイスを、本番と同じ条件で開く。
#[test]
#[ignore = "make test-real-audio"]
fn audio_device_switch_on_the_real_device() {
    script::run_with("audio_device_switch.js", |cmd| {
        cmd.args(["--realtime", "--arg", "real=1"]);
    });
}

/// 起こし直した engine へ、読み込んだままの plugin の遅れの報告が届き直す (レートが同じ・違う・書き出しの後、2 つのタブとも)。
#[test]
fn plugin_latency_reaches_the_restarted_engine() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("out.wav");
    script::run_to("device_switch_reports.js", &out, &[]);
}
