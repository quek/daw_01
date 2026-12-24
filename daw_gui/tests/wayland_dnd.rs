//! daw_gui を winit の Wayland backend で起こし、外のアプリ (dragon-drop、GTK3) からのファイルの
//! ドラッグ&ドロップが **本体の窓に届き、取り込まれる**ことを確かめる (docs/plan_wayland_native.md P3)。
//!
//! 私設の sway headless の中で回す (`make test-wayland` → `scripts/test_wayland.sh`)。daw_gui 本体を
//! 起動する検査なので `#[ignore]` (素の `cargo test` / `make test` では回らない)。窓の外で操作するのは
//! 仮想ポインタ (`es_vptr`、editor_shell の bin) だけで、本体の中の経路は一切触らない。
#![cfg(target_os = "linux")]

#[path = "../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;

use std::process::{Child, Command};
use std::time::Duration;

use wl_support::{Proc, drag, dragon_source, dragon_target, find_views, rect, screenshot, sway_tree, wait_for};

const T: Duration = Duration::from_secs(60);

/// 起こした daw_gui。drop で止める (SIGTERM → 終了シーケンス。終わらなければ kill)。
struct Gui {
    child: Child,
    log: std::path::PathBuf,
}

impl Gui {
    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for Gui {
    fn drop(&mut self) {
        // SAFETY: 自分が起こした子の pid への SIGTERM。
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let exited = wait_for(Duration::from_secs(20), || self.child.try_wait().ok().flatten());
        if exited.is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn spawn_gui() -> Gui {
    spawn_gui_with(&["--background".to_owned()])
}

fn spawn_gui_with(args: &[String]) -> Gui {
    // 私設の data dir (wl_headless.sh が XDG_DATA_HOME を隔離する)。plugin DB を空で置き、起動時の
    // 全プラグインの scan (十数秒) を避ける。builtin は読み込み時に足される。
    let data = std::path::PathBuf::from(std::env::var_os("XDG_DATA_HOME").expect("XDG_DATA_HOME (wl_headless.sh)"))
        .join("daw_01");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("plugin_database.json"), r#"{"entries":[]}"#).unwrap();

    let log = std::path::PathBuf::from(std::env::var_os("WL_HEADLESS_DIR").unwrap()).join("daw_gui.log");
    let out = std::fs::File::create(&log).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_daw_gui"))
        .args(args)
        .env("RUST_LOG", "info")
        .env_remove("DISPLAY")
        .stdout(out.try_clone().unwrap())
        .stderr(out)
        .spawn()
        .expect("daw_gui を起動");
    Gui { child, log }
}

/// 外のアプリから本体の窓の上へファイルをドラッグして落とすと、本体が drop を受けて取り込む。
#[test]
#[ignore = "make test-wayland"]
fn file_dropped_from_another_app_is_imported() {
    wl_support::require_headless();
    let vptr_bin = std::env::var("ES_VPTR").expect("ES_VPTR (scripts/test_wayland.sh)");

    // 落とすファイル (1 秒の無音ではない小さな WAV)。名前に空白を入れて URI の百分率符号化も通す。
    let dir = std::path::PathBuf::from(std::env::var_os("WL_HEADLESS_DIR").unwrap());
    let file = dir.join("dnd test.wav");
    write_wav(&file);

    let gui = spawn_gui();
    // 本体の窓 (title は "*Untitled" 等。app_id は未設定) が出るまで待つ。
    let main_view = wait_for(T, || {
        find_views(&sway_tree(), &|n| n["name"].as_str().is_some_and(|s| s.contains("Untitled"))).pop()
    })
    .unwrap_or_else(|| panic!("daw_gui の窓が出ない。log:\n{}", gui.log()));
    let (mx, my, mw, mh) = rect(&main_view);
    assert!(mw > 600 && mh > 400, "本体の窓が小さすぎる: {mw}x{mh}");
    // 起動直後の初期化 (最初の描画と子プロセスの接続) が落ち着くのを待つ。
    std::thread::sleep(Duration::from_secs(3));

    // ドラッグ元 (dragon-drop) を本体の上に浮かせ、アレンジの空きの上 (本体の右寄りの中段) へ運んで離す。
    let (src, grab) = dragon_source(&file, 20, 20);
    drag(&vptr_bin, grab, (mx + mw * 7 / 10, my + mh * 4 / 10));

    let dropped = wait_for(Duration::from_secs(15), || {
        let log = gui.log();
        log.lines().find(|l| l.contains("file dropped") && l.contains("dnd test.wav")).map(str::to_owned)
    });
    let shot = screenshot("daw_gui_dnd");
    assert!(dropped.is_some(), "drop が本体に届かない (画面: {})。log:\n{}", shot.display(), gui.log());
    drop(src);
}

/// アレンジのクリップのドラッグ (r.md #141)。本体の窓に**重なった**別の窓 (プラグインのエディタと同じ位置関係) へ落とすと
/// 素材ファイルが渡ってクリップは動かず、本体の窓の中で離すとふだんどおり移動する。
#[test]
#[ignore = "make test-wayland"]
fn clip_drag_hands_the_file_to_a_window_over_the_arrangement() {
    wl_support::require_headless();
    let vptr_bin = std::env::var("ES_VPTR").expect("ES_VPTR (scripts/test_wayland.sh)");
    // 私設の sway には keyboard が無い。winit の `start_drag` は keyboard focus のある seat を使うので、仮想の keyboard を張る。
    let _keyboard = Proc::spawn(Command::new("wtype").args(["-s", "60000", "-m", "shift"]));
    let dir = std::path::PathBuf::from(std::env::var_os("WL_HEADLESS_DIR").unwrap());
    let file = dir.join("clip.wav");
    write_wav(&file);
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/scripts/clip_os_drag.js");
    let gui = spawn_gui_with(
        &["--script", script, "--arg", &format!("wav={}", file.display()), "--gui", "--mute"].map(str::to_owned),
    );
    let clip_at = |want: &str| {
        wait_for(T, || gui.log().lines().rfind(|l| l.contains("CLIP_AT=")).filter(|l| l.ends_with(want)).map(drop))
            .unwrap_or_else(|| {
                panic!("{want} にならない (画面: {})。log:\n{}", screenshot("clip_os_drag").display(), gui.log())
            });
    };
    clip_at("CLIP_AT=0");
    std::thread::sleep(Duration::from_secs(2)); // 最初の描画。

    let (mut target, over) = dragon_target(60, 400);

    // 1280x720 の画面で、クリップは x 820..916 (1 拍 = 24px) / y 240..324。移動は上端の名前の所をつかむ (下は範囲選択)。
    let clip = (868, 250);
    drag(&vptr_bin, clip, over);
    assert_eq!(target.expect("/", Duration::from_secs(10)), file.display().to_string());
    clip_at("CLIP_AT=0");

    let later = (clip.0 + 48, clip.1);
    drag(&vptr_bin, clip, later);
    clip_at("CLIP_AT=2");

    drag(&vptr_bin, later, over);
    assert_eq!(target.expect("/", Duration::from_secs(10)), file.display().to_string());
    std::thread::sleep(Duration::from_millis(500));
    clip_at("CLIP_AT=2");
}

/// 2 つ目の起動は token を本体へ運んで即終わり、本体は `xdg_activation_v1` で受ける (docs §7.4)。
/// sway は知らない token を黙って無視するので、前面に出たことまでは確かめない。確かめるのは「経路が通り、失敗が出ない」こと。
#[test]
#[ignore = "make test-wayland"]
fn second_launch_hands_its_activation_token_to_the_first() {
    wl_support::require_headless();
    let gui = spawn_gui();
    wait_for(T, || {
        find_views(&sway_tree(), &|n| n["name"].as_str().is_some_and(|s| s.contains("Untitled"))).pop()
    })
    .unwrap_or_else(|| panic!("daw_gui の窓が出ない。log:\n{}", gui.log()));
    std::thread::sleep(Duration::from_secs(3));

    let second = Command::new(env!("CARGO_BIN_EXE_daw_gui"))
        .arg("--background")
        .env("XDG_ACTIVATION_TOKEN", "daw01-test-token")
        .env_remove("DISPLAY")
        .output()
        .expect("2 つ目の daw_gui");
    assert!(second.status.success(), "2 つ目は成功で終わる");

    let raised = wait_for(Duration::from_secs(10), || {
        gui.log().lines().any(|l| l.contains("asked us to come to the front")).then_some(())
    });
    assert!(raised.is_some(), "本体に前面化の要求が届かない。log:\n{}", gui.log());
    std::thread::sleep(Duration::from_secs(1));
    assert!(!gui.log().contains("xdg-activation failed"), "activation が失敗した。log:\n{}", gui.log());
}

/// 小さな 16bit mono の WAV。
fn write_wav(path: &std::path::Path) {
    let samples: Vec<u8> = (0..4800i32).flat_map(|i| (((i % 100) * 100 - 5000) as i16).to_le_bytes()).collect();
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&48000u32.to_le_bytes());
    out.extend_from_slice(&96000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    out.extend_from_slice(&samples);
    std::fs::write(path, out).unwrap();
}
