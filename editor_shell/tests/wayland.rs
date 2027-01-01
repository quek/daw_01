//! editor_shell を私設の sway headless の中で端から端まで回す (docs/plan_wayland_native.md §14 P1 の自動の検証)。
//! `make test-wayland` (scripts/test_wayland.sh) からしか回らない: `#[ignore]` + `-- --ignored`。

#[path = "wl_support/mod.rs"]
mod wl_support;

use std::io::Write as _;
use std::process::{Command, Stdio};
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

/// エディタを 2 つ開いても、押した方に届く (X の screen ではどれも中央に重なっている)。
#[test]
#[ignore = "make test-wayland"]
fn a_click_reaches_the_editor_under_the_pointer() {
    require_headless();
    let client = |title: &str| format!("{CLIENT} --title {title} --size 400x300 --fixed");
    let mut h = harness(&format!("{} & sleep 1; {}; wait", client("under"), client("over")));
    let mut mapped = |title: &str, x: i64| {
        let win: u32 = h.expect("MAPPED", T).split(' ').nth(1).unwrap().parse().unwrap();
        wait_view_titled(title, T);
        let cmd = format!("[title=\"{title}\"] move position {x} 100");
        assert!(Command::new("swaymsg").args(["-q", &cmd]).status().unwrap().success());
        win
    };
    let (under, over) = (mapped("under", 20), mapped("over", 500));
    for (title, win) in [("under", under), ("over", over), ("under", under)] {
        let (x, y, ..) = rect(&wait_view_titled(title, T));
        vptr(VPTR, &ops(&[("abs", x + 200, y + 150), ("sleep", 100, 0), ("click", 272, 0), ("sleep", 100, 0)]));
        assert_eq!(h.expect("BUTTON", T), format!("BUTTON {win} 200 150"), "{title}");
    }
    kill_titled("under");
    kill_titled("over");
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

/// エディタの下にはみ出す変換の窓 (fcitx5) は、押した所の近くへ寄る。IME が元の位置へ動かし直しても、そこに居続ける。
#[test]
#[ignore = "make test-wayland"]
fn the_ime_window_comes_to_where_the_editor_was_clicked() {
    require_headless();
    let mut h = harness(&format!("{CLIENT} --title ime --size 400x300 --fixed --ime 0,310"));
    h.expect("READY", T);
    h.expect("MAPPED", T);
    let (x, y, _, _) = rect(&wait_view_titled("ime", T));
    std::thread::sleep(Duration::from_millis(300));
    let mut click = |at: (i64, i64)| {
        vptr(VPTR, &ops(&[("abs", x + at.0, y + at.1), ("click", 272, 0), ("sleep", 100, 0)]));
        let line = h.expect("IME", T);
        let v: Vec<i64> = line.split(' ').skip(1).map(|v| v.parse().unwrap()).collect();
        (v[0], v[1])
    };
    let first = click((120, 60));
    assert!(first.0 == 120 && (61..=100).contains(&first.1), "押した所のすぐ下でない: {first:?}");
    assert_eq!(pixel(x + first.0 + 50, y + first.1 + 15), rgb(0xffcc00), "絵も同じ所 ({})", screenshot("ime").display());
    // xdg_popup は後から動かせないので、自分の窓では最初の所に居続ける。
    assert_eq!(click((300, 200)), first, "動かし直されたら戻る");
    kill_titled("ime");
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
    let (_src, grab) = dragon_source(&file, 20, 20);
    drag(VPTR, grab, (x + w / 2, y + hh / 2));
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
    let (_src, grab) = dragon_source(&file, 20, 20);
    drag(VPTR, grab, reject);
    h.expect("XDND_DROP_REJECTED", T);
    drag(VPTR, grab, plain);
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
    drag(VPTR, grab, accept);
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
    drag(VPTR, (x + 50, y + hh / 2), to);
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
    drag(VPTR, grab, (1200, 100));
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        h.child.try_wait().unwrap().is_none(),
        "wl-shell / harness が落ちた"
    );
    // その後、受け手へ落とせる。
    let (mut target, to) = dragon_target(900, 600);
    drag(VPTR, grab, to);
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

/// キーを押したまま focus が別の窓へ移っても、そのキーは移った先の窓に届かず、離した後の次の押下はまた届く
/// (Ctrl+W でエディタを閉じると、押したまま次のエディタへ focus が移る)。
#[test]
#[ignore = "make test-wayland"]
fn a_key_held_across_a_focus_change_is_not_pressed_again() {
    require_headless();
    let focus = |title: &str| {
        let ok = Command::new("swaymsg").arg(format!("[title=\"^{title}$\"] focus")).status().unwrap().success();
        assert!(ok, "{title} に focus できない");
        std::thread::sleep(Duration::from_millis(300));
    };
    let mut h = harness(&format!(
        "{CLIENT} --title keys-a --size 300x200 --fixed & exec {CLIENT} --title keys-b --size 300x200 --fixed"
    ));
    h.expect("READY", T);
    wait_view_titled("keys-a", T);
    wait_view_titled("keys-b", T);
    focus("keys-a");
    // w を 1.5 秒押し、その間に b へ移る。続けて x を打つ。b に届くのは x だけ。
    let typed = Command::new("wtype").args(["-s", "500", "-P", "w", "-s", "1500", "-p", "w", "-s", "300", "x"]).spawn();
    let _typed = KillOnDrop(typed.expect("wtype (nix develop の中で回す)"));
    // `KEY <xid> <修飾の mask> <keycode>`
    let mut key = || {
        let line = h.expect("KEY", T);
        let mut words = line.split(' ').skip(1).map(str::to_owned);
        (words.next().unwrap(), words.last().unwrap())
    };
    let (a, held) = key();
    focus("keys-b");
    // a が受けた自動リピートの行は読み飛ばす。
    let next = std::iter::repeat_with(&mut key).find(|(win, _)| *win != a).unwrap().1;
    assert_ne!(next, held, "押したままの w が、移った先の窓でもう一度押された");
    kill_titled("keys-a");
    kill_titled("keys-b");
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

/// 親の X 窓・親の左上からの位置・絵の左上の色。
type Shown = (Option<u32>, (i32, i32), Option<[u8; 3]>);

/// 本体の役: 口で受けた窓と絵。
struct Gui {
    link: editor_wire::Link,
    buffers: std::collections::HashMap<u64, (editor_wire::BufferKind, Vec<std::os::fd::OwnedFd>)>,
    /// xid → (親と位置, 最後の絵の左上の色)。
    windows: std::collections::BTreeMap<u32, Shown>,
    commits: usize,
}

impl Gui {
    /// `done` になるまで受ける (絵はその場で読んで返す)。
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        use editor_wire::{BufferKind, ToGui, ToShell};
        use std::os::unix::fs::FileExt as _;
        let end = std::time::Instant::now() + T;
        while !done(self) {
            assert!(std::time::Instant::now() < end, "{what}: {:?} commits={}", self.windows, self.commits);
            let (msg, fds) = match self.link.recv::<ToGui>(&mut Vec::new(), false) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(e) => panic!("{what}: {e}"),
            };
            match msg {
                ToGui::Map { xid, parent, at, .. } => {
                    self.windows.insert(xid, (parent, at, None));
                }
                ToGui::Unmap { xid } => {
                    self.windows.remove(&xid);
                }
                ToGui::Buffer { id, kind, .. } => {
                    self.buffers.insert(id, (kind, fds));
                }
                ToGui::CaughtUp { .. } | ToGui::Resending => {}
                ToGui::BufferGone { id } => {
                    self.buffers.remove(&id);
                }
                ToGui::Commit { xid, buffer } => {
                    let (kind, fds) = &self.buffers[&buffer];
                    let BufferKind::Shm { offset, .. } = kind else { panic!("pixman の sway で dmabuf が来た") };
                    let mut px = [0u8; 4];
                    let file = std::fs::File::from(fds[0].try_clone().unwrap());
                    file.read_exact_at(&mut px, u64::from(*offset)).unwrap();
                    self.windows.get_mut(&xid).unwrap().2 = Some([px[2], px[1], px[0]]);
                    self.commits += 1;
                    self.link.send(&ToShell::Return { buffer }, &[]).unwrap();
                    self.link.send(&ToShell::Drawn { xid }, &[]).unwrap();
                }
                ToGui::Ask(_) => {}
            }
        }
    }
}

