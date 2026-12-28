//! Time a real video export through the new libav/NVENC backend
//! (`docs/plan_video_export_libav.md`). Loads a `.daw` project (JSON `Song`),
//! renders **video only** (no audio WAV) so the measurement isolates the
//! decode → composite → NVENC-encode path the user reported as slow, and
//! prints frames + wall time.
//!
//! ```bash
//! cargo run -p daw_gui --example export_bench -- <path>/to/project.daw
//! ```

use std::path::Path;
use std::time::Instant;

use daw_gui::render_video::{render_mp4, RenderConfig};

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: cargo run -p daw_gui --example export_bench -- <project.daw>");
        std::process::exit(2)
    };
    let daw = Path::new(&arg);
    let song = common::project::load(daw).unwrap_or_else(|e| {
        eprintln!("load {}: {e:#}", daw.display());
        std::process::exit(1);
    });

    let out = std::env::temp_dir().join("daw01_export_bench.mp4");
    // Synthetic PCM Float32 WAV (same format the audio engine produces) so the
    // bench exercises the full video + audio mux path, not just video.
    let secs = common::timing::song_end_beat(&song) / song.bpm as f64 * 60.0;
    let sr = 48_000u32;
    let wav_path = std::env::temp_dir().join("daw01_export_bench_audio.wav");
    {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: sr,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&wav_path, spec).expect("create wav");
        let total = (sr as f64 * secs) as usize;
        for n in 0..total {
            let s = (2.0 * std::f32::consts::PI * 440.0 * n as f32 / sr as f32).sin() * 0.2;
            w.write_sample(s).unwrap();
            w.write_sample(s).unwrap();
        }
        w.finalize().expect("finalize wav");
    }

    let cfg = RenderConfig::new(&song, &out)
        .with_project_dir(daw.parent())
        .with_audio_wav(Some(&wav_path));

    println!(
        "exporting {}x{} @ {}fps, length {} beats @ {} bpm -> {}",
        song.video_resolution.0,
        song.video_resolution.1,
        song.video_framerate,
        common::timing::song_end_beat(&song),
        song.bpm,
        out.display()
    );

    let t = Instant::now();
    match render_mp4(&cfg) {
        Ok(stats) => {
            let secs = t.elapsed().as_secs_f64();
            let fps = stats.frames_written as f64 / secs.max(1e-6);
            println!(
                "OK: {} frames in {:.2}s ({:.1} fps encode throughput) -> {}",
                stats.frames_written,
                secs,
                fps,
                stats.output_path.display()
            );
        }
        Err(e) => {
            eprintln!("export failed after {:.2}s: {e}", t.elapsed().as_secs_f64());
            std::process::exit(1);
        }
    }
}
