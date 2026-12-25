//! 音に反応する抽象図形 (`docs/plan_vis_figures.md`) を GPU で実際に描いて確かめる。
//!
//! `gallery` は見た目と所要時間を見るための道具 (`#[ignore]`): `VIS_GALLERY_DIR=<dir>` に各図形の連続フレームを PPM で書く。
//! GPU adapter が無い環境では skip する。

use std::sync::Arc;

use common::video_fx::{VideoFxCategory, VideoFxDef, builtin_video_fx, visualizer_kind};
use daw_gui::video_fx::VideoFxEngine;
use daw_gui::visualizer::figure::FigureFrame;
use daw_gui::visualizer::{VisLook, VisPicture, VisRenderer, VisualizerFrame};
use daw_ui_renderer::{Color, OffscreenRenderer, Rect, Scene, TexturedQuad};

const SR: u32 = 48_000;

fn try_renderer(w: u32, h: u32) -> Option<OffscreenRenderer> {
    OffscreenRenderer::new(w, h).map_err(|e| eprintln!("skip: no adapter ({e})")).ok()
}

fn figures() -> Vec<&'static VideoFxDef> {
    builtin_video_fx()
        .iter()
        .filter(|d| d.category == VideoFxCategory::Visualize && visualizer_kind(d.id).is_some_and(|k| k.is_figure()))
        .collect()
}

/// 既定値の `def` を、シードだけ `seed` にして。
fn frame_of(def: &'static VideoFxDef, seed: f32) -> VisualizerFrame {
    let params: Vec<f32> = def
        .params
        .iter()
        .map(|p| if p.key == "seed" { seed } else { p.kind.norm_to_real(p.kind.default_norm()) })
        .collect();
    let kind = visualizer_kind(def.id).expect("visualizer");
    VisualizerFrame { device_id: 1, kind, style: VisLook::from_params(kind, def, &params) }
}

/// 120 BPM の短い曲: キック・裏のハット・ベース・4 和音 (Am F C G)・旋律。
fn song(secs: usize) -> Vec<f32> {
    let tau = std::f32::consts::TAU;
    let hz = |midi: f32| 440.0 * ((midi - 69.0) / 12.0).exp2();
    let chords = [[57.0, 60.0, 64.0], [53.0, 57.0, 60.0], [60.0, 64.0, 67.0], [55.0, 59.0, 62.0]];
    let lead = [76.0, 79.0, 81.0, 79.0, 72.0, 76.0, 74.0, 71.0];
    let mut noise = 1u32;
    (0..SR as usize * secs)
        .map(|i| {
            let t = i as f32 / SR as f32;
            let (beat, half) = (t % 0.5, (t + 0.25) % 0.5);
            let chord = chords[(t / 2.0) as usize % 4];
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let hiss = (noise >> 16) as f32 / 32_768.0 - 1.0;
            let saw = |f: f32| (1..=6).map(|h| (tau * f * h as f32 * t).sin() / h as f32).sum::<f32>();
            let kick = (tau * (50.0 * beat + 6.0 * (1.0 - (-beat * 30.0).exp()))).sin() * (-beat * 9.0).exp() * 0.55;
            let hat = hiss * (-half * 45.0).exp() * 0.12;
            let bass = saw(hz(chord[0] - 24.0)) * 0.12;
            let pad: f32 = chord.iter().map(|n| saw(hz(*n))).sum::<f32>() * 0.035;
            let note = lead[(t * 2.0) as usize % 8];
            let vib = 1.0 + 0.004 * (tau * 5.5 * t).sin();
            let melody = saw(hz(note) * vib) * (-(t % 0.5) * 2.0).exp() * 0.10;
            kick + hat + bass + pad + melody
        })
        .collect()
}

