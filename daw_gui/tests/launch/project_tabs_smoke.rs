//! `docs/plan_project_tabs.md` §5.7: プロジェクトタブの headless smoke
//! (`tests/scripts/project_tabs.js` を `daw_gui --script` で実行)。
//!
//! daw_gui 本体を subprocess 起動し daw_audio / daw_plugin_host まで spawn する。検証するのは
//! engine 側の「タブ = 独立した transport」 (Q1) で、AppData 単体のテスト
//! (`tests/app_state/project_tabs.rs`) では見えない部分。

use crate::script;

#[test]
fn project_tabs_smoke_via_script() {
    script::run("project_tabs.js", &[]);
}
