//! 商用の VST3 を読む検査 (`pdc_real_vst3` / `sidechain_real_vst3` / `plugin_dirty_real_vst3`) の共通部分。
//!
//! **回し方の正本は `make test-real-vst3`** (`scripts/test_real_vst3.sh`)。商用プラグインなので
//! 検査は `#[ignore]` で既定の `cargo test` / `make test` からは外れ、プラグインの場所を env で
//! 渡して `-- --ignored` を付けたときだけ走る。走らせたのに env が無い / 指す先が無いときは
//! **panic する** — 黙って `return` すると「何も確かめていない」のに緑になる (2026-10 まで、
//! 音源の入れ口が no-op になって WAV が全部無音のまま、この形で誰にも気付かれなかった)。
//!
//! 音源は本番と同じ経路で入れる: ここで WAV を書き、script が Song の `audio_sources` に
//! 絶対パスで登録して audio clip から鳴らす (daw_audio が decode する)。

use std::path::PathBuf;

/// env が指す実物の .vst3。未設定 / 不在なら理由を付けて panic (上の module doc)。
pub fn vst3_from_env(var: &str, product: &str) -> PathBuf {
    let raw = std::env::var_os(var).unwrap_or_else(|| {
        panic!(
            "{var} が未設定です。{product} (VST 3) の .vst3 のパスを {var} に入れて \
             `make test-real-vst3` で回してください (env なしでは何も確かめられない)。"
        )
    });
    let path = PathBuf::from(raw);
    assert!(path.exists(), "{var} が指す {} が存在しません。", path.display());
    path
}
