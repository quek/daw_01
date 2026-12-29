//! clip 表示ラベル導出の AppData-driven JS smoke test。
//!
//! flow:
//! 1. `tests/scripts/clip_label_display_smoke.js` を `daw_gui --script` で実行
//! 2. JS は `appLoadSongJson` / `clipDisplayLabel` / `dispatchRenameClip` を
//!    呼び、 歌詞付き MIDI クリップで「明示名が歌詞より優先」 + rename が表示に
//!    即追従することを assert
//! 3. exit code 0 で pass、 JS error で 1
//!
//! plugin / VST3 不要なので外部依存なし。 歌詞付きクリップを rename しても
//! 表示が歌詞のまま変わらない (#69) が regression したら CI で即検出できる。

use crate::script;

#[test]
fn clip_label_display_smoke_via_script() {
    script::run("clip_label_display_smoke.js", &[]);
}
