//! カメラのショットに従う画面ごとの書き出し (`docs/plan_daw_screen_mv.md` §5.8 P9) を、私設の sway headless の中で
//! 実際に mp4 まで書いて確かめる (`make test-wayland`)。操作は `tests/scripts/screen_export_camera.js`、絵の検査はここ。

use std::path::Path;

use crate::wl_support;

use crate::screen_export_support::{self, drawn, run_script};

const W: usize = 480;
const H: usize = 270;
const FPS: f64 = 20.0;
const BEATS_PER_SEC: f64 = 2.0;

fn frames(path: &Path) -> Vec<Vec<u8>> {
    screen_export_support::frames(path, &format!("scale={W}:{H}:flags=area"), W * H)
}

/// 違う画素の割合。
fn changed(a: &[u8], b: &[u8]) -> f64 {
    screen_export_support::changed(a, b) as f64 / a.len() as f64
}

fn at(beat: f64) -> usize {
    (beat / BEATS_PER_SEC * FPS).round() as usize
}

#[test]
#[ignore = "make test-wayland"]
fn shots_drive_the_exported_screen() {
    wl_support::write_empty_plugin_db();
    let tmp = tempfile::tempdir().unwrap();
    let out = screen_export_support::out_dir(tmp.path());
    let log = run_script("screen_export_camera.js", &[format!("out={}", out.display())], tmp.path());
    assert!(!log.contains("画面の寸法が落ち着かない"), "捨てフレームの上限に達した\n{log}");

    let full = drawn(frames(&out.join("full.mp4")), at(16.0), FPS as usize);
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
    drawn(frames(&out.join("big.mp4")), at(8.0), FPS as usize);

    let (window, small) = (frames(&out.join("window.mp4")), frames(&out.join("small.mp4")));
    let d = changed(&window[0], &small[0]);
    assert!(d < 0.05, "窓より小さく書き出すと配置が変わる: {d}");

    // 保存されるのは手元の画面で、ショットは曲に入る。
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("song.daw")).unwrap()).unwrap();
    assert_eq!(saved["song"]["camera"]["shots"].as_array().map(Vec::len), Some(2));
    assert_eq!(saved["view"]["arrange_zoom_x"], 33.0);
    assert_eq!(saved["view"]["panels"]["mixer_open"], true);
}

/// 0〜1 秒と 2〜3 秒だけ鳴る 4 秒の WAV (低音と中音)。
fn write_bursts(path: &Path) {
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut wav = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..192_000_i32 {
        let t = f64::from(i) / 48_000.0;
        let tone = |hz: f64| (std::f64::consts::TAU * hz * t).sin();
        let v = if t as i64 % 2 == 0 { 0.45 * tone(110.0) + 0.45 * tone(1300.0) } else { 0.0 };
        wav.write_sample((v * 32_000.0) as i16).unwrap();
    }
    wav.finalize().unwrap();
}

#[test]
#[ignore = "make test-wayland"]
fn meters_move_with_the_exported_sound() {
    wl_support::write_empty_plugin_db();
    let tmp = tempfile::tempdir().unwrap();
    let out = screen_export_support::out_dir(tmp.path());
    let wav = out.join("bursts.wav");
    write_bursts(&wav);
    let args = [format!("out={}", out.display()), format!("wav={}", wav.display())];
    run_script("screen_export_live.js", &args, tmp.path());

    assert!(std::fs::read(out.join("a.mp4")).unwrap() == std::fs::read(out.join("b.mp4")).unwrap(), "2 回とも同じ動画");
    // 右パネルのスペクトラム / Mixer のメーターの棒 1 本 / ラックの EQ のスペクトラム (1600x900 の絵の中の位置)。
    let part = |x: usize, y: usize, w: usize, h: usize| {
        screen_export_support::frames(&out.join("a.mp4"), &format!("crop={w}:{h}:{x}:{y}"), w * h)
    };
    let bar = drawn(part(406, 784, 4, 80), 120, 30);
    let height = |secs: f64| bar[(secs * 30.0) as usize].iter().filter(|v| **v > 150).count() / 4;
    assert!(height(0.7) > 70 && height(2.7) > 70, "鳴っている: {} {}", height(0.7), height(2.7));
    assert!(height(1.3) < height(1.1) && height(1.9) < height(1.3), "鳴り終わると時間で下がる");
    // 0.9 秒で約 -23 dB (表示値と widget の 2 段の弾道)。目盛りの 6 割ほど。
    assert!((40..55).contains(&height(1.9)), "{}", height(1.9));
    for (name, view) in [("master", part(1312, 488, 280, 110)), ("eq", part(20, 577, 322, 70))] {
        let moved = screen_export_support::changed(&view[21], &view[57]);
        assert!(moved > 500, "{name} のスペクトラムが音に従う: {moved}");
    }
}

/// 内蔵シンセ FM4 の図 (エンベロープの上の今の位置と、鳴っている波形) が、書き出した音に合わせて動く。
#[test]
#[ignore = "make test-wayland"]
fn fm4_moves_with_the_exported_sound() {
    wl_support::write_empty_plugin_db();
    let tmp = tempfile::tempdir().unwrap();
    let out = screen_export_support::out_dir(tmp.path());
    run_script("screen_export_fm4.js", &[format!("out={}", out.display())], tmp.path());

    // ラックの FM4 のエンベロープの図 (1600x1100 の絵の中の位置)。鍵盤を押しているのは 0.5〜1 秒。
    let view = screen_export_support::frames(&out.join("fm4.mp4"), "crop=322:86:20:824", 322 * 86);
    let view = drawn(view, 90, 30);
    let moved = |from: f64, to: f64| {
        screen_export_support::changed(&view[(from * 30.0) as usize], &view[(to * 30.0) as usize])
    };
    assert!(moved(0.0, 0.4) < 50, "鳴る前は動かない: {}", moved(0.0, 0.4));
    assert!(moved(0.4, 0.6) > 1000, "鳴り始めると動く: {}", moved(0.4, 0.6));
    assert!(moved(0.6, 0.9) > 1000, "鳴っている間も動く: {}", moved(0.6, 0.9));
    assert!(moved(0.4, 2.0) < 50, "鳴り終わると元に戻る: {}", moved(0.4, 2.0));
}

/// カメラ ON の間、窓の画面がショットに従う (手で動かすと外れ、シーク / 再生で戻り、OFF で元の画面へ戻る)。
/// 判定は script の中。
#[test]
#[ignore = "make test-wayland"]
fn the_camera_follows_the_shots_in_the_window() {
    wl_support::write_empty_plugin_db();
    let tmp = tempfile::tempdir().unwrap();
    run_script("camera_live.js", &[], tmp.path());
}
