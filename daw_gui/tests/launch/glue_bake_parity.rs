//! `J` (Glue) の**焼き込みが音を変えない**ことを実機経路で確かめる
//! (`docs/plan_glue_bake.md` §3)。
//!
//! 構造 (クリップが 1 つになった / event が 1 つになった) は
//! `split_glue_smoke` が見る。ここで見るのは **鳴る音**:
//!
//! 1. 440Hz のサイン波 WAV を書き、それを 2 つのクリップに分けて並べた song を作る。
//!    トラックのフェーダーは **0.5 (= -6dB)** にしておく。
//! 2. `analyzeLoudnessJson` で結合前のラウドネスを測る。
//! 3. `J` で結合 (= offline render → 1 clip / 1 event) して、同じ範囲をもう一度測る。
//! 4. 両者が一致すること。
//!
//! フェーダーを 0.5 にしてあるのが肝で、**焼き込みがフェーダーまで焼いてしまうと
//! 再生時にもう一度掛かって -6dB ずれる** ため、この 1 本で二重適用が捕まる
//! (ランチャー行の主導権が残ったまま焼く / 無音を焼く、も同時に落ちる)。
//!
//! Bounce (with FX) の「元と同じ音で鳴る」も同じ script の §10 で測る (焼く段はフェーダーを含まず、
//! フェーダーは新しいトラックへ写す — pan 中央・偏り / volume ≠ 1 の 3 ケース)。

use crate::{script, wav};

#[test]
fn glue_bake_keeps_audio_identical() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sine = dir.path().join("sine.wav");
    // 2 秒 = 120BPM で 4 拍。前半 2 拍 / 後半 2 拍の 2 クリップに割って並べる。
    // 振幅は 0.15 → 1.0 倍へ単調に増やす。定常波だと時間位置がずれて焼かれてもラウドネスもピークも変わらず、「ずれ」を
    // 検出できない。
    wav::write_mono_wav(&sine, 2.0, |t| (t * 440.0 * std::f64::consts::TAU).sin() * 0.5 * (0.15 + 0.85 * t / 2.0));

    // 未保存プロジェクトの焼き込み先は script mode の隔離 root の bounce_cache
    // (`common::app_dirs::IsolatedAppDirs`、終了時に消える)。以前はユーザーの
    // `~/.local/share/daw_01/bounce_cache` に焼き、実行前後の差分を消していた —
    // 同じ時間にユーザーが Bounce した実データまで「差分」として消し得た。
    script::run("glue_bake_parity.js", &[script::path_arg("wav", &sine)]);
}
