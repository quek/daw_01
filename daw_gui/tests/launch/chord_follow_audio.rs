//! r.md #157 (`docs/plan_chord_track.md` §3.2): オーディオクリップのコードトラックへの追従を **daw_audio の
//! 書き出しまで通して** 確かめる end-to-end (daw_audio を spawn する = `make test` の起動あり target)。
//!
//! `tests/scripts/chord_follow_audio.js` が 440 Hz のサイン波のクリップにコード C / F / A (2 秒ずつ) を当て、
//! 置いただけ / 素材が Am を弾いている / コード列を書き換えた / 曲全体のスイッチ Off の 4 通りで書き出す。ここ (harness) は WAV の区間ごとの
//! 音程 (零交差の数) を測り、平行移動の半音と突き合わせる。

use std::path::Path;

use crate::script;
use crate::wav::{left_channel, pitch_hz, write_sine_wav};

/// 区間 (C / F / A の 2 秒ずつ) ごとの、440 Hz からの半音。
fn semitones(path: &Path) -> Vec<f64> {
    let (left, rate) = left_channel(path);
    (0..3).map(|i| {
        let start = f64::from(i) * 2.0;
        12.0 * (pitch_hz(&left, rate, start + 0.5, start + 1.7) / 440.0).log2()
    }).collect()
}

#[test]
fn chord_follow_moves_audio_clips_in_the_export() {
    let dir = tempfile::tempdir().expect("tempdir");
    let wav = dir.path().join("tone_a4.wav");
    write_sine_wav(&wav, 6.0, 440.0, 0.5);

    script::run("chord_follow_audio.js", &[script::path_arg("wav", &wav), script::path_arg("dir", dir.path())]);

    let check = |name: &str, expected: [f64; 3]| {
        let got = semitones(&dir.path().join(name));
        let ok = got.iter().zip(expected).all(|(g, e)| (g - e).abs() < 0.2);
        assert!(ok, "{name}: 区間ごとの半音 {got:?} が {expected:?} にならない");
    };
    // r.md #159: 和音を弾いていない素材にコードを置いただけでは動かない。
    check("follow_none.wav", [0.0, 0.0, 0.0]);
    // 素材が Am を弾いている → C +3 / F -4 / A 0 (最短の向き)。
    check("follow_am.wav", [3.0, -4.0, 0.0]);
    // 和音を弾いていない素材は、書き換えたときだけ書き換えの差 (+2) だけ動く。
    check("follow_rewritten.wav", [2.0, 2.0, 2.0]);
    // 曲全体のスイッチを切ると書いた音。
    check("follow_off.wav", [0.0, 0.0, 0.0]);
}
