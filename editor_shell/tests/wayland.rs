//! editor_shell を私設の sway headless の中で端から端まで回す (docs/plan_wayland_native.md §14 P1 の自動の検証)。
//! `make test-wayland` (scripts/test_wayland.sh) からしか回らない: `#[ignore]` + `-- --ignored`。
#![cfg(target_os = "linux")]

#[path = "wl_support/mod.rs"]
mod wl_support;

use std::process::Command;
use std::time::Duration;

use wl_support::*;

const HARNESS: &str = env!("CARGO_BIN_EXE_es_harness");
const CLIENT: &str = env!("CARGO_BIN_EXE_es_test_client");
const VPTR: &str = env!("CARGO_BIN_EXE_es_vptr");
const T: Duration = Duration::from_secs(5);

fn harness(script: &str) -> Proc {
    Proc::spawn(Command::new(HARNESS).args(["--", "sh", "-c", script]))
}

fn kill_titled(title: &str) {
    let st = Command::new("swaymsg")
        .args(["-q", &format!("[title=\"{title}\"] kill")])
        .status()
        .unwrap();
    assert!(st.success(), "swaymsg kill {title}");
}

/// 画素・app_id・クリックの座標 (toplevel と、親の外まではみ出す override-redirect)・✕ → WM_DELETE_WINDOW。
#[test]
#[ignore = "make test-wayland"]
fn toplevel_pixels_click_and_close() {
    require_headless();
    let mut h = harness(&format!(
        "{CLIENT} --title basic --size 400x300 --fixed --color 3366cc --popup 350,250,150,100,cc3333"
    ));
    h.expect("READY", T);
    let win: u32 = h
        .expect("MAPPED", T)
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let popup: u32 = h
        .expect("POPUP", T)
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let view = wait_view_titled("basic", T);
    assert_eq!(view["app_id"], editor_shell_app_id());
    let (x, y, w, hh) = rect(&view);
    assert_eq!(
        (w, hh),
        (400, 300),
        "大きさの固定された窓は X の大きさのまま"
    );
    std::thread::sleep(Duration::from_millis(300));
    let shot = screenshot("basic");
    assert_eq!(
        pixel(x + 100, y + 100),
        rgb(0x3366cc),
        "toplevel の画素 ({})",
        shot.display()
    );
    assert_eq!(
        pixel(x + 370, y + 270),
        rgb(0xcc3333),
        "popup の画素 (親の中)"
    );
    assert_eq!(
        pixel(x + 450, y + 330),
        rgb(0xcc3333),
        "popup の画素 (親の外)"
    );

    vptr(
        VPTR,
        &ops(&[
            ("abs", x + 200, y + 150),
            ("click", 272, 0),
            ("sleep", 100, 0),
        ]),
    );
    assert_eq!(h.expect("BUTTON", T), format!("BUTTON {win} 200 150"));
    vptr(
        VPTR,
        &ops(&[
            ("abs", x + 450, y + 330),
            ("click", 272, 0),
            ("sleep", 100, 0),
        ]),
    );
    assert_eq!(h.expect("BUTTON", T), format!("BUTTON {popup} 100 80"));

    kill_titled("basic");
    h.expect("DELETE", T);
    assert_eq!(
        h.wait_exit(T),
        Some(0),
        "wl-shell は最後まで生きている (harness の 4 = 先に終わった)"
    );
}

/// override-redirect ではないメニュー (LSP Plugins: _NET_WM_WINDOW_TYPE が NORMAL 先頭、WM_TRANSIENT_FOR で親子) も
/// popup として X の位置に出る。サブメニューは親メニューの子で、親側の toplevel は増えない。
#[test]
#[ignore = "make test-wayland"]
fn managed_menus_are_popups_at_their_x_position() {
    require_headless();
    let mut h = harness(&format!(
        "{CLIENT} --title menus --size 400x300 --fixed --menu --popup 300,50,150,200,cc3333 --popup 450,80,120,150,33cc33"
    ));
    h.expect("READY", T);
    h.expect("MAPPED", T);
    h.expect("POPUP", T);
    let sub: u32 = h
        .expect("POPUP", T)
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let view = wait_view_titled("menus", T);
    let (x, y, _, _) = rect(&view);
    std::thread::sleep(Duration::from_millis(300));
    let views = find_views(&sway_tree(), &|n| n["app_id"] == editor_shell_app_id());
    assert_eq!(
        views.len(),
        1,
        "メニューが toplevel になっている: {views:?}"
    );
    let shot = screenshot("menus");
    assert_eq!(
        pixel(x + 350, y + 100),
        rgb(0xcc3333),
        "メニュー (親の中) ({})",
        shot.display()
    );
    assert_eq!(pixel(x + 430, y + 240), rgb(0xcc3333), "メニュー (親の外)");
    assert_eq!(pixel(x + 500, y + 150), rgb(0x33cc33), "サブメニュー");

    vptr(
        VPTR,
        &ops(&[
            ("abs", x + 500, y + 150),
            ("click", 272, 0),
            ("sleep", 100, 0),
        ]),
    );
    assert_eq!(h.expect("BUTTON", T), format!("BUTTON {sub} 50 70"));

    kill_titled("menus");
    h.expect("DELETE", T);
    assert_eq!(h.wait_exit(T), Some(0), "wl-shell が途中で終わった");
}

