//! カメラのショットに従う画面ごとの書き出し (`docs/plan_daw_screen_mv.md` §5.8 P9) を、私設の sway headless の中で
//! 実際に mp4 まで書いて確かめる (`make test-wayland`)。操作は `tests/scripts/screen_export_camera.js`、絵の検査はここ。
#![cfg(target_os = "linux")]

#[path = "../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;

use std::path::Path;
use std::process::Command;

const W: usize = 480;
const H: usize = 270;
const FPS: f64 = 20.0;
const BEATS_PER_SEC: f64 = 2.0;

/// mp4 の全コマを `W`x`H` の gray で読む。
fn frames(path: &Path) -> Vec<Vec<u8>> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vf", &format!("scale={W}:{H}:flags=area"), "-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .expect("ffmpeg (dev shell)");
    assert!(out.status.success(), "{}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
    out.stdout.as_chunks::<{ W * H }>().0.iter().map(|f| f.to_vec()).collect()
}

/// 明るさが 24/255 より大きく違う画素の割合 (圧縮の揺らぎは数えない)。
fn changed(a: &[u8], b: &[u8]) -> f64 {
    let n = a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 24).count();
    n as f64 / a.len() as f64
}

fn at(beat: f64) -> usize {
    (beat / BEATS_PER_SEC * FPS).round() as usize
}

#[test]
#[ignore = "make test-wayland"]
fn shots_drive_the_exported_screen() {
    wl_support::write_empty_plugin_db();
    // DAW01_KEEP_OUT を渡すと、書き出した mp4 を残して目で見られる。
    let tmp = tempfile::tempdir().unwrap();
    let out = std::env::var_os("DAW01_KEEP_OUT").map_or_else(|| tmp.path().to_path_buf(), Into::into);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/screen_export_camera.js");
    let run = Command::new(env!("CARGO_BIN_EXE_daw_gui"))
        .arg("--script")
        .arg(&script)
        .args(["--gui", "--mute", "--arg"])
        .arg(format!("out={}", out.display()))
        .env("RUST_LOG", "info")
        .env_remove("DISPLAY")
        .output()
        .expect("spawn daw_gui");
    let log = format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    assert!(run.status.success(), "script failed: {:?}\n{log}", run.status);
    assert!(!log.contains("画面の寸法が落ち着かない"), "捨てフレームの上限に達した\n{log}");

    let full = frames(&out.join("full.mp4"));
    assert_eq!(full.len(), at(16.0));
    // カットは 4 拍ちょうどの 1 コマで終わる。前後のコマには途中の配置が映らない。
    let cut = at(4.0);
    let step: Vec<f64> = full.windows(2).map(|w| changed(&w[0], &w[1])).collect();
    assert!(step[cut - 1] > 0.10, "4 拍で画面が切り替わる: {}", step[cut - 1]);
    for (i, d) in step.iter().enumerate().take(at(7.0)) {
        assert!(i == cut - 1 || *d < 0.03, "コマ {i} → {} で画面が動いた: {d}", i + 1);
    }
    // ページのショットは時刻だけで決まる: 途中から書き出しても同じ絵。
    let tail = frames(&out.join("tail.mp4"));
    for beat in [10.0, 11.0, 12.5, 14.0, 15.5] {
        let d = changed(&full[at(beat)], &tail[at(beat - 10.0)]);
        assert!(d < 0.03, "{beat} 拍の絵が書き出しの始点で変わる: {d}");
    }
    assert_eq!(frames(&out.join("big.mp4")).len(), at(8.0));

    // 保存されるのは手元の画面で、ショットは曲に入る。
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("song.daw")).unwrap()).unwrap();
    assert_eq!(saved["song"]["camera"]["shots"].as_array().map(Vec::len), Some(2));
    assert_eq!(saved["view"]["arrange_zoom_x"], 33.0);
    assert_eq!(saved["view"]["panels"]["mixer_open"], true);
}

/// カメラ ON の間、窓の画面がショットに従う (手で動かすと外れ、シーク / 再生で戻り、OFF で元の画面へ戻る)。
/// 判定は script の中。
#[test]
#[ignore = "make test-wayland"]
fn the_camera_follows_the_shots_in_the_window() {
    wl_support::write_empty_plugin_db();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/camera_live.js");
    let run = Command::new(env!("CARGO_BIN_EXE_daw_gui"))
        .arg("--script")
        .arg(&script)
        .args(["--gui", "--mute"])
        .env("RUST_LOG", "info")
        .env_remove("DISPLAY")
        .output()
        .expect("spawn daw_gui");
    let log = format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    assert!(run.status.success(), "script failed: {:?}\n{log}", run.status);
}
