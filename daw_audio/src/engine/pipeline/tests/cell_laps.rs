//! セルのループの周の継ぎ目。

use super::*;

/// 端まで音のあるセルを何周回しても、継ぎ目に無音の 1 サンプルが入らず、どの周も同じフレーム数で頭に戻る。
#[test]
fn 端まで音のあるセルは周の継ぎ目で途切れない() {
    use common::model::{ClipContent, StretchMode};
    let dir = bounce_temp_dir("pipeline_cell_laps");
    let mut song = bar_song(&dir, 120.0, &[], true);
    // 4 拍 = 96,000 フレームの、頭だけ大きい音。
    let spec = hound::WavSpec { channels: 1, sample_rate: SR, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(dir.join("full.wav"), spec).unwrap();
    (0..96_000).for_each(|k| w.write_sample(if k == 0 { 0.9_f32 } else { 0.25 }).unwrap());
    w.finalize().unwrap();
    let source_id = song.alloc_audio_source_id();
    let mut source = song.media.audio_sources.values().next().unwrap().clone();
    (source.path, source.frames) = (common::model::AudioSourcePath::Absolute(dir.join("full.wav")), 96_000);
    song.media.audio_sources.insert(source_id, source);
    let content_id = song.tracks[0].session_clips[0].clip.content_id;
    let Some(ClipContent::Audio(content)) = song.clip_contents.get_mut(&content_id) else { panic!("オーディオ") };
    let event = &mut content.events[0];
    (event.source_id, event.event_length_beats, event.source_end_frames, event.stretch_mode) = (source_id, 4.0, 96_000, StretchMode::Raw);

    let mut p = player("cell_laps", &dir, &song, &DeviceLatencies::new(), None);
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    let out: Vec<f32> = p.listen(8 * 96_000 / N).into_iter().map(|x| x.0).collect();
    let start = out.iter().position(|x| *x != 0.0).expect("鳴る");
    let out = &out[start..];
    let level = out[1];
    let odd: Vec<usize> = out.iter().enumerate().filter(|(_, x)| (**x - level).abs() > 1e-3).map(|(i, _)| i).collect();
    let laps: Vec<usize> = (0..).map(|k| k * 96_000).take_while(|at| *at < out.len()).collect();
    assert!(laps.len() >= 7);
    assert_eq!(odd, laps, "周の頭だけが大きい");
    let _ = std::fs::remove_dir_all(&dir);
}
