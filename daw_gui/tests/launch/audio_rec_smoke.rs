//! r.md #156: オーディオ入力の録音を実プロセスで一周させる (`tests/scripts/audio_rec.js` を
//! `daw_gui --script` で実行)。
//!
//! daw_gui 本体を subprocess 起動し、daw_audio / daw_plugin_host まで spawn する。録音に使うデバイスは合成デバイスなので、実機のドライバーは開かない
//! (起動直後だけ、他の script と同じく OS 標準の既定の出力を開く)。音は出ない。
//!
//! script が見るもの (GUI の操作と同じ `AppEvent` の経路。段の中身は script の冒頭):
//! - 版 45 (入力 / モニターの無い) プロジェクトを開いただけでは dirty にならない。
//! - 入力設定 → 録音待機 → 録音 → 停止でクリップができ、undo で消え、保存して開き直しても鳴る。
//! - モニターのオフ / 自動 / オンで、マスターに入力が出る・出ない。入力メーター。録音中の帯と波形。
//! - ループ録音・count-in・曲末越え。
//!
//! ここ (Rust 側) が見るもの: **録れた WAV と書き出した WAV の中身**。script は音を読めないので、
//! script が書いたファイルを後から開く。

use std::path::{Path, PathBuf};

use common::audio_device::synthetic::{RAMP_PERIOD, ramp_sample};
use common::model::{Song, Track};

use crate::script;

/// 版 45 のプロジェクトファイルを書く。「入力」と「モニター」は既定値のとき書き出されないので、いまの形式で
/// 保存して版の番号だけ戻せば、版 45 が書いたファイルと同じ中身になる。
fn write_v45_project(path: &Path) {
    let song = Song { tracks: vec![Track { id: 1, name: "Old".into(), ..Track::default() }], ..Song::default() };
    common::project::save(path, &song).expect("save project");
    let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let text = serde_json::to_string(&json).unwrap();
    assert!(!text.contains("\"input\"") && !text.contains("\"monitor\""), "既定値は書き出されない前提");
    json["version"] = 45.into();
    std::fs::write(path, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
}

/// script の段を走らせる。
fn run_stage(stage: &str, args: &[(&str, &str)]) {
    let args: Vec<(&str, String)> = [("stage", stage)].iter().chain(args).map(|&(k, v)| (k, v.to_owned())).collect();
    script::run("audio_rec.js", &args);
}

/// script に渡すパス (JS の文字列の中で `\` が要らない形)。
pub(crate) fn js_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// `dir` の下 (保存したプロジェクトの bundle) から、録音の WAV (`*_rec_*.wav`) を全部探す。
pub(crate) fn find_takes(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "wav")
                && path.file_name().is_some_and(|n| n.to_string_lossy().contains("_rec_"))
            {
                found.push(path);
            }
        }
    }
    found
}

/// 録音の WAV を 1 つだけ見つけて読む (32-bit float、デバイスのレート 48 kHz であること)。
fn read_take(dir: &Path) -> (hound::WavSpec, Vec<f32>) {
    let takes = find_takes(dir);
    assert_eq!(takes.len(), 1, "録音の WAV が 1 つでない: {takes:?}");
    let mut r = hound::WavReader::open(&takes[0]).unwrap();
    let spec = r.spec();
    assert_eq!((spec.bits_per_sample, spec.sample_format, spec.sample_rate), (32, hound::SampleFormat::Float, 48_000));
    (spec, r.samples::<f32>().map(Result::unwrap).collect())
}

/// 16-bit PCM mono の WAV を書く (`frames` フレームのうち `click` フレーム目だけ 0.5、他は無音)。
/// 先頭のフレームがのこぎり波のどこかを ch 0 から決め、そこから先の全フレーム・全 ch が続きであること。
pub(crate) fn assert_ramp(samples: &[f32]) {
    let phase = (0..RAMP_PERIOD).find(|&p| samples[0] == ramp_sample(0, p)).expect("先頭が RAMP の値でない");
    for (i, frame) in samples.as_chunks::<2>().0.iter().enumerate() {
        let want = [ramp_sample(0, phase + i as u64), ramp_sample(1, phase + i as u64)];
        assert_eq!(*frame, want, "frame {i} (phase {phase})");
    }
}

