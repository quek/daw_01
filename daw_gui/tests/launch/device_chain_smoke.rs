//! 単一デバイスチェーン (`docs/plan_linear_chain.md`) の end-to-end JS smoke test。
//!
//! flow:
//! 1. `tests/scripts/device_chain_smoke.js` を `daw_gui --script` で実行
//! 2. JS は `appLoadSongJson` で device 列 (ports 付き) を load し、
//!    `deviceChain(track_id)` で production と同じ load → migration → port 解決
//!    経路を通したチェーンを読み戻して、並び順と各 device の port が保たれている
//!    ことを assert する (役割判定はしない)
//! 3. exit code 0 で pass、 JS error で 1
//!
//! plugin / VST3 不要 (ports を JSON に直接書く) なので外部依存なし。
//! 「D&D で並び替えできない / 音が追従しない」系の回帰 (チェーンの並び・port 喪失)
//! を CI で即検出する。

use crate::script;

#[test]
fn device_chain_smoke_via_script() {
    script::run("device_chain_smoke.js", &[]);
}