/// 出し先を 窓 → 本体 → 両方 → 隠す → 本体 → 窓 と替えても、静止したエディタの絵とメニューが、出した先へ出る。
#[test]
#[ignore = "make test-wayland"]
fn an_editor_moves_between_its_own_window_and_the_main_window() {
    require_headless();
    let listener = editor_wire::listen(std::env::temp_dir().join(format!("es_{}.sock", std::process::id()))).unwrap();
    let mut h = Proc::spawn(
        Command::new(HARNESS)
            .env(editor_wire::SOCKET_ENV, listener.path())
            .stdin(Stdio::piped())
            .args(["--", CLIENT, "--title", "route", "--size", "400x300", "--fixed"])
            .args(["--popup", "50,60,100,80,cc3333", "--exit-after-ms", "15000"]),
    );
    let mut gui =
        Gui { link: listener.accept().unwrap(), buffers: Default::default(), windows: Default::default(), commits: 0 };
    let xid = |line: String| line.split(' ').nth(1).unwrap().parse::<u32>().unwrap();
    let win = xid(h.expect("MAPPED", T));
    let popup = xid(h.expect("POPUP", T));
    let (x, y, ..) = rect(&wait_view_titled("route", T));
    let mut stdin = h.child.stdin.take().unwrap();
    let mut route = |w: u8, p: u8| writeln!(stdin, "ROUTE {win} {w} {p}").unwrap();
    let on_screen = |shown: bool| {
        let seen = || !find_views(&sway_tree(), &|n| n["name"] == "route").is_empty();
        assert!(wait_for(T, || (seen() == shown).then_some(())).is_some(), "自分の窓: {shown} のはず");
    };
    let both_drawn = move |g: &Gui| {
        g.windows.get(&win) == Some(&(None, (0, 0), Some(rgb(0x3366cc))))
            && g.windows.get(&popup) == Some(&(Some(win), (50, 60), Some(rgb(0xcc3333))))
    };

    route(0, 1);
    gui.until("本体へ", both_drawn);
    on_screen(false);
    route(1, 1);
    on_screen(true);
    gui.until("両方", both_drawn);
    route(0, 0);
    gui.until("隠す", |g| g.windows.is_empty());
    on_screen(false);
    route(0, 1);
    gui.until("また本体へ", both_drawn);
    // GPU を作り直したとき: 動いていない窓でも、もう 1 度絵が来る。
    let before = gui.commits;
    gui.link.send(&editor_wire::ToShell::Resend, &[]).unwrap();
    gui.until("送り直し", |g| g.commits >= before + 2);
    route(1, 0);
    on_screen(true);
    gui.until("窓へ戻す", |g| g.windows.is_empty());
    std::thread::sleep(Duration::from_millis(300));
    let shot = screenshot("route");
    assert_eq!(pixel(x + 10, y + 10), rgb(0x3366cc), "窓の絵 ({})", shot.display());
    assert_eq!(pixel(x + 100, y + 100), rgb(0xcc3333), "メニューの絵");
    assert!(h.child.try_wait().unwrap().is_none(), "wl-shell が先に終わった");
}

