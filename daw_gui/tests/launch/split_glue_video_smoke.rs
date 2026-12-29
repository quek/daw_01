//! docs/plan_video.md P6.4: Video clip の Split / Glue smoke test。
//!
//! `tests/scripts/split_glue_video_smoke.js` を `daw_gui --script` で
//! 実行し、 video clip でも E (Split) / J (Glue) が audio と同じ挙動を
//! することを assertion で確認する。 plugin / VST3 不要なので外部依存
//! なし、 CI で regression 検出可。

use crate::script;

#[test]
fn split_glue_video_smoke_via_script() {
    script::run("split_glue_video_smoke.js", &[]);
}
