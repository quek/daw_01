//! プラグインのエディタを本体の中に出す (`docs/plan_daw_screen_mv.md` §5.5) を、私設の sway headless の中で実物の
//! プラグイン (x42 の fil4) で確かめる (`make test-wayland`)。操作は `tests/scripts/editor_in_main.js`、絵の検査はここ。

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::wl_support::{self, Proc, find_views, grab, screenshot, sway_tree};

const T: Duration = Duration::from_secs(40);

/// 仮想のポインタとキーボードを動かす bin。
fn es_vptr() -> String {
    std::env::var("ES_VPTR").expect("ES_VPTR (scripts/test_wayland.sh が渡す)")
}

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
    let vptr = es_vptr();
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

/// `plugin` のエディタを出し入れする DAW。最初に本体の中へ出した所で `operate` ms 待つ。`extra` = 残りの引数。
fn start(plugin: &serde_json::Value, operate: u32, log: &str, extra: &[&str]) -> Proc {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/editor_in_main.js");
    Proc::spawn(
        Command::new(env!("CARGO_BIN_EXE_daw_gui"))
            .arg("--script")
            .arg(script)
            .args(["--gui", "--mute", "--arg", "hold=700", "--arg"])
            .arg(format!("operate={operate}"))
            .arg("--arg")
            .arg(format!("plugins=[{plugin}]"))
            .args(extra)
            .env("RUST_LOG", log)
            .env_remove("DISPLAY"),
    )
}

/// 本体の中へ出ているエディタの絵の代わりになる、試験用の X client (カーソルを `XWarpPointer` で戻し続けるつまみ)。
/// 受けたボタンとキーを知らせる。
fn cover_with_knob(p: &Proc, vptr: &str) -> Proc {
    let display = p.seen.iter().find_map(|l| l.split("DISPLAY=").nth(1)).expect("入れ子の X の DISPLAY が log に無い");
    let client = Path::new(vptr).with_file_name("es_test_client");
    let mut knob = Proc::spawn(
        Command::new(client).env("DISPLAY", display.trim()).args(["--child-of", "daw_plugin_host", "--size", "400x300", "--knob"]),
    );
    knob.expect("MAPPED", T);
    knob
}

/// `es_vptr` の手順を空白区切りで流す。
fn run(vptr: &str, script: &str) {
    wl_support::vptr(vptr, &script.split(' ').map(String::from).collect::<Vec<_>>());
}

/// ポインタとキーボードを居させ続ける (最後の 1 台が消えると、カーソルや key focus ごと窓から出てしまう)。`key 0` = キー
/// ボードも出す。
fn keep_devices(vptr: &str) -> Proc {
    Proc::spawn(Command::new(vptr).args(["key", "0", "sleep", "60000"]))
}

