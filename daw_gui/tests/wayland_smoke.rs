//! `daw_gui --smoke-test` を Wayland backend で通す (docs/plan_wayland_native.md P4)。preview 窓を本体の子として開き、
//! `ext_foreign_toplevel_list_v1` で見つけて外部の `grim -T` で撮り、画素を検査する。私設の sway の中だけで回る。
#![cfg(target_os = "linux")]

#[path = "../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;

use std::process::Command;

#[test]
#[ignore = "make test-wayland"]
fn smoke_test_passes_on_the_wayland_backend() {
    wl_support::require_headless();
    // plugin DB を空で置き、起動時の全プラグインの scan を避ける。
    let data = std::path::PathBuf::from(std::env::var_os("XDG_DATA_HOME").expect("XDG_DATA_HOME (wl_headless.sh)"))
        .join("daw_01");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("plugin_database.json"), r#"{"entries":[]}"#).unwrap();

    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/smoke_test.mp4");
    let out = Command::new(env!("CARGO_BIN_EXE_daw_gui"))
        .env("DAW01_WINDOW_BACKEND", "wayland")
        .env("RUST_LOG", "info")
        .env_remove("DISPLAY")
        .arg("--smoke-test")
        .arg(fixture)
        .output()
        .expect("daw_gui --smoke-test");
    let log = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "smoke test が落ちた ({:?})。log:\n{log}", out.status);
    assert!(log.contains("smoke test PASSED"), "PASSED が出ない。log:\n{log}");
}
