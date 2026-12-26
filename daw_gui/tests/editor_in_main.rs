//! プラグインのエディタを本体の中に出す (`docs/plan_daw_screen_mv.md` §5.5) を、私設の sway headless の中で実物の
//! プラグイン (x42 の fil4) で確かめる (`make test-wayland`)。操作は `tests/scripts/editor_in_main.js`、絵の検査はここ。
#![cfg(target_os = "linux")]

#[path = "../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use wl_support::{Proc, find_views, grab, screenshot, sway_tree};

const T: Duration = Duration::from_secs(40);

/// エディタの自分の窓。
fn editor_windows() -> usize {
    find_views(&sway_tree(), &|n| n["name"].as_str().is_some_and(|t| t.starts_with("Plugin — "))).len()
}

/// 違う画素の数。
fn changed(a: &[[u8; 3]], b: &[[u8; 3]]) -> usize {
    a.iter().zip(b).filter(|(a, b)| a != b).count()
}

/// 本体の中の fil4 を操作する: 緑の点 (397Hz) を上へ引くと曲線が変わり、画面の右下の角を内へ引くと絵が縮む。
fn operate(before: &[[u8; 3]], middle: (i64, i64, i64, i64)) {
    let vptr = std::env::var("ES_VPTR").expect("ES_VPTR (scripts/test_wayland.sh が渡す)");
    wl_support::drag(&vptr, (716, 203), (716, 150));
    let after = grab(middle);
    screenshot("editor_dragged");
    assert!(changed(before, &after) > 100, "点を動かしても曲線が変わらない: {}", changed(before, &after));
    let edge = (1040, 400, 80, 100);
    let shown = grab(edge);
    wl_support::drag(&vptr, (1146, 542), (846, 372));
    screenshot("editor_scaled");
    let bare = changed(&shown, &grab(edge));
    assert!(bare > shown.len() / 2, "角を引いても絵が縮まない: {bare}");
}

fn fil4() -> serde_json::Value {
    let bundle = std::env::var("DAW01_TEST_LV2_X42").expect("DAW01_TEST_LV2_X42 (dev shell)") + "/fil4.lv2";
    serde_json::json!({ "format": "Lv2", "path": bundle, "id": "http://gareus.org/oss/lv2/fil4#stereo" })
}

/// `plugin` のエディタを出し入れする DAW。最初に本体の中へ出した所で `operate` ms 待つ。
fn start(plugin: &serde_json::Value, operate: u32, log: &str) -> Proc {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/editor_in_main.js");
    Proc::spawn(
        Command::new(env!("CARGO_BIN_EXE_daw_gui"))
            .arg("--script")
            .arg(script)
            .args(["--gui", "--mute", "--arg", "hold=700", "--arg"])
            .arg(format!("operate={operate}"))
            .arg("--arg")
            .arg(format!("plugins=[{plugin}]"))
            .env("RUST_LOG", log)
            .env_remove("DISPLAY"),
    )
}

/// 別の窓 → 本体の中 → 別の窓 → 本体の中 → 別の窓 と移して、出した先に絵が出る (§5.7 の 2)。
#[test]
#[ignore = "make test-wayland"]
fn an_editor_goes_into_the_main_window_and_back() {
    wl_support::write_empty_plugin_db();
    // 手で別のプラグインを試すとき: DAW01_EDITOR_PLUGIN='{"format":"Clap","path":…,"id":…}'
    let plugin = std::env::var("DAW01_EDITOR_PLUGIN").map_or_else(
        |_| fil4(),
        |p| serde_json::from_str(&p).unwrap(),
    );
    let mut p = start(&plugin, 7000, "info,daw_gui::editor_link=debug");
    // 本体の画面の真ん中 (エディタの絵が出る所)。
    let middle = (500, 200, 300, 200);
    let step = |p: &mut Proc, name: &str| {
        p.expect(&format!("STEP {name}"), T);
        screenshot(&format!("editor_{name}"));
        (editor_windows(), grab(middle))
    };
    let (windows, _) = step(&mut p, "window");
    assert_eq!(windows, 1, "最初は別の窓");
    let mut pictures = Vec::new();
    for round in 1..=2 {
        let (windows, picture) = step(&mut p, &format!("main{round}"));
        assert_eq!(windows, 0, "{round} 回目: 本体の中にあるとき、別の窓は無い");
        if round == 1 {
            operate(&picture, middle);
        }
        pictures.push(picture);
        let (windows, _) = step(&mut p, &format!("window{round}"));
        assert_eq!(windows, 1, "{round} 回目: 別の窓へ戻った");
    }
    let (windows, bare) = step(&mut p, "closed");
    assert_eq!(windows, 0, "閉じた");
    for picture in pictures {
        let differs = changed(&picture, &bare);
        assert!(differs > bare.len() / 2, "本体の中にエディタの絵が出ていない: {differs} / {}", bare.len());
    }
    assert_eq!(p.wait_exit(T), Some(0));
}