fn figure(renderer: &mut VisRenderer, vis: &VisualizerFrame, samples: &[f32], secs: f64, canvas: (u32, u32)) -> Arc<FigureFrame> {
    let end = ((secs * f64::from(SR)) as usize).min(samples.len());
    match renderer.picture(vis, &samples[..end], end as u64, SR, secs, canvas) {
        VisPicture::Figure(f) => f,
        VisPicture::Image(_) => panic!("figure が計器の絵を返した"),
    }
}

/// 黒の上に置いた RGBA。
fn draw(r: &mut OffscreenRenderer, fx: &mut VideoFxEngine, frame: &Arc<FigureFrame>, (w, h): (u32, u32)) -> Vec<u8> {
    let texture = fx.figures.draw(r, 1, frame, (w, h)).expect("draw");
    let mut base = Scene::new();
    base.clear_color = Color::BLACK.to_wgpu();
    base.push_textured_quad(TexturedQuad::new(Rect::new(0.0, 0.0, w as f32, h as f32), texture));
    r.render_to_rgba(&base).expect("render")
}

/// 全画素の明るさの平均 (0..255)。
fn mean(rgba: &[u8]) -> f32 {
    let sum: u64 = rgba.as_chunks::<4>().0.iter().map(|p| u64::from(p[0].max(p[1]).max(p[2]))).sum();
    sum as f32 / (rgba.len() / 4) as f32
}

/// 画素の差の平均。
fn difference(a: &[u8], b: &[u8]) -> f32 {
    a.iter().zip(b).map(|(x, y)| u32::from(x.abs_diff(*y))).sum::<u32>() as f32 / a.len() as f32
}

/// 既定値のまま置くだけで: 絵が出る・白飛びしない・無音でも消えない・音で変わる・シードで別の形になる。
#[test]
fn every_figure_is_alive_with_its_defaults() {
    const SIZE: (u32, u32) = (480, 270);
    let Some(mut r) = try_renderer(SIZE.0, SIZE.1) else { return };
    let mut fx = VideoFxEngine::new();
    let samples = song(6);
    let silence = vec![0.0f32; samples.len()];
    for def in figures() {
        let mut shot = |seed: f32, samples: &[f32]| {
            let f = figure(&mut VisRenderer::default(), &frame_of(def, seed), samples, 5.06, SIZE);
            draw(&mut r, &mut fx, &f, SIZE)
        };
        let (playing, quiet, reseeded) = (shot(1.0, &samples), shot(1.0, &silence), shot(500.0, &samples));
        let (p, q) = (mean(&playing), mean(&quiet));
        assert!((4.0..170.0).contains(&p), "{}: 再生中の明るさ {p}", def.id);
        assert!(q > 1.0, "{}: 無音で消えた ({q})", def.id);
        assert!(difference(&playing, &quiet) > 1.0, "{}: 音に反応していない", def.id);
        assert!(difference(&playing, &reseeded) > 1.0, "{}: シードを変えても同じ絵", def.id);
    }
}

/// 同じ中身なら GPU に描き直させない (texture が同じ handle のまま)。
#[test]
fn unchanged_frame_is_not_redrawn() {
    let Some(mut r) = try_renderer(64, 64) else { return };
    let mut fx = VideoFxEngine::new();
    let f = figure(&mut VisRenderer::default(), &frame_of(figures()[0], 1.0), &song(1), 0.5, (64, 64));
    let first = fx.figures.draw(&mut r, 1, &f, (64, 64));
    assert!(first.is_some());
    fx.end_frame(&mut r);
    assert_eq!(first, fx.figures.draw(&mut r, 1, &f, (64, 64)));
}