/// 画面の右端からはみ出すサブメニューは親メニューの左へ折り返す (Slide だけだと親メニューに重なる)。X 窓も
/// 折り返した位置へ動き、クリックはサブメニューに届く。
#[test]
#[ignore = "make test-wayland"]
fn submenu_flips_left_at_the_screen_edge() {
    require_headless();
    let mut h = harness(&format!(
        "{CLIENT} --title edge --size 400x300 --fixed --menu --popup-after-ms 1500 \
         --popup 300,50,150,200,cc3333 --popup 450,80,120,150,33cc33"
    ));
    h.expect("READY", T);
    h.expect("MAPPED", T);
    wait_view_titled("edge", T);
    // toplevel の右端を画面の右端から 50 px に置く (サブメニューは 120 px はみ出す)。
    let screen_w = rect(&sway_tree()).2;
    let st = Command::new("swaymsg")
        .args([
            "-q",
            &format!("[title=\"edge\"] move position {} 100", screen_w - 450),
        ])
        .status()
        .unwrap();
    assert!(st.success());
    h.expect("POPUP", T);
    let sub: u32 = h
        .expect("POPUP", T)
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let (x, y, _, _) = rect(&wait_view_titled("edge", T));
    assert_eq!(x, screen_w - 450, "toplevel を動かせていない");
    std::thread::sleep(Duration::from_millis(300));
    let shot = screenshot("edge");
    assert_eq!(
        pixel(x + 350, y + 100),
        rgb(0xcc3333),
        "メニュー ({})",
        shot.display()
    );
    assert_eq!(
        pixel(x + 240, y + 150),
        rgb(0x33cc33),
        "サブメニューが親メニューの左に折り返していない"
    );

    vptr(
        VPTR,
        &ops(&[
            ("abs", x + 240, y + 150),
            ("click", 272, 0),
            ("sleep", 100, 0),
        ]),
    );
    assert_eq!(
        h.expect("BUTTON", T),
        format!("BUTTON {sub} 60 70"),
        "X 窓が折り返した位置へ動いていない"
    );

    kill_titled("edge");
    h.expect("DELETE", T);
    assert_eq!(h.wait_exit(T), Some(0), "wl-shell が途中で終わった");
}

/// popup の木の規則 1: 子が載ったまま親の popup を下ろす / popup を開いたままエディタを閉じる、の後も
/// 接続 B が切れず、次の窓を出せる。
#[test]
#[ignore = "make test-wayland"]
fn popup_lifetimes_keep_parent_connection() {
    require_headless();
    let mut h = harness(&format!(
        "{CLIENT} --title tooltip --popup 40,40,200,150 --popup 100,100,120,40,33cc33 --unmap-popups-after-ms 300 --exit-after-ms 300; \
         {CLIENT} --title closing --popup 40,40,200,150 --popup 100,100,120,40,33cc33; \
         {CLIENT} --title third"
    ));
    h.expect("READY", T);
    for _ in 0..2 {
        h.expect("UNMAPPED", T);
    }
    h.expect("EXIT", T);
    wait_view_titled("closing", T);
    h.expect("POPUP", T);
    h.expect("POPUP", T);
    std::thread::sleep(Duration::from_millis(200));
    kill_titled("closing");
    h.expect("DELETE", T);
    wait_view_titled("third", T);
    kill_titled("third");
    h.expect("DELETE", T);
    assert_eq!(
        h.wait_exit(T),
        Some(0),
        "wl-shell が途中で終わった (接続 B の致命的なエラー?)"
    );
}

