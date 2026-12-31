//! `docs/plan_project_tabs.md` §5.7: プロジェクトタブの headless smoke
//! (`tests/scripts/project_tabs.js` を `daw_gui --script` で実行)。
//!
//! daw_gui 本体を subprocess 起動し daw_audio / daw_plugin_host まで spawn する。検証するのは
//! engine 側の「タブ = 独立した transport」 (Q1) で、AppData 単体のテスト
//! (`tests/app_state/project_tabs.rs`) では見えない部分。

use crate::{script, wav};

#[test]
fn project_tabs_smoke_via_script() {
    script::run("project_tabs.js", &[]);
}

/// 「保存した時点に戻す」: 再生中に戻しても、plugin が載り直して保存した時点の音に戻る。
#[test]
fn revert_brings_back_the_saved_sound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("out.wav");
    script::run_to("revert_smoke.js", &out, &[("dir", dir.path().display().to_string())]);
    let read = |suffix: &str| {
        let mut path = out.clone().into_os_string();
        path.push(suffix);
        wav::read_export(std::path::Path::new(&path))
    };
    let saved = read("");
    assert!(wav::peak(&saved.0, 0..saved.0.len()) > 0.03, "保存した時点の音が鳴っていない");
    assert!(read(".edit.wav") != saved, "つまみが音に効いていない");
    assert!(read(".revert.wav") == saved, "戻しても音が戻らない");
}
