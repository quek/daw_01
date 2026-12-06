//! LV2 のホスト (`src/lv2/`、Linux のみ) が使う lilv (`lilv-0`) を pkg-config で引いてリンクする
//! (Linux の開発環境は flake.nix が lilv を渡す)。目標が Linux 以外 (Windows 向けの `make check-windows` を含む)
//! では何もしない。

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    // 0.24: lilv_state_* / lilv_world_load_* の現在の形 (このホストが使う API) が揃った版。
    if let Err(e) = pkg_config::Config::new().atleast_version("0.24").probe("lilv-0") {
        panic!("lilv-0 (>= 0.24) が見つからない — `nix develop` の中でビルドする (flake.nix が lilv を渡す): {e}");
    }
}