pub(crate) fn write_click_wav(path: &Path, frames: u32, click: u32) {
    let spec =
        hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..frames {
        w.write_sample(if i == click { i16::MAX / 2 } else { 0 }).unwrap();
    }
    w.finalize().unwrap();
}

#[test]
fn 版_45_のプロジェクトは開いただけでは_dirty_にならない() {
    let dir = tempfile::tempdir().expect("tempdir");
    let old = dir.path().join("old").join("old.daw");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    write_v45_project(&old);
    run_stage("old", &[("old", &js_path(&old))]);
}

/// 入力設定 → モニター → 書き出し → count-in 付きの録音 → undo / redo → 保存して開き直して再生 (script)。
/// ここでは、録れた WAV が入力そのもの (1 フレームも欠けず・重ならず、ch も合っている) で、書き出した WAV に
/// 入力音が入っていないことを見る。
#[test]
fn 合成入力を録音してクリップにし_保存して開き直しても鳴る() {
    let dir = tempfile::tempdir().expect("tempdir");
    run_stage("ramp", &[("dir", &js_path(dir.path()))]);

    let (spec, samples) = read_take(&dir.path().join("proj"));
    assert_eq!(spec.channels, 2);
    assert_ramp(&samples);

    // 書き出しは、モニターがオンのトラックがあっても入力音を含まない (曲には音が無いので無音)。
    let mut export = hound::WavReader::open(dir.path().join("export.wav")).unwrap();
    assert!(export.duration() > 0);
    let silent = match export.spec().sample_format {
        hound::SampleFormat::Float => export.samples::<f32>().all(|s| s.unwrap() == 0.0),
        hound::SampleFormat::Int => export.samples::<i32>().all(|s| s.unwrap() == 0),
    };
    assert!(silent, "書き出しに入力音が入っている");
}

/// ループ録音: 後の周が前の周を上書きし、undo 1 回で全部消える (script が見る)。デバイスのレートは 44.1 kHz で
/// 回す (録音の WAV と拍の換算が、デバイスのレートに付いてくること)。
#[test]
fn ループ録音は後の周が前の周を上書きする() {
    let dir = tempfile::tempdir().expect("tempdir");
    run_stage("loop", &[("dir", &js_path(dir.path())), ("sampleRate", "44100")]);
}

/// 録音中にデバイスを切り替えると、engine が落ちた所までの WAV がクリップになり (途中のフレームも欠けない)、録音中に
/// タブを閉じると、クリップになってから保存するかを聞く。
#[test]
fn 録音中のデバイスの切り替えとタブを閉じる操作で_録れた音を失わない() {
    let dir = tempfile::tempdir().expect("tempdir");
    run_stage("cutoff", &[("dir", &js_path(dir.path()))]);
    let takes = find_takes(&dir.path().join("proj"));
    assert_eq!(takes.len(), 2, "{takes:?}");
    assert!(!takes.iter().any(|t| common::audio_take::is_unfinished_take(t)), "{takes:?}");
    for take in takes {
        let samples: Vec<f32> = hound::WavReader::open(&take).unwrap().samples::<f32>().map(Result::unwrap).collect();
        assert_ramp(&samples);
    }
}

/// 先読み on のまま、モニター中のトラックの入力が聞こえ、やめたら聞こえなくなる (script が見る)。
#[test]
fn 先読みのままモニターの音が聞こえる() {
    let dir = tempfile::tempdir().expect("tempdir");
    run_stage("ahead", &[("dir", &js_path(dir.path())), ("renderAhead", "1")]);
}

/// 録っている間に別のクリップを焼く (Bounce / オーディオの Glue) と、録音は焼き始めで終わる: オーディオも、押したままの鍵の
/// 音も、そこまでの長さで残り、再生は続く (script が見る)。
#[test]
fn 録っている間に焼き始めると録音はそこで終わってクリップになる() {
    const FRAMES: u32 = 48_000 * 120;
    let dir = tempfile::tempdir().expect("tempdir");
    let wav = dir.path().join("bake.wav");
    write_click_wav(&wav, FRAMES, 0);
    run_stage("bake", &[("dir", &js_path(dir.path())), ("wav", &js_path(&wav)), ("wavFrames", &FRAMES.to_string())]);
}

