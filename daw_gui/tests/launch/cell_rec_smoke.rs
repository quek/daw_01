//! セルへの録音を実プロセスで一周させる (`tests/scripts/cell_rec_midi.js` / `cell_rec_audio.js`)。

use std::path::Path;

use crate::audio_rec_smoke::{assert_ramp, find_takes, js_path, write_click_wav};
use crate::script;

#[test]
fn a_midi_cell_recording_loops_and_can_be_undone() {
    script::run("cell_rec_midi.js", &[]);
}

/// 保存した曲の録音の WAV (録った順、2 ch)。
fn takes(dir: &Path) -> Vec<Vec<f32>> {
    let mut files = find_takes(&dir.join("proj"));
    files.sort();
    assert!(!files.iter().any(|t| common::audio_take::is_unfinished_take(t)), "{files:?}");
    files.iter().map(|f| hound::WavReader::open(f).unwrap().samples::<f32>().map(Result::unwrap).collect()).collect()
}

/// 録れた WAV は入力そのもので、1 フレームも欠けない。長さは 1 小節 (とループの余り)。
#[test]
fn an_audio_cell_recording_loops_and_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    script::run("cell_rec_audio.js", &[("device", "ramp".to_owned()), ("dir", js_path(dir.path()))]);
    let takes = takes(dir.path());
    assert_eq!(takes.len(), 3);
    assert_eq!(takes[0].len() / 2, 96_002);
    assert!(takes[1].len() / 2 < 96_000, "途中で止めた所まで: {}", takes[1].len() / 2);
    assert!((48_000..96_000).contains(&(takes[2].len() / 2)), "デバイスを替える前に書けた所まで: {}", takes[2].len() / 2);
    takes.iter().for_each(|t| assert_ramp(t));
}

/// 鳴らしたクリックを録ると、WAV の同じ位置にある (セルの頭 = 小節の頭)。
#[test]
fn an_audio_cell_recording_lines_up_with_the_song() {
    const CLICK: u32 = 30_000;
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("click.wav");
    write_click_wav(&wav, 96_000, CLICK);
    script::run("cell_rec_audio.js", &[("device", "loopback".to_owned()), ("dir", js_path(dir.path())), ("wav", js_path(&wav))]);
    let takes = takes(dir.path());
    let loud: Vec<usize> = takes[0].iter().enumerate().filter(|(_, s)| s.abs() > 0.1).map(|(i, _)| i / 2).collect();
    assert_eq!((takes.len(), loud.first(), loud.last()), (1, Some(&(CLICK as usize)), Some(&(CLICK as usize))));
}
