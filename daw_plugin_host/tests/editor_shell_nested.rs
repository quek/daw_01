//! `--editor-shell nested` の daw_plugin_host を私設の sway headless の中で回す (docs/plan_wayland_native.md §14 P1 の
//! 「signal と寿命」)。`make test-wayland` (scripts/test_wayland.sh) からしか回らない: `#[ignore]` + `-- --ignored`。
//! エディタは x42 の fil4 (LV2 の X11 UI、`nix develop` が `DAW01_TEST_LV2_X42` で渡す)。
#![cfg(target_os = "linux")]

#[path = "../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;

use std::process::Command;
use std::time::Duration;

use wl_support::*;

const HOST: &str = env!("CARGO_BIN_EXE_daw_plugin_host");
const FIL4: &str = "http://gareus.org/oss/lv2/fil4#stereo";
const EDITOR_APP_ID: &str = "io.github.quek.daw_01.PluginEditor";
const T: Duration = Duration::from_secs(10);

fn x42() -> String {
    std::env::var("DAW01_TEST_LV2_X42").expect("DAW01_TEST_LV2_X42 が無い (nix develop の中で回す)")
}

fn selftest(seconds: u32) -> Proc {
    Proc::spawn(Command::new(HOST).args([
        "--editor-shell",
        "nested",
        "--editor-selftest",
        &format!("{}/fil4.lv2", x42()),
        FIL4,
        &seconds.to_string(),
    ]))
}

fn editor_view() -> Option<serde_json::Value> {
    find_views(&sway_tree(), &|n| n["app_id"] == EDITOR_APP_ID).pop()
}

fn signal(pid: u32, sig: i32) {
    // SAFETY: pid は検査が起こした子プロセス (とその子)。
    let r = unsafe { libc::kill(pid as i32, sig) };
    assert_eq!(r, 0, "kill({pid}, {sig})");
}

/// SIGTERM は plugin_host にも私設の Xwayland にも効かず (ログアウトで落ちない、§11)、kill -9 の後は Xwayland が
/// Wayland の EOF で 1 秒以内に終わる。
#[test]
#[ignore = "make test-wayland"]
fn sigterm_is_survived_and_kill9_takes_xwayland_down() {
    require_headless();
    let mut host = selftest(60);
    host.expect("editor-selftest: attached", T);
    wait_for(T, editor_view).expect("エディタの toplevel が出ない");
    let pid = host.child.id();
    let xw = child_pids(pid, "Xwayland");
    assert_eq!(xw.len(), 1, "私設の Xwayland は plugin_host の子に 1 つ: {xw:?}");
    let xw = xw[0];

    signal(pid, libc::SIGTERM);
    signal(xw, libc::SIGTERM);
    std::thread::sleep(Duration::from_secs(1));
    assert!(alive(pid), "plugin_host が SIGTERM で落ちた");
    assert!(alive(xw), "Xwayland が SIGTERM で落ちた (spawn の間の sigmask が効いていない)");
    assert!(editor_view().is_some(), "SIGTERM の後もエディタは出たまま");

    signal(pid, libc::SIGKILL);
    let _ = host.child.wait();
    let gone = wait_for(Duration::from_secs(1), || (!alive(xw)).then_some(()));
    assert!(gone.is_some(), "plugin_host の kill -9 の後、1 秒経っても Xwayland ({xw}) が残っている");
}

/// 普通に終わると (selftest の時間切れ = Shutdown と同じ後始末)、エディタも私設の Xwayland も一緒に終わる。
#[test]
#[ignore = "make test-wayland"]
fn normal_exit_ends_editor_and_xwayland() {
    require_headless();
    let mut host = selftest(2);
    host.expect("editor-selftest: attached", T);
    let xw = child_pids(host.child.id(), "Xwayland");
    assert_eq!(xw.len(), 1);
    host.expect("editor-selftest: SUCCESS", T);
    assert_eq!(host.wait_exit(T), Some(0));
    assert!(wait_for(Duration::from_secs(1), || (!alive(xw[0])).then_some(())).is_some(), "Xwayland が残っている");
    assert!(
        wait_for(Duration::from_secs(1), || editor_view().is_none().then_some(())).is_some(),
        "エディタが残っている"
    );
}

/// session の Wayland に繋げないときは DISPLAY に触らず none で動き、エディタを開かない (§11 の 1 行目)。
#[test]
#[ignore = "make test-wayland"]
fn unreachable_parent_falls_back_to_none() {
    require_headless();
    let out = Command::new(HOST)
        .env("DAW01_PARENT_WAYLAND_DISPLAY", "/nonexistent/wayland-0")
        .args(["--editor-shell", "nested", "--editor-selftest", &format!("{}/fil4.lv2", x42()), FIL4, "1"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("editor-selftest: ERROR editor shell is disabled"), "none で断るはず: {stdout}");
    assert!(editor_view().is_none());
}

/// reparent (smithay の XWM の frame) の下でも、compositor が窓を変えると plugin_host の `ConfigureNotify` → sizer →
/// プラグインへの通知が届き、プラグインが新しい大きさで描く (§14 P1 の「ConfigureNotify と座標の扱いが変わらない」)。
/// fil4 は 794x406 で開くので、900x500 にした窓の右下 (元の大きさの外) が描かれていれば通知が届いている。
#[test]
#[ignore = "make test-wayland"]
fn host_resize_reaches_the_plugin_through_the_reparent() {
    require_headless();
    let mut host = selftest(20);
    host.expect("editor-selftest: attached", T);
    wait_for(T, editor_view).expect("エディタの toplevel が出ない");
    let st = Command::new("swaymsg")
        .args(["-q", &format!("[app_id=\"{EDITOR_APP_ID}\"] floating enable, resize set 900 500")])
        .status()
        .unwrap();
    assert!(st.success());
    let view = wait_for(T, || editor_view().filter(|v| rect(v).2 == 900 && rect(v).3 == 500))
        .unwrap_or_else(|| panic!("900x500 にならない: {:?}", editor_view().map(|v| rect(&v))));
    let (x, y, _, _) = rect(&view);
    let drawn = wait_for(T, || (pixel(x + 880, y + 480) != [0, 0, 0]).then_some(()));
    let shot = screenshot("fil4_resized");
    assert!(drawn.is_some(), "元の大きさ (794x406) の外が描かれない = プラグインへ大きさが届いていない ({})", shot.display());
}