/// ランチャーが受け持つトラック (止めている / セルを鳴らしている) へ count-in 付きで録ると、録音の始まりで録るトラックだけが
/// アレンジへ返り、止めてから再生すると、録ったオーディオも音符も鳴る (script が見る)。
#[test]
fn 録音を始めたトラックはアレンジへ返り録ったクリップが鳴る() {
    let dir = tempfile::tempdir().expect("tempdir");
    run_stage("returns", &[("dir", &js_path(dir.path()))]);
}

/// 録音の位置の補正: 曲の `CLICK` フレーム目で鳴らしたクリックを LOOPBACK (出力が「入力レイテンシ + 出力
/// レイテンシ」遅れて入力に戻る) で録ると、録れた WAV の同じフレームにクリックがある。先読みの on / off と、
/// デバイスの 1 回が engine の作業場 (1024 フレーム) より大きい場合も同じ。
#[test]
fn 録音の位置は入出力のレイテンシと先読みを補正する() {
    const CLICK: u32 = 30_000;
    for (render_ahead, buffer_frames) in [("0", "128"), ("1", "128"), ("0", "2048"), ("1", "2048")] {
        let dir = tempfile::tempdir().expect("tempdir");
        let wav = dir.path().join("click.wav");
        write_click_wav(&wav, 96_000, CLICK);
        run_stage(
            "loopback",
            &[
                ("dir", &js_path(dir.path())),
                ("wav", &js_path(&wav)),
                ("renderAhead", render_ahead),
                ("bufferFrames", buffer_frames),
            ],
        );
        let case = format!("renderAhead={render_ahead} bufferFrames={buffer_frames}");
        let (spec, samples) = read_take(&dir.path().join("proj"));
        assert_eq!(spec.channels, 2, "{case}");
        let frames = samples.as_chunks::<2>().0;
        assert!(frames.len() > CLICK as usize, "{case}: クリックより手前で録音が終わった ({} frames)", frames.len());
        for ch in 0..2 {
            let loud: Vec<(usize, f32)> =
                frames.iter().map(|f| f[ch]).enumerate().filter(|(_, s)| s.abs() > 1e-4).collect();
            assert_eq!(loud.len(), 1, "{case} ch {ch}: 音のあるフレームが 1 つでない: {:?}", &loud[..loud.len().min(8)]);
            let (at, level) = loud[0];
            assert_eq!(at, CLICK as usize, "{case} ch {ch}: クリックの位置がずれている");
            assert!((level - 0.5).abs() < 0.01, "{case} ch {ch}: クリックの大きさ {level}");
        }
    }
}

/// 移調している曲で録っても、置いたクリップは聞こえたとおりの高さで鳴る (のこぎり波の周期が、書き出した音でも変わらない)。
#[test]
fn 移調している曲で録った音は聞こえたとおりの高さで鳴る() {
    let dir = tempfile::tempdir().expect("tempdir");
    run_stage("transposed", &[("dir", &js_path(dir.path()))]);
    let mut wav = hound::WavReader::open(dir.path().join("export.wav")).unwrap();
    let scale = match wav.spec().sample_format {
        hound::SampleFormat::Float => 1.0,
        hound::SampleFormat::Int => 1.0 / (1_i64 << (wav.spec().bits_per_sample - 1)) as f32,
    };
    let samples: Vec<f32> = match wav.spec().sample_format {
        hound::SampleFormat::Float => wav.samples::<f32>().map(Result::unwrap).collect(),
        hound::SampleFormat::Int => wav.samples::<i32>().map(|s| s.unwrap() as f32 * scale).collect(),
    };
    let left: Vec<f32> = samples.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
    // 移調を通ると波形も崩れるので、周期は自己相関が一番高いずれで測る。
    let body = &left[10_000..34_000];
    let alike = |lag: usize| body.iter().zip(&left[10_000 + lag..]).map(|(a, b)| f64::from(a * b)).sum::<f64>();
    let period = (600..1_400).max_by(|&a, &b| alike(a).total_cmp(&alike(b))).unwrap();
    assert!(alike(period) > 100.0, "音が無い");
    assert_eq!(period as u64, RAMP_PERIOD, "録った音の周期で鳴る");
}
