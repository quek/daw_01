//! プラグインのエディタが映る画面の書き出し (`docs/plan_daw_screen_mv.md` §5.6) を、私設の sway headless の中で実物の
//! プラグイン (x42 の fil4) で確かめる (`make test-wayland`)。操作は `tests/scripts/screen_export_editor.js`。
#![cfg(target_os = "linux")]

#[path = "../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;
mod screen_export_support;

use std::path::Path;

use screen_export_support::{changed, run_script};

const FPS: usize = 30;

/// mp4 の全コマの真ん中 (エディタの絵が出る所)。
fn frames(path: &Path) -> Vec<Vec<u8>> {
    screen_export_support::frames(path, "scale=640:360:flags=area,crop=200:120:220:80", 200 * 120)
}

/// 2 秒の所で跳ぶ param に、映っている絵が付いてくる最初のコマ (`jump` の 1/3 秒前と 1/3 秒後の絵のどちらに近いか)。
fn turns_at(frames: &[Vec<u8>], jump: usize) -> usize {
    let (before, after) = (&frames[jump - FPS / 3], &frames[jump + FPS / 3]);
    assert!(changed(before, after) > 100, "値が跳んでも絵が変わらない: {}", changed(before, after));
    (jump - FPS / 3..jump + FPS / 3).find(|&n| changed(&frames[n], after) < changed(&frames[n], before)).unwrap()
}

#[test]
#[ignore = "make test-wayland"]
fn an_editor_moves_with_the_sound_in_the_exported_screen() {
    wl_support::write_empty_plugin_db();
    // DAW01_KEEP_OUT を渡すと、書き出した mp4 を残して目で見られる。別のプラグインで試すとき:
    // DAW01_EDITOR_PLUGIN='{"format":"Clap","path":…,"id":…}' と DAW01_EDITOR_PARAM='<param の名前>'。
    let tmp = tempfile::tempdir().unwrap();
    let out = std::env::var_os("DAW01_KEEP_OUT").map_or_else(|| tmp.path().to_path_buf(), Into::into);
    let plugin = std::env::var("DAW01_EDITOR_PLUGIN").unwrap_or_else(|_| {
        let bundle = std::env::var("DAW01_TEST_LV2_X42").expect("DAW01_TEST_LV2_X42 (dev shell)") + "/fil4.lv2";
        serde_json::json!({ "format": "Lv2", "path": bundle, "id": "http://gareus.org/oss/lv2/fil4#stereo" }).to_string()
    });
    let temp = tempfile::tempdir().unwrap();
    let param = std::env::var("DAW01_EDITOR_PARAM").unwrap_or_else(|_| "Gain 2".into());
    let args = [format!("out={}", out.display()), format!("plugin={plugin}"), format!("param={param}")];
    let log = run_script("screen_export_editor.js", &args, temp.path());
    let _ = std::fs::write(out.join("log.txt"), &log);

    // 0〜3 秒はエディタが映るショット、3 秒からは映らないショット。
    let all = frames(&out.join("shots.mp4"));
    assert_eq!(all.len(), 4 * FPS);
    let bare = &all[3 * FPS + 5];
    for n in [0, FPS, 3 * FPS - 1] {
        let differs = changed(&all[n], bare);
        assert!(differs > bare.len() / 3, "コマ {n} にエディタが映っていない: {differs}");
    }
    assert!(changed(&all[3 * FPS], bare) < 200, "カットの後もエディタが残っている");
    let tail = frames(&out.join("tail.mp4"));
    for (name, frames, jump) in [("shots", &all, 2 * FPS), ("tail", &tail, FPS / 2)] {
        let late = turns_at(frames, jump) as i64 - jump as i64;
        eprintln!("{name}: 絵は音から {late} コマ");
        assert!((-1..=3).contains(&late), "{name}: 絵が音から {late} コマずれている");
    }
    let left: Vec<_> = std::fs::read_dir(temp.path()).unwrap().flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("daw01_editors_")).collect();
    assert!(left.is_empty(), "一時フォルダが残っている: {left:?}");
}
