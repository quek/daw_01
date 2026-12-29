//! Phase 7 B5 (`docs/plan_scale.html`): Scale & Root の AppData-driven JS smoke test。
//!
//! flow:
//! 1. `tests/scripts/scale_smoke.js` を `daw_gui --script` で実行
//! 2. JS は `setScaleAtPlayhead` / `addNote` / `toggleSnapOnDraw` /
//!    `setNotePositionsJson` / `quantizePitchesToScale` / `clearScaleChanges`
//!    等の API を呼び、 `inspectSongJson` で結果を assert
//! 3. exit code 0 で pass、 JS error で 1
//!
//! plugin / VST3 不要なので外部依存なし。 S3 の snap apply / quantize /
//! scale event 編集が regression したら CI で即検出。

use crate::script;

#[test]
fn scale_smoke_via_script() {
    script::run("scale_smoke.js", &[]);
}
