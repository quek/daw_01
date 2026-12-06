//! 実物の LV2 (MDA ePiano) を DAW の全経路 (daw_gui → plugin_host の LV2 ホスト → daw_audio → 書き出し) で鳴らす。
//!
//! LV2 は Linux でだけ読む。bundle は `nix develop` が `DAW01_TEST_LV2_MDA` で渡す (flake.nix — 自由なソフトなので
//! VST3 の実物の検査と違って `#[ignore]` にせず、いつもの `make test` で回る)。env が無ければ panic する
//! (黙って通すと何も確かめていないのに緑になる — `real_vst3_support` の module doc)。
#![cfg(target_os = "linux")]

#[allow(dead_code)]
mod real_vst3_support;

use real_vst3_support as rv;

const EPIANO: &str = "http://drobilla.net/plugins/mda/EPiano";

#[test]
fn lv2_instrument_sounds_in_export() {
    let bundle = std::env::var_os("DAW01_TEST_LV2_MDA")
        .map(std::path::PathBuf::from)
        .expect("DAW01_TEST_LV2_MDA が無い — `nix develop` の中で回す (flake.nix が mda_lv2 を渡す)");
    assert!(bundle.is_dir(), "DAW01_TEST_LV2_MDA が bundle を指していない: {}", bundle.display());

    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("out.wav");
    let args = [rv::path_arg("bundle", &bundle), ("uri", EPIANO.to_string())];
    rv::run_script(env!("CARGO_BIN_EXE_daw_gui"), "lv2_instrument_export.js", &out, &args);

    let (l, r) = rv::read_export(&out);
    let all = 0..l.len();
    let (pl, pr) = (rv::peak(&l, all.clone()), rv::peak(&r, all));
    eprintln!("export: {} frames, peak L {pl:.4} / R {pr:.4}", l.len());
    assert!(pl > 0.01 && pr > 0.01, "LV2 の音源の音が書き出しに無い (peak L {pl} / R {pr})");
}