/// 本体の中のエディタで: つまみの無限ドラッグがマウスの動いた分だけ回る (続けて 2 回)。押して離した後もキーが届く。
/// タイトルバーで動かした後も同じ。プラグインの画面は、カーソルを `XWarpPointer` で戻し続ける試験用の X client。
#[test]
#[ignore = "make test-wayland"]
fn an_endless_drag_and_keys_reach_an_editor_in_the_main_window() {
    wl_support::write_empty_plugin_db();
    let mut p = start(&fil4(), 30000, "info");
    p.expect("STEP main1", T);
    let display = p.seen.iter().find_map(|l| l.split("DISPLAY=").nth(1)).expect("入れ子の X の DISPLAY が log に無い");
    let display = display.trim().to_owned();
    let vptr = std::env::var("ES_VPTR").expect("ES_VPTR (scripts/test_wayland.sh が渡す)");
    let client = Path::new(&vptr).with_file_name("es_test_client");
    let mut knob = Proc::spawn(
        Command::new(client).env("DISPLAY", display).args(["--child-of", "daw_plugin_host", "--size", "400x300", "--knob"]),
    );
    knob.expect("MAPPED", T);
    // 機器を居させ続ける (最後の 1 台が消えると、カーソルや key focus ごと窓から出てしまう)。`key 0` = キーボードも出す。
    let _devices = Proc::spawn(Command::new(&vptr).args(["key", "0", "sleep", "60000"]));
    std::thread::sleep(Duration::from_millis(500));
    let run = |script: &str| wl_support::vptr(&vptr, &script.split(' ').map(String::from).collect::<Vec<_>>());
    let mut turn = |at: (i32, i32), dx: i32| {
        let step = format!("rel {} 0 sleep 16 ", dx.signum() * 4).repeat((dx.abs() / 4) as usize);
        run(&format!("abs {} {} sleep 300 down 272 sleep 200 {step}sleep 200 up 272 sleep 300", at.0, at.1));
        let pressed = knob.expect("BUTTON", T);
        let line = knob.expect("TURN", T);
        let got: Vec<i32> = line.split(' ').skip(1).map(|v| v.parse().unwrap()).collect();
        assert!((got[0] - dx).abs() <= 4 && got[1] == 0, "{dx} 動かしたのに {got:?} 回った");
        // 固定を外すと、カーソルは押した所に戻っている。
        run("down 272 up 272 sleep 300");
        assert_eq!(knob.expect("BUTTON", T), pressed, "固定を外した後のカーソルが、押した所に無い");
        const F4: i32 = 62;
        run(&format!("key {F4} sleep 200"));
        assert!(knob.expect("KEY", T).ends_with(&format!(" {}", F4 + 8)));
    };
    turn((560, 250), 200);
    turn((560, 250), -120);
    // 画面を右下へ動かす。
    wl_support::drag(&vptr, (560, 86), (660, 186));
    screenshot("editor_moved");
    turn((700, 380), 80);
    // キーを受けている間だけ、タイトルバーに色が付く。
    let bar = (800, 182, 40, 6);
    let lit = grab(bar);
    screenshot("editor_focused");
    run("abs 1200 900 click 272 sleep 400");
    screenshot("editor_unfocused");
    let plain = grab(bar);
    let blue = |c: &[[u8; 3]]| c.iter().all(|[r, _, b]| b.saturating_sub(*r) > 60);
    assert!(blue(&lit) && !blue(&plain), "focus の有る無しが見分けられない: {:?} / {:?}", lit[0], plain[0]);
    // 本体の側で点けた NumLock が、エディタへ移っても効く (テンキーの 1 が数字になる)。Mod2 = 16。
    run("abs 1200 900 click 272 sleep 200 key 69 sleep 200 abs 700 380 sleep 200 click 272 sleep 200 key 79 sleep 300");
    let key = knob.expect("KEY", T);
    assert!(key.ends_with(" 16 87"), "NumLock がエディタに伝わらない: {key}");
    // Ctrl+W は、本体のタブでなくエディタを閉じる。
    let middle = (500, 200, 300, 200);
    let shown = grab(middle);
    run("keydown 29 key 17 keyup 29 sleep 700");
    assert!(changed(&shown, &grab(middle)) > shown.len() / 2, "Ctrl+W でエディタが閉じない");
    assert!(p.child.try_wait().unwrap().is_none(), "Ctrl+W で本体が終わった");
}