/// 30 fps の音付き動画 (4 秒目から 8 秒間) を ffmpeg で書く。
fn movie(out: &std::path::Path, samples: &[f32], (w, h): (u32, u32), mut frame: impl FnMut(f64) -> Vec<u8>) {
    use std::io::Write;
    const FROM: f64 = 4.0;
    let pcm = out.with_extension("f32");
    let audio: Vec<u8> = samples[(FROM * f64::from(SR)) as usize..].iter().flat_map(|s| s.to_le_bytes()).collect();
    std::fs::write(&pcm, audio).expect("pcm");
    let mut child = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-r", "30", "-s", &format!("{w}x{h}"), "-i", "-"])
        .args(["-f", "f32le", "-ar", "48000", "-ac", "1", "-i"])
        .arg(&pcm)
        .args(["-shortest", "-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-c:a", "aac"])
        .arg(out)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut stdin = child.stdin.take().expect("stdin");
    for i in 0..240 {
        stdin.write_all(&frame(FROM + f64::from(i) / 30.0)).expect("frame");
    }
    drop(stdin);
    assert!(child.wait().expect("wait").success());
}

#[test]
#[ignore = "見た目と所要時間を見る道具 (VIS_GALLERY_DIR に PPM を書く)"]
fn gallery() {
    let size = if std::env::var("VIS_TALL").is_ok() { (1080, 1920) } else if std::env::var("VIS_MOVIE").is_ok() { (960, 540) } else { (1920, 1080) };
    let Some(mut r) = try_renderer(size.0, size.1) else { return };
    let dir = std::path::PathBuf::from(std::env::var("VIS_GALLERY_DIR").expect("VIS_GALLERY_DIR"));
    let only = std::env::var("VIS_ONLY").unwrap_or_default();
    let seed: f32 = std::env::var("VIS_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let frames: usize = std::env::var("VIS_FRAMES").ok().and_then(|s| s.parse().ok()).unwrap_or(4);
    let start: f64 = std::env::var("VIS_START").ok().and_then(|s| s.parse().ok()).unwrap_or(7.02);
    let step: f64 = std::env::var("VIS_STEP").ok().and_then(|s| s.parse().ok()).unwrap_or(0.13);
    let mut samples = song(16);
    if std::env::var("VIS_SILENT").is_ok() {
        samples.fill(0.0);
    }
    for def in figures().into_iter().filter(|d| d.id.contains(&only)) {
        let mut vr = VisRenderer::default();
        let mut fx = VideoFxEngine::new();
        let vis = frame_of(def, seed);
        let name = def.id.rsplit('_').next().unwrap_or(def.id);
        for i in 0..frames {
            let f = figure(&mut vr, &vis, &samples, start + i as f64 * step, size);
            let rgba = draw(&mut r, &mut fx, &f, size);
            let mut ppm = format!("P6\n{} {}\n255\n", size.0, size.1).into_bytes();
            ppm.extend(rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]));
            std::fs::write(dir.join(format!("{name}_{i:03}.ppm")), ppm).expect("write");
        }
        if std::env::var("VIS_MOVIE").is_ok() {
            movie(&dir.join(format!("{name}.mp4")), &samples, size, |secs| {
                let f = figure(&mut vr, &vis, &samples, secs, size);
                draw(&mut r, &mut fx, &f, size)
            });
        }
        // 所要時間: 30 fps で 40 フレーム進める。GPU は最後に 1 回待つ (描いた面を毎回読み戻さない)。
        let (mut cpu, n) = (std::time::Duration::ZERO, 40);
        let mut built = Vec::new();
        for i in 0..n {
            let t0 = std::time::Instant::now();
            built.push(figure(&mut vr, &vis, &samples, 9.0 + f64::from(i) / 30.0, size));
            cpu += t0.elapsed();
        }
        draw(&mut r, &mut fx, &built[0], size);
        let wait = |r: &OffscreenRenderer| r.device().poll(wgpu::PollType::wait_indefinitely()).expect("poll");
        wait(&r);
        let t0 = std::time::Instant::now();
        for f in &built[1..] {
            fx.figures.draw(&mut r, 1, f, size);
        }
        let submit = t0.elapsed();
        wait(&r);
        let gpu = t0.elapsed() / (n as u32 - 1);
        eprintln!("{name:10} cpu {:?}  gpu+submit {gpu:?} (submit {:?})  strokes {}", cpu / n as u32, submit / (n as u32 - 1), built[5].strokes.len());
    }
}
