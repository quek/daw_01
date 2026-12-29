//! Phase 1 PR7 follow-up: Split / Glue の AppData-driven JS smoke test。
//!
//! flow:
//! 1. `tests/scripts/split_glue_smoke.js` を `daw_gui --script` で実行
//! 2. JS は AppData の `appLoadSongJson` / `dispatchSplit` / `dispatchGlue`
//!    / `inspectSongJson` 等の API を呼び、 期待する状態を assert
//! 3. exit code 0 で pass、 JS error で 1
//!
//! plugin / VST3 不要なので外部依存なし。 PR7 の Split / Glue 実装が
//! regression したら CI で即検出できる。

use crate::script;

#[test]
fn split_glue_smoke_via_script() {
    script::run("split_glue_smoke.js", &[]);
}