/// `bar` (タイトルバーの、題名と ✕ の間) に、focus の色が付いているか。
fn lit(bar: (i64, i64, i64, i64)) -> bool {
    grab(bar).iter().all(|[r, _, b]| b.saturating_sub(*r) > 60)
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
    let mut p = start(&plugin, 7000, "info,daw_gui::editor_link=debug", &[]);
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
/// タイトルバーで動かした後も同じ。
#[test]
#[ignore = "make test-wayland"]
fn an_endless_drag_and_keys_reach_an_editor_in_the_main_window() {
    wl_support::write_empty_plugin_db();
    let mut p = start(&fil4(), 30000, "info", &[]);
    p.expect("STEP main1", T);
    let vptr = es_vptr();
    let mut knob = cover_with_knob(&p, &vptr);
    let _devices = keep_devices(&vptr);
    std::thread::sleep(Duration::from_millis(500));
    let run = |script: &str| run(&vptr, script);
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
        const F6: i32 = 64;
        run(&format!("key {F6} sleep 200"));
        assert!(knob.expect("KEY", T).ends_with(&format!(" {}", F6 + 8)));
    };
    turn((560, 250), 200);
    turn((560, 250), -120);
    // 画面を右下へ動かす。
    wl_support::drag(&vptr, (560, 86), (660, 186));
    screenshot("editor_moved");
    turn((700, 380), 80);
    // キーを受けている間だけ、タイトルバーに色が付く。
    let bar = (800, 182, 40, 6);
    screenshot("editor_focused");
    assert!(lit(bar));
    run("abs 1200 900 click 272 sleep 400");
    screenshot("editor_unfocused");
    assert!(!lit(bar));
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

/// エディタと内蔵シンセ FM4 の画面を並べる: 色が付くのは、開いたばかりか最後に押した 1 枚だけで、キーがエディタへ届くのも
/// エディタに色が付いている間だけ。Ctrl+W は色の付いた画面を、Ctrl+Shift+W は両方を閉じる。
#[test]
#[ignore = "make test-wayland"]
fn one_of_the_windows_in_the_main_window_has_the_focus() {
    // 本体で何も起きないキー (F4 はブラウザの開閉)。
    const F6: i32 = 64;
    const F5: i32 = 63;
    wl_support::write_empty_plugin_db();
    let mut p = start(&fil4(), 40000, "info", &["--arg", "fm4=1"]);
    p.expect("STEP main1", T);
    let vptr = es_vptr();
    let _devices = keep_devices(&vptr);
    let run = |script: &str| run(&vptr, script);
    let click = |x: i32, y: i32| run(&format!("abs {x} {y} sleep 300 down 272 sleep 100 up 272"));
    // エディタの帯と、FM4 の帯の、互いに重ならない所。
    let editor_bar = (1000, 80, 40, 6);
    let only = |step: &str, fm4_bar: (i64, i64, i64, i64), want: (bool, bool)| {
        let now = || (lit(editor_bar), lit(fm4_bar));
        let ok = wl_support::wait_for(T, || (now() == want).then_some(()));
        screenshot(&format!("focus_{step}"));
        assert!(ok.is_some(), "{step}: (エディタ, FM4) の色が {:?}", now());
    };
    let (opened, moved) = ((1180, 104, 40, 6), (1180, 394, 40, 6));
    only("editor_opened", opened, (true, false));
    let mut knob = cover_with_knob(&p, &vptr);

    // ミキサーの名前でトラックを選び、Rack の [GUI] から FM4 を開く。
    click(372, 557);
    only("background", opened, (false, false));
    let gui_button = (224, 512);
    click(gui_button.0, gui_button.1);
    only("fm4_opened", opened, (false, true));
    wl_support::drag(&vptr, (900, 110), (900, 400));
    only("fm4_moved", moved, (false, true));
    run(&format!("key {F6}"));
    click(560, 250);
    only("editor_pressed", moved, (true, false));
    run(&format!("key {F5}"));
    let key = knob.expect("KEY", T);
    assert!(key.ends_with(&format!(" {}", F5 + 8)), "FM4 に focus がある間のキーが、エディタへ届いた: {key}");

    // FM4 だけが閉じて、エディタは使い続けられる。
    click(1180, 600);
    only("fm4_pressed", moved, (false, true));
    run("keydown 29 key 17 keyup 29");
    only("ctrl_w", moved, (false, false));
    click(560, 250);
    only("editor_again", moved, (true, false));
    run(&format!("key {F6}"));
    assert!(knob.expect("KEY", T).ends_with(&format!(" {}", F6 + 8)));

    // 色の付いていないエディタも含めて、全部閉じる。
    click(gui_button.0, gui_button.1);
    only("fm4_reopened", moved, (false, true));
    let middle = (500, 200, 300, 150);
    let shown = grab(middle);
    run("keydown 29 keydown 42 key 17 keyup 42 keyup 29");
    let gone = || (changed(&shown, &grab(middle)) > shown.len() / 2).then_some(());
    assert!(wl_support::wait_for(T, gone).is_some(), "Ctrl+Shift+W でエディタが閉じない");
    only("ctrl_shift_w", moved, (false, false));
    assert!(p.child.try_wait().unwrap().is_none());
}

/// アレンジのクリップや Mixer のセルを本体の中のエディタへ落とすと、素材のファイルがプラグインに渡り、クリップは動かない。エディタの外へ
/// 落とすと、ふだんどおり動く。他のアプリからのファイルも、落とした先がエディタならプラグインに渡る。
#[test]
#[ignore = "make test-wayland"]
fn files_dropped_on_an_editor_in_the_main_window_reach_the_plugin() {
    wl_support::write_empty_plugin_db();
    let vptr = es_vptr();
    // winit の `start_drag` は keyboard focus のある seat を使う。
    let _devices = keep_devices(&vptr);
    let wav = std::path::PathBuf::from(std::env::var_os("WL_HEADLESS_DIR").unwrap()).join("onto editor.wav");
    crate::wayland_dnd::write_wav(&wav);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/clip_onto_editor.js");
    let mut p = Proc::spawn(
        Command::new(env!("CARGO_BIN_EXE_daw_gui"))
            .arg("--script")
            .arg(script)
            .args(["--gui", "--mute", "--arg"])
            .arg(format!("plugin={}", fil4()))
            .arg("--arg")
            .arg(format!("wav={}", wav.display()))
            .env("RUST_LOG", "info")
            .env_remove("DISPLAY"),
    );
    p.expect("CLIP_MOVED=0", T);
    let display = p.seen.iter().find_map(|l| l.split("DISPLAY=").nth(1)).expect("入れ子の X の DISPLAY が log に無い").trim().to_owned();
    // エディタの右下の角を内へ引いて、クリップ (x 868..940 / y 260..) と、帯を押して開く Mixer の格子の 1 つ目のセル
    // (x 361..439 / y 297..315) を見える所に出す。エディタの下端は、そのセルに少しだけ掛かる。
    wl_support::drag(&vptr, (1146, 542), (846, 303));
    run(&vptr, "abs 400 486 sleep 200 click 272 sleep 800");
    // プラグインの画面の役。
    let mut plugin = Proc::spawn(
        Command::new(Path::new(&vptr).with_file_name("es_test_client"))
            .env("DISPLAY", display)
            .args(["--child-of", "daw_plugin_host", "--size", "400x300", "--xdnd-target"]),
    );
    plugin.expect("MAPPED", T);
    std::thread::sleep(Duration::from_millis(500));
    screenshot("clip_onto_editor");
    let uri = format!("DROP file://{}", wav.display().to_string().replace(' ', "%20"));
    let (clip, editor) = ((890, 270), (560, 250));
    // 2 つ目は、Mixer のセル。
    for from in [clip, (410, 306)] {
        wl_support::drag(&vptr, from, editor);
        plugin.expect("XDND_ENTER text/uri-list", T);
        plugin.expect("XDND_POSITION", T);
        assert_eq!(plugin.expect("DROP", T), uri);
    }
    // セルを押した手ぶれで、エディタの縁に入っただけなら渡さない。
    run(&vptr, "abs 410 301 sleep 200 down 272 sleep 100 abs 410 299 sleep 400 up 272 sleep 300");
    // エディタへ落とした間に動いていれば、先に別の値が出ている。
    std::thread::sleep(Duration::from_millis(400));
    wl_support::drag(&vptr, clip, (clip.0 + 48, clip.1));
    p.expect("CLIP_MOVED=2", T);
    let moves = p.seen.iter().filter(|l| l.starts_with("CLIP_MOVED=")).count();
    assert_eq!(moves, 2, "エディタへ落としたクリップが動いた: {:?}", p.seen);
    let drops = p.seen.iter().filter(|l| l.contains("files dropped on an editor")).count();
    assert_eq!(drops, 2, "手ぶれでエディタに渡った: {:?}", p.seen);

    let (_source, grab) = wl_support::dragon_source(&wav, 20, 560);
    wl_support::drag(&vptr, grab, editor);
    assert_eq!(plugin.expect("DROP", T), uri);
}
