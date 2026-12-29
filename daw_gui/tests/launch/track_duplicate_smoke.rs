//! r.md #30: トラック複製 (独立 / リンク) の AppData-driven JS smoke test。
//!
//! flow:
//! 1. `tests/scripts/track_duplicate_smoke.js` を `daw_gui --script` で実行
//! 2. JS は `appLoadSongJson` / `duplicateTracks` / `inspectSongJson` を呼び、
//!    group subtree の複製・挿入位置・reparent・独立/リンク content を assert
//! 3. exit code 0 で pass、 JS error で 1
//!
//! plugin / VST3 不要なので外部依存なし。 複製の root/挿入ロジックが regression
//! したら即検出できる (unit test では AppData を組めない部分をカバー)。

use crate::script;

#[test]
fn track_duplicate_smoke_via_script() {
    script::run("track_duplicate_smoke.js", &[]);
}