/// X から来る文字列: NUL を含む / 8 KiB の _NET_WM_NAME でも落ちず、title は切られる (§3.2 の 8)。
#[test]
#[ignore = "make test-wayland"]
fn hostile_titles_are_sanitized() {
    require_headless();
    let mut h = harness(&format!(
        "{CLIENT} --title-nul & {CLIENT} --title-long & wait"
    ));
    h.expect("READY", T);
    wait_view_titled("beforeafter", T);
    let long = wait_for(T, || {
        find_views(&sway_tree(), &|n| {
            n["name"].as_str().is_some_and(|s| s.starts_with("LLLL"))
        })
        .pop()
    })
    .expect("長い title の view");
    assert_eq!(long["name"].as_str().unwrap().len(), 1024);
    kill_titled("beforeafter");
    let st = Command::new("swaymsg")
        .args(["-q", "[title=\"^LLLL\"] kill"])
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(h.wait_exit(T), Some(0));
}

fn editor_shell_app_id() -> &'static str {
    "io.github.quek.daw_01.PluginEditor"
}

fn ops(list: &[(&str, i64, i64)]) -> Vec<String> {
    let mut v = Vec::new();
    for &(op, a, b) in list {
        v.push(op.to_string());
        v.push(a.to_string());
        if op == "abs" {
            v.push(b.to_string());
        }
    }
    v
}

/// Wayland のドラッグ元 (dragon-drop、GTK3) を起こし、左上へ寄せる。返り値は掴む点 (画面の座標)。
fn dragon_source(file: &std::path::Path) -> (Proc, (i64, i64)) {
    let p = Proc::spawn(
        Command::new("dragon-drop")
            .env("GDK_BACKEND", "wayland")
            .arg(file),
    );
    let find = || find_views(&sway_tree(), &|n| n["app_id"] == "dragon-drop").pop();
    wait_for(T, find).expect("dragon-drop の窓が出ない");
    let st = Command::new("swaymsg")
        .args([
            "-q",
            "[app_id=\"dragon-drop\"] floating enable, move position 20 20",
        ])
        .status()
        .unwrap();
    assert!(st.success());
    let v = wait_for(T, || find().filter(|v| rect(v).0 == 20)).expect("dragon-drop が動かない");
    let (x, y, _, h) = rect(&v);
    (p, (x + 50, y + h / 2))
}

/// `from` で押して `to` まで動かして離す。GTK が drag を始めるよう、押した後に少しずつ動かす。
fn drag(from: (i64, i64), to: (i64, i64)) {
    let mut o = ops(&[
        ("abs", from.0, from.1),
        ("sleep", 200, 0),
        ("down", 272, 0),
        ("sleep", 100, 0),
    ]);
    for i in 1..=6 {
        let (x, y) = (
            from.0 + (to.0 - from.0) * i / 6,
            from.1 + (to.1 - from.1) * i / 6,
        );
        o.extend(ops(&[("abs", x, y), ("sleep", 120, 0)]));
    }
    o.extend(ops(&[
        ("abs", to.0 + 3, to.1 + 3),
        ("sleep", 300, 0),
        ("up", 272, 0),
        ("sleep", 300, 0),
    ]));
    vptr(VPTR, &o);
}

fn drop_file() -> std::path::PathBuf {
    let p = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("wayland")
        .join("drop_me.txt");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, "hello\n").unwrap();
    p
}

/// 外 (Wayland) → エディタ (X): 親の drag の offer が XDND になって X の受け手に uri-list が届き、finish まで通る (§8.1)。
#[test]
#[ignore = "make test-wayland"]
fn wayland_drag_drops_uri_list_on_x_window() {
    require_headless();
    let file = drop_file();
    let mut h = harness(&format!(
        "{CLIENT} --title xdnd --size 400x300 --fixed --xdnd-target"
    ));
    h.expect("READY", T);
    h.expect("MAPPED", T);
    let (x, y, w, hh) = rect(&wait_view_titled("xdnd", T));
    let (_src, grab) = dragon_source(&file);
    drag(grab, (x + w / 2, y + hh / 2));
    // GTK は move 用の `DELETE` も並べる。
    let enter = h.expect("XDND_ENTER", T);
    assert!(
        enter.split([' ', ',']).any(|m| m == "text/uri-list"),
        "{enter}"
    );
    h.expect("XDND_POSITION", T);
    assert_eq!(
        h.expect("DROP", T),
        format!("DROP file://{}", file.display())
    );
    kill_titled("xdnd");
    h.expect("DELETE", T);
    assert_eq!(h.wait_exit(T), Some(0));
}

