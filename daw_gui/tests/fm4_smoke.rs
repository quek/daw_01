//! 内蔵 FM シンセを DAW の全経路 (daw_gui → plugin_host → daw_audio → 書き出し) で鳴らす。
//! 発音部そのものの検査は `daw_plugin_host/src/builtin/fm4/tests.rs`。

#[allow(dead_code)]
mod real_vst3_support;

use real_vst3_support as rv;

#[test]
fn fm4_sounds_in_export_and_follows_knob_and_undo() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("out.wav");
    rv::run_script(env!("CARGO_BIN_EXE_daw_gui"), "fm4_smoke.js", &out, &[]);
    let read = |suffix: &str| {
        let mut path = out.clone().into_os_string();
        path.push(suffix);
        rv::read_export(std::path::Path::new(&path))
    };
    let (default, edited, undone) = (read(""), read(".edit.wav"), read(".undo.wav"));
    let peak = rv::peak(&default.0, 0..default.0.len());
    eprintln!("peak {peak:.4}, {} frames", default.0.len());
    assert!((0.03..1.0).contains(&peak), "既定の音の peak {peak}");
    assert!(default.0 == default.1, "左右は同じ音");
    assert!(edited != default, "つまみが音に効いていない");
    assert!(undone == default, "undo しても音が戻らない");
    let preset = read(".preset.wav");
    let preset_peak = rv::peak(&preset.0, 0..preset.0.len());
    assert!((0.03..1.0).contains(&preset_peak) && preset != default, "音色が音に効いていない (peak {preset_peak})");
    assert!(read(".back.wav") == default, "音色を undo しても音が戻らない");
}

/// 鳴っている中身が、host から画面へ共有メモリで届く (判定は script の中)。
#[test]
fn the_sounding_voices_reach_the_screen() {
    let dir = tempfile::tempdir().expect("tempdir");
    rv::run_script(env!("CARGO_BIN_EXE_daw_gui"), "fm4_view.js", &dir.path().join("unused.wav"), &[]);
}

/// 発音中にバイパスし、その間に終わったノートは、戻したときに止まる (判定は script の中)。
#[test]
fn a_note_that_ended_while_bypassed_does_not_hang() {
    let dir = tempfile::tempdir().expect("tempdir");
    rv::run_script(env!("CARGO_BIN_EXE_daw_gui"), "bypass_stuck_note.js", &dir.path().join("unused.wav"), &[]);
}
