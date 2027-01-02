//! 困った振る舞いをするプラグインが 1 つあっても、ほかのプラグインと曲は使える。見本は `tests/fixtures/odd_clap.c`。

use std::path::{Path, PathBuf};
use std::process::Command;

use common::plugin_db::{PORT_PROBE_VERSION, PluginDatabase, PluginEntry};
use common::plugin_format::PluginFormat;

use crate::script;

/// 見本を `dir/<name>.clap` に作る (id は `test.<name>`)。`behaviour` = 見本の先頭の説明にある `-D` の名前 (空白区切り)。
fn build(dir: &Path, name: &str, behaviour: Option<&str>) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/odd_clap.c");
    let out = dir.join(format!("{name}.clap"));
    let mut cc = Command::new("cc");
    cc.args(["-shared", "-fPIC", "-w", "-pthread", &format!("-DID=\"test.{name}\"")]);
    cc.args(behaviour.iter().flat_map(|b| b.split(' ')).map(|b| format!("-D{b}"))).arg("-o").arg(&out).arg(source);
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

fn entry(id: &str, path: &Path) -> PluginEntry {
    PluginEntry {
        id: id.into(),
        format: PluginFormat::Clap,
        name: id.into(),
        vendor: String::new(),
        version: "1".into(),
        features: vec!["audio-effect".into()],
        path: path.into(),
        descriptor_index: 0,
        has_note_input: false,
        has_note_output: false,
        has_audio_output: true,
        has_audio_input: true,
        has_video_input: false,
        has_video_output: false,
        has_embedded_gui: false,
    }
}

/// `behaviour` のプラグインの呼び出しが戻らなくなった後に `act` をする (`tests/scripts/stuck_plugin.js`)。戻り値 = 保存した曲。
fn after_a_call_that_does_not_return(dir: &Path, behaviour: &str, act: &str) -> Option<String> {
    let saved = dir.join("song.daw");
    let (odd, good) = (build(dir, "odd", Some(behaviour)), build(dir, "good", Some("MARKS_TWICE")));
    let entries = vec![entry("test.odd", &odd), entry("test.good", &good)];
    let list = dir.join("data/daw_01/plugin_database.json");
    PluginDatabase::new(entries, None, PORT_PROBE_VERSION).save_to_file(&list).unwrap();
    script::run_with("stuck_plugin.js", |cmd| {
        cmd.env("XDG_DATA_HOME", dir.join("data")).env("ODD_CLAP_DIR", dir);
        let paths = [("odd", &odd), ("good", &good), ("song", &saved), ("empty", &dir.join("empty.daw"))];
        cmd.args(paths.iter().flat_map(|(key, path)| ["--arg".to_owned(), format!("{key}={}", path.display())]));
        cmd.args(["--arg", &format!("act={act}")]);
    });
    std::fs::read_to_string(&saved).ok()
}

#[test]
fn a_song_is_saved_and_the_app_ends_while_a_plugin_does_not_answer() {
    let song = after_a_call_that_does_not_return(tempfile::tempdir().unwrap().path(), "HANGS_SAVE", "save").expect("保存した");
    // 設定 (base64) = 見本の id と保存の回数。1 回目は、読み込んだ直後のもの。
    assert!(song.contains("dGVzdC5nb29k") && !song.contains("dGVzdC5nb29kMQ=="), "答えたプラグインの設定は新しい: {song}");
    assert!(song.contains("dGVzdC5vZGQx"), "答えないプラグインは、最後に受け取った設定: {song}");
}

#[test]
fn reloading_a_plugin_that_does_not_answer_brings_the_rest_back() {
    let dir = tempfile::tempdir().unwrap();
    after_a_call_that_does_not_return(dir.path(), "HANGS_TIMER", "reload");
    assert!(dir.path().join("test.good.played").exists(), "戻った物が再生で動く");
    assert!(!dir.path().join("test.good.twice").exists(), "読まずに残した物の代わりに、ほかの物を走らせない");
}

/// プラグイン自身のプリセットを、ブラウザから入れて、替えて、元に戻す (`tests/scripts/plugin_presets.js`)。
#[test]
fn a_plugins_own_presets_are_added_replaced_and_undone_from_the_browser() {
    with_preset_synth("plugin_presets.js");
}

/// プラグイン自身のプリセットを、曲に入れずに試聴する。落ちる・固まるプリセットがあっても、次が鳴る (`tests/scripts/plugin_audition.js`)。
#[test]
fn a_plugins_own_presets_are_heard_without_touching_the_song() {
    with_preset_synth("plugin_audition.js");
}

fn with_preset_synth(script: &str) {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    build(dir, "synth", Some("PRESETS"));
    build(dir, "stuck", Some("PRESETS STUCK"));
    script::run_with(script, |cmd| {
        cmd.env("XDG_DATA_HOME", dir.join("data")).env("CLAP_PATH", dir).env("VST3_PATH", "").env_remove("LV2_PATH");
        cmd.args(["--arg".to_owned(), format!("song={}", dir.join("song.daw").display())]);
    });
}