/// 受け手が拒む / XDND を話さない X 窓に落とす / 落とさずに外へ出る、のどれでも接続 B が切れず、その後の drag が届く
/// (finish の条件を外すと親の compositor が接続ごと切る。§8.1)。
#[test]
#[ignore = "make test-wayland"]
fn wayland_drag_failures_keep_parent_connection() {
    require_headless();
    let file = drop_file();
    let mut h = harness(&format!(
        "{CLIENT} --title reject --size 300x200 --fixed --xdnd-reject & \
         {CLIENT} --title plain --size 300x200 --fixed --color 33cc33 & \
         {CLIENT} --title accept --size 300x200 --fixed --color cc3333 --xdnd-target & wait"
    ));
    h.expect("READY", T);
    let place = |title: &str, x: i64, y: i64| {
        wait_view_titled(title, T);
        let st = Command::new("swaymsg")
            .args(["-q", &format!("[title=\"{title}\"] move position {x} {y}")])
            .status()
            .unwrap();
        assert!(st.success());
        let v = wait_for(T, || {
            find_views(&sway_tree(), &|n| n["name"] == title)
                .pop()
                .filter(|v| rect(v).0 == x)
        })
        .unwrap();
        let (vx, vy, vw, vh) = rect(&v);
        (vx + vw / 2, vy + vh / 2)
    };
    let reject = place("reject", 100, 300);
    let plain = place("plain", 480, 300);
    let accept = place("accept", 860, 300);
    let (_src, grab) = dragon_source(&file);
    drag(grab, reject);
    h.expect("XDND_DROP_REJECTED", T);
    drag(grab, plain);
    // 落とさずに戻る: accept の窓の上を通ってドラッグ元へ戻して離す。
    let mut o = ops(&[
        ("abs", grab.0, grab.1),
        ("sleep", 200, 0),
        ("down", 272, 0),
        ("sleep", 100, 0),
    ]);
    for p in [
        (grab.0 + 30, grab.1 + 10),
        (400, 200),
        accept,
        (400, 200),
        (grab.0 + 5, grab.1),
    ] {
        o.extend(ops(&[("abs", p.0, p.1), ("sleep", 150, 0)]));
    }
    o.extend(ops(&[("up", 272, 0), ("sleep", 300, 0)]));
    vptr(VPTR, &o);
    h.expect("XDND_LEAVE", T);
    drag(grab, accept);
    assert_eq!(
        h.expect("DROP", T),
        format!("DROP file://{}", file.display())
    );
    for t in ["reject", "plain", "accept"] {
        kill_titled(t);
    }
    assert_eq!(
        h.wait_exit(T),
        Some(0),
        "wl-shell が途中で終わった (接続 B の致命的なエラー?)"
    );
}

/// Wayland の落とし先 (dragon-drop --target、GTK3)。出力は `--print-path` で stdout へ。
fn dragon_target(x: i64, y: i64) -> (Proc, (i64, i64)) {
    let p = Proc::spawn(
        Command::new("dragon-drop")
            .env("GDK_BACKEND", "wayland")
            .args(["--target", "--print-path"]),
    );
    let find = || find_views(&sway_tree(), &|n| n["app_id"] == "dragon-drop").pop();
    wait_for(T, find).expect("dragon-drop (target) の窓が出ない");
    let st = Command::new("swaymsg")
        .args([
            "-q",
            &format!("[app_id=\"dragon-drop\"] floating enable, move position {x} {y}"),
        ])
        .status()
        .unwrap();
    assert!(st.success());
    let v =
        wait_for(T, || find().filter(|v| rect(v).0 == x)).expect("dragon-drop (target) が動かない");
    let (vx, vy, vw, vh) = rect(&v);
    (p, (vx + vw / 2, vy + vh / 2))
}

