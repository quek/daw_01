//! ブラウザの試聴を実プロセスで鳴らす (`tests/scripts/browser_preview.js`)。

use crate::{script, wav};

#[test]
fn a_previewed_sample_reaches_the_output_but_not_the_export() {
    let dir = tempfile::tempdir().expect("tempdir");
    let samples = dir.path().join("samples");
    std::fs::create_dir(&samples).unwrap();
    wav::write_sine_wav(&samples.join("tone.wav"), 1.5, 440.0, 0.8);
    wav::write_sine_wav(&samples.join("Click Loop 120bpm.wav"), 2.0, 330.0, 0.5);
    std::fs::write(samples.join("broken.wav"), b"RIFF????WAVEnot a wav").unwrap();
    let out = dir.path().join("out.wav");
    script::run_to("browser_preview.js", &out, &[script::path_arg("dir", &samples)]);
    let (left, _) = wav::read_export(&out);
    assert!(!left.is_empty() && wav::peak(&left, 0..left.len()) == 0.0, "書き出しに試聴が混ざった");
}
