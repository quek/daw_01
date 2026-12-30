//! 内蔵のピアノを DAW の全経路 (daw_gui → plugin_host → daw_audio → 書き出し) で鳴らす。
//! 発音部そのものの検査は `daw_plugin_host/src/builtin/piano/tests.rs`。

use crate::{script, wav};

#[test]
fn piano_sounds_in_export_and_follows_knob_and_undo() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("out.wav");
    script::run_to("piano_smoke.js", &out, &[]);
    let read = |suffix: &str| {
        let mut path = out.clone().into_os_string();
        path.push(suffix);
        wav::read_export(std::path::Path::new(&path))
    };
    let (default, edited, undone) = (read(""), read(".edit.wav"), read(".undo.wav"));
    let peak = wav::peak(&default.0, 0..default.0.len());
    eprintln!("peak {peak:.4}, {} frames", default.0.len());
    assert!((0.03..1.0).contains(&peak), "既定の音の peak {peak}");
    assert!(default.0 != default.1, "左右に広がっていない");
    assert!(edited != default, "つまみが音に効いていない");
    assert!(undone == default, "undo しても音が戻らない");
}
