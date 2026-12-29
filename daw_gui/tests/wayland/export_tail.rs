//! 動画の書き出しは、音の響きが消えるまで、本体の最後のコマを止めたまま映す。映像だけと画面ごとの両方を、私設の sway headless の
//! 中で mp4 まで書いて確かめる (`make test-wayland`)。操作は `tests/scripts/export_tail.js`。

use std::path::Path;
use std::process::Command;

use common::model::{
    AudioContent, AudioEvent, AudioSource, AudioSourcePath, Clip, ClipContent, Device, NativeDevice, NativeKind, Song, Track, VideoContent, VideoEvent, VideoSource,
    VideoSourcePath,
};

use crate::screen_export_support::{audio_secs, changed, frames, out_dir, run_script};
use crate::wl_support;

const FPS: usize = 20;
const W: usize = 960;
const H: usize = 540;

/// 2 秒の、毎コマ動く映像と、鳴り続ける音の曲 (120 BPM の 4 拍)。`ring` ならトラックにリバーブを挿す。`fade_beats` は映像の
/// 両端のフェード。
fn write_song(dir: &Path, name: &str, ring: bool, fade_beats: f64) {
    let (video, wav) = (dir.join("moving.mp4"), dir.join("tone.wav"));
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x180:duration=2:rate=20"])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .arg(&video)
        .status()
        .expect("ffmpeg (dev shell)");
    assert!(made.success());
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut tone = hound::WavWriter::create(&wav, spec).unwrap();
    for i in 0..96_000 {
        tone.write_sample((f64::from(i) * 0.05).sin() as f32 * 0.4).unwrap();
    }
    tone.finalize().unwrap();

    let mut song = Song { bpm: 120.0, length_beats: 4.0, ..Song::default() };
    song.media.audio_sources.insert(
        1,
        AudioSource { path: AudioSourcePath::Absolute(wav), sample_rate: 48_000, channels: 1, frames: 96_000, original_bpm: None, root_key: None },
    );
    song.media.video_sources.insert(
        1,
        VideoSource {
            path: VideoSourcePath::Absolute(video),
            width: 320,
            height: 180,
            framerate: 20.0,
            duration_micros: 2_000_000,
            codec: "h264".into(),
            audio_source_id: None,
        },
    );
    let sound = AudioEvent { id: 1, source_id: 1, event_length_beats: 4.0, source_end_frames: 96_000, ..AudioEvent::default() };
    song.clip_contents.insert(1, ClipContent::Audio(AudioContent { events: vec![sound], next_event_id: 2 }));
    let picture = VideoEvent { source_id: 1, event_length_beats: 4.0, source_end_micros: 2_000_000, fade_in_beats: fade_beats, fade_out_beats: fade_beats, ..VideoEvent::default() };
    song.clip_contents.insert(2, ClipContent::Video(VideoContent { events: vec![picture] }));
    song.tracks = [1, 2]
        .map(|id| Track {
            id,
            clips: vec![Clip { id: 1, length_beats: 4.0, content_id: id, ..Clip::default() }],
            next_clip_id: 2,
            ..Track::default()
        })
        .into();
    if ring {
        song.tracks[0].devices.push(Device::Native(NativeDevice::new_added(NativeKind::Reverb, 900, 1)));
    }
    common::project::save(dir.join(format!("{name}.daw")), &song).unwrap();
}

#[test]
#[ignore = "make test-wayland"]
fn the_picture_holds_until_the_sound_has_died_away() {
    wl_support::write_empty_plugin_db();
    let tmp = tempfile::tempdir().unwrap();
    let out = out_dir(tmp.path());
    write_song(&out, "dry", false, 0.0);
    write_song(&out, "ring", true, 0.0);
    write_song(&out, "fade", false, 0.4);
    run_script("export_tail.js", &[format!("out={}", out.display())], tmp.path());

    for (name, body) in [("dry", 2 * FPS), ("ring", 2 * FPS), ("range", FPS)] {
        for kind in ["_screen", "_video"] {
            let (what, path) = (format!("{name}{kind}"), out.join(format!("{name}{kind}.mp4")));
            let all = frames(&path, "null", W * H);
            let (picture, sound) = (all.len() as f64 / FPS as f64, audio_secs(&path));
            eprintln!("{what}: 絵 {picture:.2} 秒 / 音 {sound:.2} 秒 (本体 {} 秒)", body / FPS);
            assert!((picture - sound).abs() <= 1.0 / FPS as f64, "{what}: 絵 {picture} 秒 / 音 {sound} 秒");
            let hold = all.len() - body;
            if name == "dry" {
                assert_eq!(hold, FPS / 2, "{what}: 音の最後に残る 0.5 秒の無音の分だけ");
            } else {
                assert!(hold > FPS, "{what}: 響きの分 {hold} コマ");
            }
            let last = &all[body - 1];
            assert!(changed(&all[body - 6], last) > 500, "{what}: 前提: 本体の絵は動いている");
            for (n, frame) in all.iter().enumerate().skip(body) {
                assert!(changed(last, frame) < 20, "{what}: コマ {n} が本体の最後のコマと違う: {}", changed(last, frame));
            }
        }
    }

    // フェードアウトは消えきってから止まる: フェードインの頭 (まだ何も映らない 1 コマ目) と同じ絵になる。違うのは再生位置の線と
    // メーターだけ。
    for (kind, moved) in [("_screen", W * H / 20), ("_video", 20)] {
        let all = frames(&out.join(format!("fade{kind}.mp4")), "null", W * H);
        let last = 2 * FPS - 1;
        let (drawn, held) = (changed(&all[0], &all[last]), changed(&all[0], &all[last + 1]));
        eprintln!("fade{kind}: 描いた最後のコマの違い {drawn} / 止めた絵の違い {held}");
        assert!(drawn > W * H / 10, "fade{kind}: 前提: 描いた最後のコマには薄く残る: {drawn}");
        assert!(held < moved, "fade{kind}: 止めた絵に映像が残っている: {held}");
        assert!(all[last + 1..].iter().all(|f| changed(&all[last + 1], f) < 20), "fade{kind}: 止めている間は動かない");
    }
}
