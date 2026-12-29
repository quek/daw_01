//! `--editor-shell nested` の daw_plugin_host を私設の sway headless の中で回す (docs/plan_wayland_native.md §14 P1 の
//! 「signal と寿命」)。`make test-wayland` (scripts/test_wayland.sh) からしか回らない: `#[ignore]` + `-- --ignored`。
//! エディタは x42 の fil4 (LV2 の X11 UI、`nix develop` が `DAW01_TEST_LV2_X42` で渡す)。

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
    selftest_of(std::path::Path::new(&x42()).join("fil4.lv2"), FIL4, seconds)
}

/// `plugin` の `id` のエディタを `seconds` 秒開く。
fn selftest_of(plugin: std::path::PathBuf, id: &str, seconds: u32) -> Proc {
    let mut host = Command::new(HOST);
    host.args(["--editor-shell", "nested", "--editor-selftest"]).arg(plugin).args([id, &seconds.to_string()]);
    Proc::spawn(&mut host)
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

/// daw_gui (Wayland) の本体窓を export した handle を渡すと、エディタが本体の子になる (§7.1。sway は親付きの toplevel を
/// floating にする)。handle を渡さなければ tiled のまま。本体の daw_gui は `make build` で作った exe を使う。
#[test]
#[ignore = "make test-wayland"]
fn editor_becomes_a_child_of_the_daw_gui_main_window() {
    require_headless();
    let gui_exe = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/daw_gui");
    assert!(gui_exe.exists(), "target/debug/daw_gui が無い (make build)");
    let data = std::path::PathBuf::from(std::env::var_os("XDG_DATA_HOME").expect("XDG_DATA_HOME (wl_headless.sh)")).join("daw_01");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("plugin_database.json"), r#"{"entries":[]}"#).unwrap();
    let log_path = std::path::PathBuf::from(std::env::var_os("WL_HEADLESS_DIR").unwrap()).join("daw_gui_owner.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut gui = Command::new(&gui_exe)
        .arg("--background")
        .env("RUST_LOG", "info")
        .env_remove("DISPLAY")
        .stdout(log_file.try_clone().unwrap())
        .stderr(log_file)
        .spawn()
        .unwrap();
    let handle = wait_for(Duration::from_secs(60), || {
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        // 色つきの log (`handle` と `=` の間に ANSI が入る) なので、引用符の中身だけを取る。
        log.lines()
            .find(|l| l.contains("main window exported"))
            .and_then(|l| l.split('"').nth(1))
            .map(str::to_owned)
    });
    let result = std::panic::catch_unwind(|| {
        let handle = handle.expect("daw_gui が本体窓を export しない");
        let mut host = Proc::spawn(Command::new(HOST).env("DAW01_TEST_OWNER_HANDLE", &handle).args([
            "--editor-shell",
            "nested",
            "--editor-selftest",
            &format!("{}/fil4.lv2", x42()),
            FIL4,
            "6",
        ]));
        host.expect("editor-selftest: attached", T);
        let view = wait_for(T, editor_view).expect("エディタの toplevel が出ない");
        let floating = view["type"] == "floating_con";
        let shot = screenshot("editor_child_of_main");
        assert!(floating, "親付きの toplevel は floating のはず ({})", shot.display());
        host.expect("editor-selftest: SUCCESS", T);
    });
    unsafe { libc::kill(gui.id() as i32, libc::SIGTERM) };
    let _ = gui.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// 外からエディタへのドラッグは、`XdndAware` を名乗るのが容れ物ではなく**埋め込まれた子窓**でも届く (Redux / JUCE の形)。
/// プラグインの画面の役は、容れ物の子として出した試験用の X client。
#[test]
#[ignore = "make test-wayland"]
fn a_drag_reaches_the_plugins_child_window() {
    require_headless();
    let vptr_bin = std::env::var("ES_VPTR").expect("ES_VPTR (scripts/test_wayland.sh)");
    let client = std::path::Path::new(&vptr_bin).with_file_name("es_test_client");
    let mut host = selftest(40);
    host.expect("editor-selftest: attached", T);
    wait_for(T, editor_view).expect("エディタの toplevel が出ない");
    let xwayland = child_pids(host.child.id(), "Xwayland")[0];
    let cmdline = std::fs::read_to_string(format!("/proc/{xwayland}/cmdline")).unwrap();
    let display = cmdline.split('\0').find(|a| a.starts_with(':')).expect("Xwayland の display").to_owned();
    let mut plugin = Proc::spawn(
        Command::new(client)
            .env("DISPLAY", display)
            .args(["--child-of", "daw_plugin_host", "--size", "400x300", "--xdnd-target"]),
    );
    plugin.expect("MAPPED", T);

    let file = std::path::PathBuf::from(std::env::var_os("WL_HEADLESS_DIR").unwrap()).join("sample.wav");
    std::fs::write(&file, "x").unwrap();
    let (ex, ey, ..) = float_at(EDITOR_APP_ID, 400, 100);
    let (_source, grab) = dragon_source(&file, 20, 20);
    drag(&vptr_bin, grab, (ex + 200, ey + 150));
    assert_eq!(plugin.expect("DROP", T), format!("DROP file://{}", file.display()));
}

/// 検査用の VST3 (`tests/fixtures/editor_vst3.rs`)。拡張子が形式を決めるので、`.vst3` の名前で置き直す。
fn editor_vst3() -> std::path::PathBuf {
    let so = std::path::Path::new(HOST).with_file_name("examples").join("libeditor_vst3.so");
    let vst3 = std::path::PathBuf::from(std::env::var_os("WL_HEADLESS_DIR").unwrap()).join("editor.vst3");
    let _ = std::fs::remove_file(&vst3);
    std::fs::copy(&so, &vst3).unwrap_or_else(|e| panic!("{}: {e} (scripts/test_wayland.sh が作る)", so.display()));
    vst3
}

/// プラグインが続けて `resizeView` を呼ぶと、毎回 `onSize` が返る。`getSize` が `onSize` の前から新しい大きさを答える
/// プラグイン (JUCE) でも省かない。
#[test]
#[ignore = "make test-wayland"]
fn every_resize_view_is_answered_with_on_size() {
    require_headless();
    let mut host = selftest_of(editor_vst3(), "52525252525252525252525252525252", 3);
    for size in ["400x300", "500x350", "300x200", "450x320"] {
        let resize = format!("resizeView {size}");
        host.expect(&resize, T);
        host.expect(&format!("onSize {size}"), T);
        assert_eq!(host.seen.iter().rfind(|l| l.starts_with("resizeView")), Some(&resize), "次の resizeView の前に onSize が来ていない");
    }
}

/// プラグインの入力欄に focus があるときに別の workspace へ移って戻ると、クリックせずに、続けて打った文字が届く。
#[test]
#[ignore = "make test-wayland"]
fn keys_reach_the_plugin_again_after_switching_away_and_back() {
    require_headless();
    let vptr_bin = std::env::var("ES_VPTR").expect("ES_VPTR (scripts/test_wayland.sh)");
    let mut host = selftest_of(editor_vst3(), "46464646464646464646464646464646", 30);
    host.expect("editor-selftest: attached", T);
    let (x, y, ..) = float_at(EDITOR_APP_ID, 400, 100);
    // 検査の間、キーボードを 1 つつないでおく (無くなると、窓の focus も外れる)。Shift を打つと、窓に focus が来る。
    let mut keyboard = Command::new(&vptr_bin).args(ops(&[("key", 42, 0), ("sleep", 30_000, 0)])).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(800));
    // クリックして A を打ち (evdev 30 = X の 38)、ポインタを窓の外へ出す。
    let click = [("abs", x + 50, y + 50), ("click", 272, 0), ("sleep", 200, 0), ("key", 30, 0), ("abs", 10, 10), ("sleep", 100, 0)];
    vptr(&vptr_bin, &ops(&click));
    host.expect("key 38", T);
    let workspace = |name| assert!(Command::new("swaymsg").args(["-q", "workspace", name]).status().unwrap().success());
    workspace("2");
    host.expect("focus out", T);
    workspace("1");
    host.expect("focus in", T);
    // C (46 = 54)。
    vptr(&vptr_bin, &ops(&[("key", 46, 0), ("sleep", 200, 0)]));
    host.expect("key 54", T);
    let _ = keyboard.kill();
    let _ = keyboard.wait();
}
