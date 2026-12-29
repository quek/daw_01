//! r.md #157 (`docs/plan_chord_track.md`): コードトラックの AppData-driven JS smoke test。
//!
//! `tests/scripts/chord_smoke.js` を `daw_gui --script` で実行する (exit code 0 で pass)。
//! script → `AppEvent::Chord` / `ChordFollow` / `ChordTool` → handler → `edit_song` → Song の配線と、
//! 追従の評価を 1 本で通す。plugin 不要。

use crate::script;

#[test]
fn chord_smoke_via_script() {
    script::run("chord_smoke.js", &[]);
}
