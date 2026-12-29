//! 困った振る舞いをするプラグインが 1 つあっても、ほかのプラグインと曲は使える。見本は `tests/fixtures/odd_clap.c`。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::script;

/// 見本を `dir/<name>.clap` に作る (id は `test.<name>`)。`behaviour` = 見本の先頭の説明にある `-D` の名前。
fn build(dir: &Path, name: &str, behaviour: Option<&str>) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/odd_clap.c");
    let out = dir.join(format!("{name}.clap"));
    let mut cc = Command::new("cc");
    cc.args(["-shared", "-fPIC", "-w", "-pthread", &format!("-DID=\"test.{name}\"")]);
    cc.args(behaviour.map(|b| format!("-D{b}"))).arg("-o").arg(&out).arg(source);
    assert!(cc.status().expect("cc").success());
    out
}

/// `behaviour` のプラグインを挿した後も、別のプラグインを読み込めて、曲を保存できる。
fn the_rest_keeps_working_beside(behaviour: &str) {
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("song.daw");
    let args = [
        script::path_arg("odd", &build(dir.path(), "odd", Some(behaviour))),
        script::path_arg("good", &build(dir.path(), "good", None)),
        script::path_arg("song", &saved),
    ];
    script::run("odd_plugin_beside.js", &args);
    let song = std::fs::read_to_string(&saved).unwrap();
    // 設定 (base64) = 見本の id。
    assert!(song.contains("dGVzdC5nb29k"), "ほかのプラグインの設定が入っている: {song}");
}

#[test]
fn a_plugin_that_keeps_asking_for_its_main_thread_callback_does_not_stop_the_rest() {
    the_rest_keeps_working_beside("CALLS_AGAIN");
}

#[test]
fn a_plugin_stuck_in_process_does_not_stop_the_rest() {
    the_rest_keeps_working_beside("STUCK");
}
