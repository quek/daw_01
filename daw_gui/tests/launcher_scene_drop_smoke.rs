//! シーンをアレンジへ落とした後の音が、そのシーンを撃ったときの音と同じことを、daw_audio の書き出しまで通して
//! 確かめる。曲の作り方と、確かめるセルの種類は `tests/scripts/launcher_scene_drop.js`。
//! 曲のどこに何が置かれるかは `launcher_scene_drop.rs` (起動しない)。

#[allow(dead_code)]
mod real_vst3_support;

use std::path::Path;

use real_vst3_support as rv;

/// 許す差。ランチャーのループの頭は、浮動小数の丸めで 1 サンプル遅れる周がある (アレンジは遅れない)。それが作る差
/// (実測の最大 0.035) より大きく、置き方の間違いが作る差 (音そのものの大きさ = 0.25 以上) より小さい値。
const MAX_DIFF: f32 = 0.05;

/// 書き出した WAV の、列の長さ (120 BPM の 8 拍 = 4 秒) の左チャンネル。その先は余韻なので比べない。
fn column(path: &Path) -> Vec<f32> {
    let rate = hound::WavReader::open(path).expect("書き出した WAV").spec().sample_rate as usize;
    let mut left = rv::read_export(path).0;
    assert!(left.len() >= rate * 4, "{}: {} frame しか無い", path.display(), left.len());
    left.truncate(rate * 4);
    left
}

#[test]
fn 落とした後のアレンジはシーンを撃ったときと同じに鳴る() {
    let dir = tempfile::tempdir().expect("tempdir");
    let wav = dir.path().join("source.wav");
    // 200 Hz から上がっていく正弦波 (4 秒)。鳴らす位置がずれれば波形が変わる。
    let samples: Vec<f32> = (0..rv::SOURCE_SR * 4)
        .map(|i| {
            let t = i as f32 / rv::SOURCE_SR as f32;
            ((200.0 + 100.0 * t) * t * std::f32::consts::TAU).sin() * 0.5
        })
        .collect();
    rv::write_source_wav(&wav, &samples);
    let mut args = rv::source_shape_args(samples.len());
    args.push(rv::path_arg("wav", &wav));
    rv::run_script(env!("CARGO_BIN_EXE_daw_gui"), "launcher_scene_drop.js", &dir.path().join("out"), &args);

    for case in ["raw", "stretch", "once", "notes", "automation"] {
        let read = |side: &str| column(&dir.path().join(format!("out.{case}.{side}.wav")));
        let (scene, arranger) = (read("scene"), read("arranger"));
        let peak = rv::peak(&scene, 0..scene.len());
        assert!(peak > 0.2, "{case}: 撃ったシーンが鳴っていない (peak {peak})");
        let diff: Vec<f32> = scene.iter().zip(&arranger).map(|(a, b)| a - b).collect();
        let worst = rv::peak(&diff, 0..diff.len());
        eprintln!("{case}: peak {peak:.3}, 差の最大 {worst:.4}");
        assert!(worst < MAX_DIFF, "{case}: 落とした後の音が違う (差の最大 {worst}、peak {peak})");
    }
}