/// エディタ (X) → 外 (Wayland): X のプラグインの drag が、窓の外へ出た時点で親の drag に渡り、Wayland の落とし先に
/// path が届く (§8.1 の `ParentHandoff`)。
#[test]
#[ignore = "make test-wayland"]
fn x_drag_is_handed_off_to_a_wayland_target() {
    require_headless();
    let file = drop_file();
    let mut h = harness(&format!(
        "env GDK_BACKEND=x11 dragon-drop {}",
        file.display()
    ));
    h.expect("READY", T);
    let src = wait_for(T, || {
        find_views(&sway_tree(), &|n| n["app_id"] == editor_shell_app_id()).pop()
    })
    .expect("X の drag 元");
    let (x, y, w, hh) = rect(&src);
    let (mut target, to) = dragon_target(900, 600);
    drag((x + 50, y + hh / 2), to);
    let got = target.expect("/", T);
    assert_eq!(got, file.display().to_string());
    let _ = w;
}

/// X の drag を外の何もない所で離す / 外の受け手が受け取らない (cancel) でも接続 B が切れず、その後の drag が通る。
#[test]
#[ignore = "make test-wayland"]
fn x_drag_released_over_nothing_keeps_parent_connection() {
    require_headless();
    let file = drop_file();
    let mut h = harness(&format!(
        "env GDK_BACKEND=x11 dragon-drop {}",
        file.display()
    ));
    h.expect("READY", T);
    let src = wait_for(T, || {
        find_views(&sway_tree(), &|n| n["app_id"] == editor_shell_app_id()).pop()
    })
    .expect("X の drag 元");
    let (x, y, _, hh) = rect(&src);
    let grab = (x + 50, y + hh / 2);
    // 何もない所 (窓の外) で離す。
    drag(grab, (1200, 100));
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        h.child.try_wait().unwrap().is_none(),
        "wl-shell / harness が落ちた"
    );
    // その後、受け手へ落とせる。
    let (mut target, to) = dragon_target(900, 600);
    drag(grab, to);
    assert_eq!(target.expect("/", T), file.display().to_string());
}

/// X (エディタ) で copy → 外 (Wayland) で paste: X の CLIPBOARD が親の selection になる (§P8)。親の `set_selection` は
/// keyboard focus を持つ toplevel の serial でないと受け付けられないので、窓 (sway が focus を移す) を出してから copy する。
#[test]
#[ignore = "make test-wayland"]
fn x_clipboard_reaches_a_wayland_app() {
    require_headless();
    let _kbd = virtual_keyboard();
    let mut h = harness(&format!(
        "{CLIENT} --title cb --size 400x300 --fixed --exit-after-ms 20000 & sleep 3; printf 'from-x' | xclip -selection clipboard -i; sleep 15"
    ));
    h.expect("READY", T);
    h.expect("MAPPED", T);
    let got = wait_for(Duration::from_secs(10), || {
        let out = Command::new("wl-paste").arg("--no-newline").output().ok()?;
        (out.status.success() && out.stdout == b"from-x").then_some(())
    });
    kill_titled("cb");
    assert!(got.is_some(), "X の copy が親の selection に出ない");
}

/// 外 (Wayland) で copy → X (エディタ) で paste。
#[test]
#[ignore = "make test-wayland"]
fn wayland_clipboard_reaches_an_x_app() {
    require_headless();
    let _kbd = virtual_keyboard();
    let mut h = harness(&format!(
        "{CLIENT} --title cb2 --size 400x300 --fixed --exit-after-ms 20000 & sleep 4; for i in 1 2 3 4 5 6 7 8; do echo \"PASTE:$(xclip -o -selection clipboard 2>/dev/null)\"; sleep 1; done"
    ));
    h.expect("READY", T);
    h.expect("MAPPED", T);
    let copy = KillOnDrop(
        Command::new("wl-copy")
            .arg("from-wayland")
            .spawn()
            .expect("wl-copy"),
    );
    let line = h.expect("PASTE:from-wayland", Duration::from_secs(15));
    assert!(line.contains("from-wayland"), "{line}");
    drop(copy);
    kill_titled("cb2");
}

/// 私設の sway headless には keyboard が無く、seat が keyboard の capability を持たない (= focus も selection も成り立たない)。
/// wtype が仮想 keyboard を作って 60 秒保つ (drop で止める)。
fn virtual_keyboard() -> KillOnDrop {
    let child = Command::new("wtype")
        .args(["-M", "shift", "-s", "60000", "-m", "shift"])
        .spawn()
        .expect("wtype (nix develop の中で回す)");
    std::thread::sleep(Duration::from_millis(500));
    KillOnDrop(child)
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