/// 動き続けるエディタの絵が、出し先を替えても止まらない (替えたときに描画待ちの合図を失うと、そこで固まる)。
#[test]
#[ignore = "make test-wayland"]
fn a_moving_picture_keeps_moving_after_the_editor_changes_places() {
    require_headless();
    let listener = editor_wire::listen(std::env::temp_dir().join(format!("es_m{}.sock", std::process::id()))).unwrap();
    let mut h = Proc::spawn(
        Command::new(HARNESS)
            .env(editor_wire::SOCKET_ENV, listener.path())
            .stdin(Stdio::piped())
            .args(["--", CLIENT, "--title", "moving", "--size", "400x300", "--fixed", "--animate"]),
    );
    let mut gui =
        Gui { link: listener.accept().unwrap(), buffers: Default::default(), windows: Default::default(), commits: 0 };
    let win: u32 = h.expect("MAPPED", T).split(' ').nth(1).unwrap().parse().unwrap();
    wait_view_titled("moving", T);
    let mut stdin = h.child.stdin.take().unwrap();
    for round in 0..3 {
        std::thread::sleep(Duration::from_millis(200));
        writeln!(stdin, "ROUTE {win} 0 1").unwrap();
        let before = gui.commits;
        gui.until(&format!("{round} 回目に動き続ける"), |g| g.commits >= before + 20);
        writeln!(stdin, "ROUTE {win} 1 0").unwrap();
        gui.until("窓へ戻す", |g| g.windows.is_empty());
    }
    let (x, y, ..) = rect(&wait_view_titled("moving", T));
    let mut seen = std::collections::BTreeSet::new();
    let moving = wait_for(T, || {
        seen.insert(pixel(x + 10, y + 10));
        (seen.len() >= 5).then_some(())
    });
    assert!(moving.is_some(), "自分の窓へ戻した後に絵が止まった: {seen:?}");
}

