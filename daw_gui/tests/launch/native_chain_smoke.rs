//! M-5: 内蔵 device (r.md #129) を **daw_audio まで通して** 鳴らす end-to-end
//! (`docs/plan_rack_native_devices.md` §15.6)。
//!
//! `tests/scripts/native_chain_smoke.js` を `daw_gui --script` で走らせる (daw_audio を spawn して
//! audio device を開く = `make test` の起動あり target)。script が確かめるのは:
//!
//! 1. 組み込み Comp (thr -40 / ratio 10) の GR が 3 dB を超える
//! 2. bypass 中の Comp で Listen を押すと有効化され、master のピークが検出信号に変わる
//! 3. フェーダー後の Limiter (ceiling -6 dB) に +6 dB を入れても、書き出しも再生中も -5.9 dBFS 以下
//! 4. Auto Filter の Low-pass で音が消え、Envelope で開く (再生と書き出しの両方)
//!
//! ここ (harness) は script が書き出した 2 本の WAV を突き合わせて、**Listen が書き出しに乗らない**
//! (Listen 中の書き出し == Listen を外した書き出し) ことを確かめる。

use std::path::Path;

use crate::script;
use crate::wav::write_sine_wav;

fn read_samples(path: &Path) -> Vec<f32> {
    let reader = hound::WavReader::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    reader.into_samples::<f32>().map(|s| s.expect("sample")).collect()
}

#[test]
fn native_chain_smoke_via_script() {
    let dir = tempfile::tempdir().expect("tempdir");
    let wav = dir.path().join("tone_2k.wav");
    // 8 秒 = 120 BPM で 16 拍。2 kHz は検出フィルタ 150 Hz の帯域の外 (Listen で大きく下がる)。
    write_sine_wav(&wav, 8.0, 2_000.0, 0.9);

    script::run("native_chain_smoke.js", &[script::path_arg("wav", &wav), script::path_arg("dir", dir.path())]);

    let on = read_samples(&dir.path().join("listen_on.wav"));
    let off = read_samples(&dir.path().join("listen_off.wav"));
    assert!(on.iter().any(|s| s.abs() > 1e-3), "書き出しが無音");
    assert_eq!(on.len(), off.len(), "Listen の有無で書き出しの長さが変わる");
    let first_diff = on.iter().zip(&off).position(|(a, b)| a.to_bits() != b.to_bits());
    assert_eq!(first_diff, None, "Listen 中の書き出しが Listen を外した書き出しと一致しない (Listen が書き出しに乗った)");
}
