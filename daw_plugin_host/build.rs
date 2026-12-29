//! リンクの設定:
//!
//! - LV2 のホスト (`src/lv2/`) が使う lilv (`lilv-0`) を pkg-config で引く (開発環境は flake.nix が lilv を渡す)。
//! - **libstdc++ を exe の NEEDED に入れる** (このホストは C++ を 1 行も使わないのに)。理由は [`link_libstdcxx`]。

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // 0.24: lilv_state_* / lilv_world_load_* の現在の形 (このホストが使う API) が揃った版。
    if let Err(e) = pkg_config::Config::new().atleast_version("0.24").probe("lilv-0") {
        panic!("lilv-0 (>= 0.24) が見つからない — `nix develop` の中でビルドする (flake.nix が lilv を渡す): {e}");
    }
    link_libstdcxx();
    // 無くても動く (実行時にも警告する)。理由は `src/plugin_env.rs`。
    println!("cargo:rerun-if-env-changed=DAW01_PLUGIN_LIBS");
    if std::env::var_os("DAW01_PLUGIN_LIBS").is_none_or(|paths| paths.is_empty()) {
        println!("cargo:warning=DAW01_PLUGIN_LIBS が無い: libjack などを探すプラグイン (Renoise Redux) が落ちる・固まることがある。`direnv exec . make build` でビルドし直す");
    }
}

/// exe に libstdc++.so.6 をリンクし、プロセスの global scope に置く (`--no-as-needed`: 参照が無くても落とさせない)。
///
/// プラグインは C++ で書かれたホスト (REAPER / Bitwig / Ardour) の中で試されていて、そこでは
/// libstdc++.so.6 が最初から global scope にある。libstdc++ を静的に内蔵して公開している DSO (VCV Rack の
/// `libRack.so`) は、そのとき内蔵の側ではなくホストの libstdc++ に丸ごと束縛されて、1 本だけが使われる。
///
/// ホストが持っていないと、プラグインの入口ファイルが NEEDED で引く libstdc++.so.6 は `RTLD_LOCAL` の中に入り、
/// 内蔵の側からは見えない — ただし `STB_GNU_UNIQUE` のシンボル (`std::num_put<char>::id` など) だけは scope を
/// 無視してプロセスで最初の定義に束縛される。内蔵の libstdc++ は「unique は外の 1 本、それ以外は自分」という
/// 混ざった状態になり、locale の facet 表の番号が食い違って `ostream << double` で SIGSEGV する
/// (2026-12-12: VCV Rack Pro 2.6.6 のモジュール選択で NYSTHI のプレビューが落ちた。dlopen だけの C のプログラムで、
/// libstdc++ をリンクした版は落ちず、していない版は落ちることを確認)。
fn link_libstdcxx() {
    println!("cargo:rustc-link-arg-bins=-Wl,--no-as-needed,-lstdc++,--as-needed");
}
