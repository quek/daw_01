//! r.md #161: フォローアクションの全体 on/off を **daw_audio の再生と書き出しまで通して** 確かめる end-to-end
//! (daw_audio を spawn する = `make test` の起動あり target)。
//!
//! `tests/scripts/follow_global.js` が、440 Hz のセル A (1 周したら「次」) と 880 Hz のセル B を置いた行で
//! 「off の間は発火しない / on に戻すと次の境界から / engine を作り直しても off のまま」を engine の走行状態で
//! 確かめ、on と off の両方で書き出す。ここ (harness) は WAV の区間ごとの音程を測り、**書き出しは on / off の
//! どちらでもフォローアクションが効いている** (前半 440 Hz・後半 880 Hz) ことを見る。

use crate::script::{self, path_arg};
use crate::wav::{left_channel, pitch_hz, write_sine_wav};

#[test]
fn follow_actions_global_switch_holds_live_playback_but_not_the_export() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (low, high) = (dir.path().join("tone_440.wav"), dir.path().join("tone_880.wav"));
    write_sine_wav(&low, 2.0, 440.0, 0.5);
    write_sine_wav(&high, 2.0, 880.0, 0.5);

    script::run("follow_global.js", &[path_arg("low", &low), path_arg("high", &high), path_arg("dir", dir.path())]);

    // 書き出しは on / off のどちらでも、前半 (0-2 秒) が A = 440 Hz、後半 (2-4 秒) が B = 880 Hz。
    for name in ["export_on.wav", "export_off.wav"] {
        let (left, rate) = left_channel(&dir.path().join(name));
        let (first, second) = (pitch_hz(&left, rate, 0.3, 1.7), pitch_hz(&left, rate, 2.3, 3.7));
        assert!((first - 440.0).abs() < 5.0, "{name}: 前半 {first} Hz が A (440 Hz) でない");
        assert!((second - 880.0).abs() < 5.0, "{name}: 後半 {second} Hz が B (880 Hz) でない — フォローアクションが効いていない");
    }
}