/// 本体の中に出しているエディタへ、daw_gui が運んでいるファイルを渡す: 入る・動く・出る・落とすが X の受け手に届く。入った直後に
/// 落としても、落とし物は届く。入っていないのに落としても、何も起きない。
#[test]
#[ignore = "make test-wayland"]
fn files_carried_over_an_editor_in_the_main_window_reach_it() {
    use editor_wire::ToShell;
    require_headless();
    let listener = editor_wire::listen(std::env::temp_dir().join(format!("es_f{}.sock", std::process::id()))).unwrap();
    let mut h = Proc::spawn(
        Command::new(HARNESS)
            .env(editor_wire::SOCKET_ENV, listener.path())
            .stdin(Stdio::piped())
            .args(["--", CLIENT, "--title", "files", "--size", "400x300", "--fixed", "--xdnd-target"]),
    );
    let mut gui =
        Gui { link: listener.accept().unwrap(), buffers: Default::default(), windows: Default::default(), commits: 0 };
    let xid: u32 = h.expect("MAPPED", T).split(' ').nth(1).unwrap().parse().unwrap();
    let mut stdin = h.child.stdin.take().unwrap();
    writeln!(stdin, "ROUTE {xid} 0 1").unwrap();
    gui.until("本体へ", |g| g.windows.get(&xid).is_some_and(|w| w.2.is_some()));

    let send = |msg: ToShell| gui.link.send(&msg, &[]).unwrap();
    let entered = |at| ToShell::FilesEntered { xid, at, uris: vec!["file:///a%20b.wav".into(), "file:///c.wav".into()] };
    let position = |line: String| -> Vec<i32> { line.split(' ').skip(1).map(|v| v.parse().unwrap()).collect() };
    send(ToShell::FilesDropped);
    send(entered((10.0, 20.0)));
    assert_eq!(h.expect("XDND_ENTER", T), "XDND_ENTER text/uri-list");
    let from = position(h.expect("XDND_POSITION", T));
    send(ToShell::FilesMoved { at: (110.0, 70.0) });
    let to = position(h.expect("XDND_POSITION", T));
    assert_eq!((to[0] - from[0], to[1] - from[1]), (100, 50));
    send(ToShell::FilesLeft);
    h.expect("XDND_LEAVE", T);
    for _ in 0..2 {
        send(entered((200.0, 150.0)));
        send(ToShell::FilesDropped);
        assert!(h.expect("DROP", T).starts_with("DROP file:///a%20b.wav"));
        // XWM が覚えるドロップは 1 つ。受け手の XdndFinished が届く前に次を始めると、次の方が終わったことになる。
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(h.child.try_wait().unwrap().is_none(), "wl-shell が先に終わった");
}
