//! Wayland の clipboard の往復 (docs/plan_wayland_native.md P4)。daw_gui が使う `ArboardClipboard` が、
//! 私設の sway (wlr-data-control) の上で外のアプリ (wl-copy / wl-paste) と読み書きできることを確かめる。
//! daw_gui は起動しない。`make test-wayland` の中だけで回る (`#[ignore]`)。
#![cfg(target_os = "linux")]

use std::io::Write;
use std::process::{Command, Stdio};

use daw_ui_core::{ArboardClipboard, ClipboardProvider};

#[test]
#[ignore = "make test-wayland"]
fn clipboard_round_trips_with_external_apps() {
    assert!(std::env::var_os("WAYLAND_DISPLAY").is_some(), "私設 sway の中で回す");
    assert!(std::env::var_os("DISPLAY").is_none(), "X に落ちていないことを確かめるため DISPLAY は無い");
    let mut clip = ArboardClipboard::new();

    // daw_gui → 外 (copy)。
    clip.set_text("daw_01 → wl-paste: 日本語".to_owned());
    let out = Command::new("wl-paste").arg("--no-newline").output().expect("wl-paste");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "daw_01 → wl-paste: 日本語");

    // 外 → daw_gui (paste)。
    let mut copy = Command::new("wl-copy").stdin(Stdio::piped()).spawn().expect("wl-copy");
    copy.stdin.take().unwrap().write_all("wl-copy → daw_01".as_bytes()).unwrap();
    let _ = copy.wait();
    assert_eq!(clip.get_text().as_deref(), Some("wl-copy → daw_01"));
}
