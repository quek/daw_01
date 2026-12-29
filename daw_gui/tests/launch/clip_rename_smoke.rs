//! clip rename の AppData-driven JS smoke test。
//!
//! flow:
//! 1. `tests/scripts/clip_rename_smoke.js` を `daw_gui --script` で実行
//! 2. JS は `appLoadSongJson` / `dispatchRenameClip` / `inspectSongJson` を
//!    呼び、 rename / overwrite / trim / 空文字 no-op を assert
//! 3. exit code 0 で pass、 JS error で 1
//!
//! plugin / VST3 不要なので外部依存なし。 clip rename の commit ロジック
//! (trim + 空文字 no-op) が regression したら CI で即検出できる。

use crate::script;

#[test]
fn clip_rename_smoke_via_script() {
    script::run("clip_rename_smoke.js", &[]);
}
