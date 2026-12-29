//! 検証用の起動のログは、3 プロセスとも `logs_check/` に入り、人の起動のログ (`logs/`) に混ざらない。

use std::path::Path;

use common::app_dirs::AppDirs;

use crate::script;

/// `dir` の、`process` のどれかの日のログに `text` があるか。
fn logged(dir: &Path, process: &str, text: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    let logs = entries.filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().starts_with(process));
    logs.filter_map(|e| std::fs::read(e.path()).ok()).any(|log| String::from_utf8_lossy(&log).contains(text))
}

#[test]
fn テストの起動のログは_人の起動のログに混ざらない() {
    let stdout = script::run_with("check_logs.js", |cmd| {
        cmd.env_remove(common::logging::LOG_DIR_ENV);
    });
    // 起動ごとに違う共有メモリの名前 (daw_gui の PID 入り) が、どのプロセスのログにも出る。
    let name = stdout.split('"').find(|s| s.starts_with("daw_01_audio_")).expect("共有メモリの名前");
    let session = format!("\"{name}\"");
    let dirs = AppDirs::production().expect("data dir");
    for process in ["daw_gui", "daw_audio", "daw_plugin_host"] {
        assert!(logged(&dirs.check_logs_dir(), process, &session), "{process} のログが logs_check に無い");
        assert!(!logged(&dirs.logs_dir(), process, &session), "{process} のログが logs に混ざった");
    }
}
