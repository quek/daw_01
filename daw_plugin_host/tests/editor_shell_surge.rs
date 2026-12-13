//! JUCE の 2 段メニューが入れ子の compositor で正しい位置に出る (docs/plan_wayland_native.md §6.4 / §15、P1 の最大の
//! 不確定要素)。Surge XT の CLAP (`DAW01_TEST_CLAP_SURGE=<.clap>`) で Menu → Skins の cascade を開き、wl-shell の
//! debug log (stdout) で次を確かめる:
//!
//! - 2 枚目の popup が 1 枚目の左右どちらかに接して (X の座標で) 出る。
//! - compositor が popup をずらさない (configure の位置 = 頼んだ位置)。
//!
//!画面は `CARGO_TARGET_TMPDIR/wayland/surge_menu.png` に残す (目視の sign-off 用)。
//! `make test-wayland` (scripts/test_wayland.sh) からしか回らない。仮想ポインタは `ES_VPTR` (editor_shell の bin)。
#![cfg(target_os = "linux")]

#[path = "../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wl_support::*;

const HOST: &str = env!("CARGO_BIN_EXE_daw_plugin_host");
const EDITOR_APP_ID: &str = "io.github.quek.daw_01.PluginEditor";
const T: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq)]
struct Shown {
    geo: (i64, i64, i64, i64),
    pgeo: (i64, i64, i64, i64),
}

/// `show popup ... geo=Rectangle<..> { x: 1, y: 2, width: 3, height: 4 } parent=.. pgeo=Rectangle<..> { ... }` を読む。
fn parse_shown(line: &str) -> Option<Shown> {
    let rect = |key: &str| -> Option<(i64, i64, i64, i64)> {
        let s = &line[line.find(key)?..];
        let s = &s[s.find('{')? + 1..s.find('}')?];
        let n: Vec<i64> = s.split(',').filter_map(|kv| kv.split(':').nth(1)?.trim().parse().ok()).collect();
        (n.len() == 4).then(|| (n[0], n[1], n[2], n[3]))
    };
    line.contains("show popup").then_some(())?;
    Some(Shown { geo: rect(" geo=")?, pgeo: rect(" pgeo=")? })
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for c in s.chars() {
        match (esc, c) {
            (false, '\u{1b}') => esc = true,
            (true, 'm') => esc = false,
            (true, _) => {}
            (false, c) => out.push(c),
        }
    }
    out
}

#[test]
#[ignore = "make test-wayland"]
fn juce_two_level_menu_is_placed_next_to_its_parent() {
    require_headless();
    let surge = std::env::var("DAW01_TEST_CLAP_SURGE").expect("DAW01_TEST_CLAP_SURGE が無い (scripts/test_wayland.sh が判定する)");
    let vptr_bin = std::env::var("ES_VPTR").expect("ES_VPTR が無い (scripts/test_wayland.sh が渡す)");
    let mut child = Command::new(HOST)
        .env("RUST_LOG", "info,editor_shell=debug")
        .args(["--editor-shell", "nested", "--editor-selftest", &surge, "", "30"])
        // tracing (common::logging) の出力先は stdout。
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let shown: Arc<Mutex<Vec<Shown>>> = Default::default();
    let moved: Arc<Mutex<Vec<String>>> = Default::default();
    let stdout = child.stdout.take().unwrap();
    {
        let (shown, moved) = (shown.clone(), moved.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let line = strip_ansi(&line);
                if let Some(s) = parse_shown(&line) {
                    shown.lock().unwrap().push(s);
                }
                if line.contains("popup moved by compositor") {
                    moved.lock().unwrap().push(line);
                }
            }
        });
    }
    let guard = KillOnDrop(child);
    let editor = || find_views(&sway_tree(), &|n| n["app_id"] == EDITOR_APP_ID).pop();
    wait_for(T, editor).expect("エディタ");
    // tile と Surge の再配置が落ち着いてから矩形を読む。
    std::thread::sleep(Duration::from_secs(2));
    let (vx, vy, vw, vh) = rect(&editor().expect("エディタ"));
    // Surge の右下の "Menu" ボタン。
    let ops = |v: &[(i64, i64)]| -> Vec<String> {
        let mut o = Vec::new();
        for &(x, y) in v {
            o.extend(["abs".into(), x.to_string(), y.to_string(), "sleep".into(), "300".into()]);
        }
        o
    };
    let mut first = ops(&[(vx + vw - 170, vy + vh - 13)]);
    first.extend(["click".into(), "272".into(), "sleep".into(), "800".into()]);
    vptr(&vptr_bin, &first);
    let menu = wait_for(T, || shown.lock().unwrap().first().copied()).unwrap_or_else(|| {
        let shot = screenshot("surge_menu_missing");
        panic!("1 段目のメニューが出ない: view=({vx},{vy},{vw},{vh}) ({})", shot.display())
    });
    // 2 項目目 ("Skins") の上へ。X の座標 → 画面の座標は、toplevel の X の位置との差を view の左上に足す。
    let (mx, my, _, _) = menu.geo;
    let (tx, ty, _, _) = menu.pgeo;
    let item = (vx + (mx - tx) + 70, vy + (my - ty) + 38);
    vptr(&vptr_bin, &ops(&[(item.0 - 20, item.1), item]));
    let sub = wait_for(T, || shown.lock().unwrap().get(1).copied()).expect("2 段目のメニューが出ない");
    std::thread::sleep(Duration::from_millis(500));
    let shot = screenshot("surge_menu");
    let (sx, sy, sw, sh) = sub.geo;
    let (mx, my, mw, mh) = menu.geo;
    let touches = sx + sw == mx || mx + mw == sx;
    let overlaps_v = sy < my + mh && my < sy + sh;
    assert!(touches && overlaps_v, "2 段目が 1 段目に接していない: menu={menu:?} sub={sub:?} ({})", shot.display());
    let moved = moved.lock().unwrap().clone();
    assert!(moved.is_empty(), "compositor が popup をずらした (X の位置と画面がずれる): {moved:?}");
    drop(guard);
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
