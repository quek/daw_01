//! MP4 render (`docs/plan_video.md` P8,
//! `docs/plan_text_overlay.md` P2).
//!
//! Iterates output frames at `Song.video_framerate`, builds a
//! `daw_ui_renderer::Scene` for each playhead by uploading the active
//! video frame + image PiP layers as wgpu textured quads, asks the
//! `OffscreenRenderer` to composite at project resolution, reads the
//! RGBA back, and hands it to `libav_encoder::LibavEncoder`, which writes
//! an on-disk H.264 mp4. When an `audio_wav_path` is provided, also
//! opens it via `hound`, encodes PCM Float32 to AAC via the same
//! encoder, and muxes a single output mp4.
//!
//! `plan_text_overlay.md` P2 swapped the CPU `blit_layer` pipeline for
//! the GPU OffscreenRenderer so:
//! - preview + export use the exact same composite shader
//! - image rotation (gui_01 #047) renders identically in both paths
//! - text overlays (P3) plug into the same `Scene::push_text` path
//!
//! MVP scope (simplest viable):
//! - H.264 video at project resolution / framerate, ~5 Mbit/s
//! - AAC stereo audio at 192 Kbit/s (when wav supplied)
//! - Synchronous render on the caller thread (= UI hangs for the
//!   duration). Real-time hiccup acceptable for offline render.
//! - wgpu sRGB linear blend (matches preview).

use std::path::{Path, PathBuf};

use common::model::Song;
use daw_ui_renderer::{OffscreenRenderer, RenderError, Scene};

/// export 中の描画エラーをユーザー向けメッセージにする (r.md #42)。
///
/// device lost は **再生成しない**: 途中フレームの整合性が取れないのでやり直しが正しく、
/// 何より黙って続行すると「黒フレームだらけの mp4 が正常終了として出力される」
/// (build / test / clippy を全部すり抜ける典型の visual regression)。
fn export_error(e: &RenderError, frame_index: u64) -> String {
    if e.is_device_lost() {
        "書き出し中に GPU が失われました。再実行してください".to_string()
    } else {
        format!("frame {frame_index}: {e}")
    }
}


/// 既定の映像 bitrate (bps)。~5 Mbit/s は 1080p の MV に十分 (YouTube にほぼ透明、約 40 MB / 分)。
pub(crate) const DEFAULT_VIDEO_BITRATE: u32 = 5_000_000;
/// 既定の AAC bitrate (bps)。YouTube / SoundCloud へ上げる音楽の定番。
pub(crate) const DEFAULT_AUDIO_BITRATE: u32 = 192_000;

/// Render configuration. All fields are derived from `Song` except
/// `output_path` / `audio_wav_path` which the caller supplies from
/// the export dialog.
pub struct RenderConfig<'a> {
    pub song: &'a Song,
    pub project_dir: Option<&'a Path>,
    pub output_path: &'a Path,
    /// Optional sibling WAV produced by `Export WAV...`. When `Some`,
    /// the output mp4 carries an AAC audio track muxed in by the same
    /// `LibavEncoder` pass.
    pub audio_wav_path: Option<&'a Path>,
    /// Average video bitrate in bits-per-second. ~5 Mbit/s is a sane
    /// default for 1080p MV-style content (= visually transparent on
    /// most YouTube uploads, file size around 40 MB / minute).
    pub video_bitrate: u32,
    /// Average AAC audio bitrate. 192 kbit/s is the YouTube / SoundCloud
    /// upload sweet spot for music.
    pub audio_bitrate: u32,
    /// user-chosen export window in **beats**, `(start_beat,
    /// end_beat)`. `None` = whole song (frame 0 → `length_beats`). When
    /// `Some`, the frame loop renders only `[start_beat, end_beat)`, with
    /// the first output frame mapped to `start_beat`. The muxed
    /// `audio_wav_path` must already be trimmed to the same window (the
    /// audio export writes only its requested frame range starting at
    /// sample 0), so video and audio stay aligned at output frame 0.
    pub range_beats: Option<(f64, f64)>,
    /// per-export output resolution `(width, height)` chosen in the
    /// export dialog. `None` = use the project canvas (`Song.video_resolution`).
    /// When `Some`, the `OffscreenRenderer` composites directly at this size, so
    /// clips are aspect-fit (letterboxed) onto the chosen canvas with no extra
    /// resample — identical to changing the project canvas, but ephemeral (the
    /// project / preview are left untouched).
    pub output_resolution: Option<(u32, u32)>,
    /// per-export output frame rate chosen in the export dialog.
    /// `None` = use the project frame rate (`Song.video_framerate`). The frame
    /// loop steps at this rate (one composited frame per output tick), so it is
    /// purely an output-timeline parameter — audio (beat→sample) is unaffected
    /// and A/V stay aligned at output frame 0.
    pub output_framerate: Option<f32>,
}

impl<'a> RenderConfig<'a> {
    pub fn new(song: &'a Song, output_path: &'a Path) -> Self {
        Self {
            song,
            project_dir: None,
            output_path,
            audio_wav_path: None,
            video_bitrate: DEFAULT_VIDEO_BITRATE,
            audio_bitrate: DEFAULT_AUDIO_BITRATE,
            range_beats: None,
            output_resolution: None,
            output_framerate: None,
        }
    }

    pub fn with_project_dir(mut self, dir: Option<&'a Path>) -> Self {
        self.project_dir = dir;
        self
    }

    pub fn with_audio_wav(mut self, path: Option<&'a Path>) -> Self {
        self.audio_wav_path = path;
        self
    }

    /// restrict the rendered window to `[start_beat, end_beat)`.
    /// `None` renders the whole song (default).
    pub fn with_range_beats(mut self, range: Option<(f64, f64)>) -> Self {
        self.range_beats = range;
        self
    }

    /// override the output resolution for this export. `None` keeps
    /// the project canvas (`Song.video_resolution`).
    pub fn with_output_resolution(mut self, resolution: Option<(u32, u32)>) -> Self {
        self.output_resolution = resolution;
        self
    }

    /// override the output frame rate for this export. `None` keeps
    /// the project frame rate (`Song.video_framerate`).
    pub fn with_output_framerate(mut self, framerate: Option<f32>) -> Self {
        self.output_framerate = framerate;
        self
    }

    /// the effective output resolution — the per-export override if
    /// set, else the project canvas. SSoT for "what size this export encodes at".
    #[must_use]
    pub fn resolved_resolution(&self) -> (u32, u32) {
        self.output_resolution.unwrap_or(self.song.video_resolution)
    }

    /// the effective output frame rate — the per-export override if
    /// set, else the project frame rate.
    #[must_use]
    pub fn resolved_framerate(&self) -> f32 {
        self.output_framerate.unwrap_or(self.song.video_framerate)
    }
}

/// Render the project to an mp4 at `cfg.output_path`. Synchronous,
/// runs to completion (or returns Err on the first stream-level
/// failure). Progress callbacks: not exposed on this signature
/// — the caller can wrap the call in a thread with a status_message
/// poll if they want a UI progress bar. For MVP we just block the
/// GUI thread.
pub fn render_mp4(cfg: &RenderConfig) -> Result<RenderStats, String> {
    render_mp4_cancellable(
        cfg,
        &std::sync::atomic::AtomicBool::new(false),
        &mut |_, _| {},
    )
}

/// `render_mp4` の進捗通知 + キャンセル対応版。background thread で走らせ、
/// `on_progress(done, total)` を毎フレーム呼ぶ。`cancel` が立ったら出力を
/// 破棄して `Err("export cancelled")` を返す（同期 export は GUI スレッドを
/// 長時間ブロックするため、 呼び出し側はこちらを別スレッドで使う）。
pub fn render_mp4_cancellable(
    cfg: &RenderConfig,
    cancel: &std::sync::atomic::AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<RenderStats, String> {
    // output dims/fps come from the per-export override (export
    // dialog) when set, else the project canvas (`Song`). The OffscreenRenderer
    // composites directly at `out_w x out_h`, so a chosen size just re-letterboxes
    // the clips onto that canvas (no extra resample).
    let (out_w, out_h) = cfg.resolved_resolution();
    if out_w == 0 || out_h == 0 {
        return Err(format!(
            "invalid export video_resolution {out_w}x{out_h}"
        ));
    }
    let framerate = cfg.resolved_framerate();
    if framerate <= 0.0 {
        return Err(format!("invalid export video_framerate {framerate}"));
    }
    if cfg.song.bpm <= 0.0 {
        return Err(format!("invalid project bpm {}", cfg.song.bpm));
    }

    let encoder = EncoderWorker::spawn(
        cfg.output_path,
        (out_w, out_h),
        framerate,
        (cfg.video_bitrate, cfg.audio_bitrate),
        cfg.audio_wav_path,
    )?;

    // OffscreenRenderer: own its wgpu device + pipelines independent
    // from the main daw_gui window. Canvas is exactly project
    // resolution so video / image layer rects map 1:1 to output px.
    let mut offscreen = OffscreenRenderer::new(out_w, out_h)
        .map_err(|e| format!("OffscreenRenderer::new({out_w}x{out_h}): {e:?}"))?;
    tracing::info!(out_w, out_h, "export: OffscreenRenderer created");
    // render only the chosen beat window (default = whole song).
    // `start_beat` becomes output frame 0; the audio WAV muxed in is already
    // trimmed to the same window starting at its own sample 0, so A/V stay
    // aligned. 窓解決は `resolve_render_window` に一本化 (length_beats で clamp
    // しないのが要点 — r.md #32、下記関数の doc 参照)。
    let (start_beat, end_beat) =
        resolve_render_window(cfg.range_beats, common::timing::song_end_beat(cfg.song));
    let mut layers = crate::export_layers::VideoLayers::new(
        cfg.song,
        cfg.project_dir,
        cfg.audio_wav_path,
        start_beat,
        Default::default(),
        &mut offscreen,
    );
    let plan = FramePlan::new(layers.window_seconds(end_beat), end_beat, framerate, cfg.audio_wav_path)?;
    let total_frames = plan.total();
    let mut scene = Scene::new();
    // Opaque black backdrop — matches the pre-P2 CPU path (= the canvas
    // was cleared to (0,0,0,255) before any blit). Letterboxed video
    // layers leave bars; uncovered regions read as black.
    scene.clear_color = wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

    tracing::info!(
        body_frames = plan.body,
        total_frames,
        out_w,
        out_h,
        start_beat,
        end_beat,
        is_range = cfg.range_beats.is_some(),
        "export: starting frame loop"
    );
    let mut cancelled = false;
    // Phase 2b (gui_01 #077 submit_readback/finish_readback): 1-frame-ahead
    // async readback. At the top of iteration N, `pending` holds frame N-1's
    // submitted readback (its GPU copy ran during iteration N-1). We submit
    // frame N without blocking, then collect N-1 and hand it to the encode
    // worker. So composite+submit(N) ∥ GPU readback(N-1) ∥ worker encode(N-2)
    // overlap — a 3-stage pipeline with the encode worker.
    let mut pending = None;
    for frame_index in 0..plan.drawn() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            tracing::info!(frame_index, total_frames, "export: cancelled by user");
            cancelled = true;
            break;
        }
        on_progress(frame_index, total_frames);
        // Output frame 0 maps to `start_beat` (= the window origin), so a
        // range export starts compositing at the chosen position.
        scene.primitives.clear();
        let (secs, settle) = plan.moment(frame_index);
        layers.seek(secs, settle);
        layers.push_frame(cfg.song, cfg.project_dir, &mut offscreen, (out_w, out_h), &mut scene);
        // Submit frame N's composite + readback without blocking (poll せず即
        // return)。reusing `scene` next iteration is fine — submit captures it.
        let next = offscreen
            .submit_readback(&scene)
            .map_err(|e| export_error(&e, frame_index))?;
        // Collect + hand off the previous frame (its GPU readback overlapped
        // this iteration's composite). A push failure means the encode worker
        // died mid-stream; its real error is surfaced by `finish` below.
        if let Some(prev) = pending.take() {
            let rgba = offscreen
                .finish_readback(prev)
                .map_err(|e| export_error(&e, frame_index))?;
            if !encoder.push(rgba) {
                break;
            }
        }
        pending = Some(next);
    }
    // Drain the last in-flight readback (the final composited frame) on the
    // normal path. On cancel we drop the token — `offscreen` frees the ring on
    // drop, invalidating it.
    if !cancelled && let Some(prev) = pending.take() {
        let rgba = offscreen
            .finish_readback(prev)
            .map_err(|e| export_error(&e, plan.drawn().saturating_sub(1)))?;
        encoder.push(rgba);
    }
    for frame_index in plan.drawn()..total_frames {
        cancelled = cancelled || cancel.load(std::sync::atomic::Ordering::Relaxed);
        if cancelled || !encoder.repeat_last() {
            break;
        }
        on_progress(frame_index, total_frames);
    }

    // Release every cached GPU texture before `offscreen` drops (cancel /
    // 正常終了の両方で実行)、 wgpu device shutdown がクリーンな texture store
    // を見るように。
    layers.release(&mut offscreen);

    if cancelled {
        return Err("export cancelled".to_string());
    }
    encoder.finish(cfg.audio_wav_path, cancel)?;

    on_progress(total_frames, total_frames);
    Ok(RenderStats {
        frames_written: total_frames,
        output_path: cfg.output_path.to_path_buf(),
    })
}

/// 書き出し窓の秒数を出力フレーム数にする (端数は 1 フレームに切り上げる)。
pub(crate) fn frame_count(window_seconds: f64, framerate: f32) -> u64 {
    (window_seconds * f64::from(framerate)).ceil().max(0.0) as u64
}

/// 動画に書くコマの数。音は、曲の後の響きが消えるまで続くので、絵は最後のコマを止めて音の終わりまで映す。止める絵は、最後の
/// コマのフェードとオートメーションを窓の終わりまで進めたもの (消えきる手前の薄い絵を止めない) で、1 度だけ描く。
/// 限界: Echo Trails の残像は、消えていく途中の絵のまま止まる (残像を消すと、フェードの無い絵からも残像が急に無くなる)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FramePlan {
    /// 描くコマ (書き出し窓の分)。
    pub body: u64,
    /// その後に、止めて映すコマ (2 つ目からは描き直さない、[`EncoderWorker::repeat_last`])。
    pub hold: u64,
    /// 書き出し窓の終わりの拍。
    end_beat: f64,
    framerate: f32,
}

impl FramePlan {
    /// `audio_wav` は動画に入れる音 (無ければ窓の分だけ)。
    pub(crate) fn new(window_seconds: f64, end_beat: f64, framerate: f32, audio_wav: Option<&Path>) -> Result<Self, String> {
        let body = frame_count(window_seconds, framerate);
        let plan = Self { body, hold: 0, end_beat, framerate };
        let Some(wav) = audio_wav.filter(|_| body > 0) else { return Ok(plan) };
        let reader = hound::WavReader::open(wav).map_err(|e| format!("open audio wav {}: {e}", wav.display()))?;
        // 窓の端をサンプルに丸めた分 (1 サンプル) だけでは延ばさない。
        let samples = reader.duration().saturating_sub(1);
        let sound = frame_count(f64::from(samples) / f64::from(reader.spec().sample_rate.max(1)), framerate);
        Ok(Self { hold: sound.saturating_sub(body), ..plan })
    }

    pub(crate) fn total(self) -> u64 {
        self.body + self.hold
    }

    /// 描くコマの数 (窓の分と、止めて映す絵の 1 コマ)。
    pub(crate) fn drawn(self) -> u64 {
        self.body + self.hold.min(1)
    }

    /// 描くコマ `frame` の、出力の先頭からの秒と、止めて映す絵なら窓の終わりの拍 (`VideoLayers::seek` に渡す)。
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn moment(self, frame: u64) -> (f64, Option<f64>) {
        let last = self.body.saturating_sub(1);
        (frame.min(last) as f64 / f64::from(self.framerate), (frame > last).then_some(self.end_beat))
    }
}

/// 映像の encode と mux を別スレッドで回す口 (in-process libav: NVENC H.264 + 任意で AAC → mp4、
/// docs/plan_video_export_libav.md)。フレーム N+1 の合成 / 読み戻しとフレーム N の encode を重ねる。
/// libav の encoder は `Send` でないので、作るのも持つのも worker 側で、呼び出し側は RGBA と音声を
/// 有界 channel で渡すだけ (encoder が遅れたら channel が背圧をかける)。
///
/// [`Self::finish`] まで行かずに捨てると中止: worker が encoder を閉じ終えるのを待ち、途中の mp4 を消す。待たずに
/// 切り離すと、続けて終了したときに NVENC を閉じる処理と `exit()` が重なり、プロセスが残る。
pub(crate) struct EncoderWorker {
    output: PathBuf,
    /// `None` = もう渡すものが無い。
    tx: Option<std::sync::mpsc::SyncSender<EncCmd>>,
    /// `None` = worker は終わった。
    handle: Option<std::thread::JoinHandle<Result<(), String>>>,
    complete: bool,
}

enum EncCmd {
    Video(Vec<u8>),
    /// 最後のコマをもう 1 コマ。
    RepeatVideo,
    Audio(Vec<f32>),
    Finish,
}

impl EncoderWorker {
    /// encoder を作って worker を起こす。`audio_wav` (PCM Float32) があれば AAC の spec をそこから取る
    /// (中身は [`Self::finish`] で流す)。`bitrates` = (映像, 音声) bps。
    pub(crate) fn spawn(
        output: &Path,
        (out_w, out_h): (u32, u32),
        framerate: f32,
        (video_bitrate, audio_bitrate): (u32, u32),
        audio_wav: Option<&Path>,
    ) -> Result<Self, String> {
        let audio_spec = audio_wav.map(|w| probe_audio_spec(w, audio_bitrate)).transpose()?;
        let (tx, rx) = std::sync::mpsc::sync_channel::<EncCmd>(3);
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let enc_output = output.to_path_buf();
        let handle = std::thread::spawn(move || -> Result<(), String> {
            let made = crate::libav_encoder::LibavEncoder::new(
                &enc_output,
                out_w,
                out_h,
                framerate,
                video_bitrate,
                audio_spec,
            );
            let _ = init_tx.send(made.as_ref().map(|_| ()).map_err(Clone::clone));
            run_encoder(made?, &rx)
        });
        // Surface a constructor failure (e.g. no usable encoder) before the loop.
        init_rx
            .recv()
            .map_err(|_| "encoder thread died during init".to_string())?
            .map_err(|e| format!("libav encoder init: {e}"))?;
        Ok(Self { output: output.to_path_buf(), tx: Some(tx), handle: Some(handle), complete: false })
    }

    /// 1 フレーム (RGBA8、行 stride `width * 4`) を渡す。worker が死んでいたら `false`
    /// (本当のエラーは [`Self::finish`] が返す)。
    pub(crate) fn push(&self, rgba: Vec<u8>) -> bool {
        self.send(EncCmd::Video(rgba))
    }

    /// 最後に渡したフレームを、もう 1 フレーム続ける。返り値は [`Self::push`] と同じ。
    pub(crate) fn repeat_last(&self) -> bool {
        self.send(EncCmd::RepeatVideo)
    }

    fn send(&self, cmd: EncCmd) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(cmd).is_ok())
    }

    /// 音声を流して trailer を書き、worker の終わりを待つ。音声を流す間も `cancel` を見る (長い曲では秒単位で
    /// かかるので、終了の待ちに収まるように)。
    pub(crate) fn finish(
        mut self,
        audio_wav: Option<&Path>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<(), String> {
        if let Some(wav) = audio_wav {
            self.push_wav_audio(wav, cancel)?;
        }
        self.send(EncCmd::Finish);
        self.close()?;
        self.complete = true;
        Ok(())
    }

    /// 書き出しの WAV (PCM Float32、interleaved) を少しずつ渡す。worker が死んでいたら途中でやめる
    /// (本当のエラーは [`Self::close`] が返す)。
    fn push_wav_audio(&self, wav_path: &Path, cancel: &std::sync::atomic::AtomicBool) -> Result<(), String> {
        const CHUNK: usize = 8192;
        let mut reader = hound::WavReader::open(wav_path)
            .map_err(|e| format!("reopen audio wav {}: {e}", wav_path.display()))?;
        let mut samples = reader.samples::<f32>();
        loop {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("export cancelled".to_string());
            }
            let chunk = samples
                .by_ref()
                .take(CHUNK)
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|e| format!("audio sample read: {e}"))?;
            if chunk.is_empty() || !self.send(EncCmd::Audio(chunk)) {
                return Ok(());
            }
        }
    }

    /// 渡すのをやめ、worker が encoder を閉じて終わるのを待つ。
    fn close(&mut self) -> Result<(), String> {
        self.tx = None;
        let Some(handle) = self.handle.take() else { return Ok(()) };
        handle
            .join()
            .map_err(|_| "encoder thread panicked".to_string())?
            .map_err(|e| format!("export encode: {e}"))
    }
}

impl Drop for EncoderWorker {
    fn drop(&mut self) {
        if !self.complete {
            let _ = self.close();
            let _ = std::fs::remove_file(&self.output);
        }
    }
}

/// encoder worker の本体: フレームと音声を encode し、Finish で trailer を書く。
/// Finish の前に channel が閉じたら中止で、trailer を書かずに encoder を捨てる。
fn run_encoder(
    mut encoder: crate::libav_encoder::LibavEncoder,
    rx: &std::sync::mpsc::Receiver<EncCmd>,
) -> Result<(), String> {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            EncCmd::Video(rgba) => encoder.push_video_rgba(&rgba)?,
            EncCmd::RepeatVideo => encoder.repeat_video()?,
            EncCmd::Audio(samples) => {
                encoder.push_audio_interleaved(&samples).map_err(|e| format!("push audio: {e}"))?;
            }
            EncCmd::Finish => return encoder.finish(),
        }
    }
    Ok(())
}

/// 書き出し WAV の spec を AAC の入力 spec にする (PCM Float32 だけを受ける)。
fn probe_audio_spec(wav_path: &Path, bitrate: u32) -> Result<crate::libav_encoder::AudioSpec, String> {
    let spec = hound::WavReader::open(wav_path)
        .map_err(|e| format!("open audio wav {}: {e}", wav_path.display()))?
        .spec();
    if spec.sample_format != hound::SampleFormat::Float || spec.bits_per_sample != 32 {
        return Err(format!(
            "audio wav must be PCM Float32 (got {:?} {}-bit)",
            spec.sample_format, spec.bits_per_sample
        ));
    }
    if spec.channels == 0 || spec.sample_rate == 0 {
        return Err(format!(
            "audio wav has invalid channels={} sample_rate={}",
            spec.channels, spec.sample_rate
        ));
    }
    Ok(crate::libav_encoder::AudioSpec {
        sample_rate: spec.sample_rate,
        channels: u32::from(spec.channels),
        bitrate,
    })
}

/// Returned by `render_mp4` so the caller can populate `status_message`
/// with a useful "wrote N frames to PATH" line.
#[derive(Debug, Clone)]
pub struct RenderStats {
    pub frames_written: u64,
    pub output_path: PathBuf,
}

/// 書き出す拍窓 `[start_beat, end_beat)` を解決する。output frame 0 が
/// `start_beat` に対応し、muxed audio WAV も同じ窓に trim 済みなので A/V が揃う。
///
/// `Some((s, e))` は user 指定 / ループ範囲 (レンジピッカーで確定した値) を
/// **そのまま** 使う。負値・非有限だけ弾いて順序を正すだけで、**`length_beats`
/// で clamp しない**。
///
/// これが r.md #32 の要点: ループ範囲は `length_beats` を超えられ (loop_end >
/// length_beats)、content 自体も `length_beats` 超に置ける。audio 書き出し
/// (`daw_audio` の `RenderWindow::resolve`) は `length_beats` で clamp せず raw な拍
/// 範囲を frame へ換算するので、ここで video だけ `length_beats` に clamp すると
/// **映像だけが短く切れて A/V 長が食い違う**。実例: loop `[8, 260]`・length
/// `64`・BPM 140 の曲で、旧実装は end を 64 に clamp して窓 `[8, 64]` = 56 拍 =
/// 24.0s の映像しか出さず、audio は raw `[8, 260]` = 252 拍 = 108s だった
/// (content は beat 260 まで在るのに映像が 24s で凍結)。
///
/// `None` は全曲 = `[0, song_end_beat)` (`common::timing::song_end_beat`)。
pub(crate) fn resolve_render_window(range_beats: Option<(f64, f64)>, song_end_beat: f64) -> (f64, f64) {
    // 負値・NaN/Inf を 0 に潰す (GUI も検証済みだが防御)。`f64::max` は
    // 非 NaN 側を返すので NaN.max(0.0) == 0.0。
    let sane = |b: f64| if b.is_finite() { b.max(0.0) } else { 0.0 };
    match range_beats {
        Some((s, e)) => {
            let (s, e) = (sane(s), sane(e));
            (s.min(e), s.max(e))
        }
        None => (0.0, sane(song_end_beat)),
    }
}

// 動画フレームの aspect-fit は `crate::group_compose::aspect_fit_norm`（normalized）に
// 統一 (Wave2 で per-track 合成 1 枚化、テストは group_compose 側)。

#[cfg(test)]
mod tests {
    use super::*;
    // 公開前整備: fixture 用 ffmpeg の解決とエンコーダ指定は `crate::test_ffmpeg` が SSoT。
    // 以前は 3 モジュールが同じ helper を各自に持ち、いずれも PATH の ffmpeg を探していた。
    use crate::test_ffmpeg::{locate_ffmpeg, skip_reason, H264_ENCODER};

    /// r.md #32 回帰: 書き出し窓は `length_beats` を超えるループ / 範囲もそのまま
    /// 尊重し、audio 側と同じ窓を返す。旧実装は end を `length_beats` に clamp して
    /// いたため、loop `[8, 260]`・length `64` の曲で映像だけ `[8, 64]` = 24s に
    /// truncate され、audio は `[8, 260]` = 108s と割れていた (映像が 24 秒で凍結)。
    #[test]
    fn render_window_honors_range_beyond_length_beats() {
        // r.md #32 の実データ: loop_end (260) > length_beats (64) を clamp しない。
        assert_eq!(
            resolve_render_window(Some((8.0, 260.0)), 64.0),
            (8.0, 260.0),
            "範囲は length_beats を超えても clamp せず尊重する"
        );
        // 全曲 (レンジピッカー「全曲」) は length_beats まで。
        assert_eq!(resolve_render_window(None, 64.0), (0.0, 64.0));
        // 逆順 (end < start) は昇順に正す。
        assert_eq!(resolve_render_window(Some((260.0, 8.0)), 64.0), (8.0, 260.0));
        // 負値は 0 へ、上限は clamp しない。
        assert_eq!(resolve_render_window(Some((-5.0, 100.0)), 64.0), (0.0, 100.0));
        // 非有限 (NaN/Inf) は 0 に潰して防御する。
        assert_eq!(resolve_render_window(Some((f64::NAN, 10.0)), 64.0), (0.0, 10.0));
        assert_eq!(
            resolve_render_window(Some((5.0, f64::INFINITY)), 64.0),
            (0.0, 5.0),
            "Inf は 0 に潰れ、順序正規化で (0, 5) になる"
        );
    }

    /// the export output dims/fps default to the project canvas, but
    /// a per-export override (export dialog) wins when set. This is the SSoT the
    /// render loop reads — project values stay untouched (ephemeral override).
    #[test]
    fn resolved_dims_use_override_else_project() {
        let song = Song {
            video_resolution: (1920, 1080),
            video_framerate: 30.0,
            ..Song::default()
        };
        let out = std::path::PathBuf::from("out.mp4");

        // No override → project canvas / project fps.
        let base = RenderConfig::new(&song, &out);
        assert_eq!(base.resolved_resolution(), (1920, 1080));
        assert_eq!(base.resolved_framerate(), 30.0);

        // Resolution override only → fps still falls back to project.
        let res_only = RenderConfig::new(&song, &out).with_output_resolution(Some((1280, 720)));
        assert_eq!(res_only.resolved_resolution(), (1280, 720));
        assert_eq!(res_only.resolved_framerate(), 30.0);

        // Both overridden (e.g. vertical 9:16 @ 60).
        let both = RenderConfig::new(&song, &out)
            .with_output_resolution(Some((1080, 1920)))
            .with_output_framerate(Some(60.0));
        assert_eq!(both.resolved_resolution(), (1080, 1920));
        assert_eq!(both.resolved_framerate(), 60.0);
    }

    /// Test helper: generate a `w x h` blue H.264 source mp4 via the `ffmpeg`
    /// CLI (1 second @ 30fps). Returns the written source path.
    fn gen_blue_source(
        ffmpeg: &std::path::Path,
        dir: &std::path::Path,
        w: u32,
        h: u32,
    ) -> std::path::PathBuf {
        let src_mp4 = dir.join("src.mp4");
        let lavfi = format!("color=c=blue:size={w}x{h}:duration=1:rate=30");
        let status = std::process::Command::new(ffmpeg)
            .args([
                "-f", "lavfi",
                "-i", &lavfi,
                "-c:v", H264_ENCODER,
                "-pix_fmt", "yuv420p",
                "-y",
                src_mp4.to_str().unwrap(),
            ])
            .stderr(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .status()
            .expect("ffmpeg run");
        assert!(status.success());
        src_mp4
    }

    /// Test helper: a 1-video-track song, 1 clip 4 beats @ 120 BPM (= 2 seconds),
    /// project canvas `(w, h)` @ 30fps, pointing at `src_mp4` (1s source → the
    /// second half renders the last-frame fallback, acceptable for smoke).
    fn build_one_video_song(src_mp4: std::path::PathBuf, w: u32, h: u32) -> Song {
        let mut song = Song {
            bpm: 120.0,
            length_beats: 4.0,
            video_resolution: (w, h),
            video_framerate: 30.0,
            ..Song::default()
        };
        let vsrc_id = song.alloc_video_source_id();
        song.media.video_sources.insert(
            vsrc_id,
            common::model::VideoSource {
                path: common::model::VideoSourcePath::Absolute(src_mp4),
                width: w,
                height: h,
                framerate: 30.0,
                duration_micros: 1_000_000,
                codec: "h264".into(),
                audio_source_id: None,
            },
        );
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            common::model::ClipContent::Video(common::model::VideoContent {
                events: vec![common::model::VideoEvent {
                    source_id: vsrc_id,
                    event_start_in_clip_beats: 0.0,
                    event_length_beats: 4.0,
                    source_start_micros: 0,
                    source_end_micros: 1_000_000,
                    ..common::model::VideoEvent::default()
                }],
            }),
        );
        let track_id = song.alloc_track_id();
        let mut track = crate::app::track_with(|t| {
            t.id = track_id;
            t.name = "V".into();
        });
        let clip_id = track.alloc_clip_id();
        track.clips.push(common::model::Clip {
            id: clip_id,
            start_beat: 0.0,
            length_beats: 4.0,
            content_id: cid,
            color: None,
            auto_lipsync: false,
            ..Default::default()
        });
        song.tracks.push(track);
        song
    }

    /// 音声を流している途中の中止も、完了させずに捨てたときも、encoder を閉じ終えてから戻り、途中の mp4 を残さない
    /// (NVENC を閉じている途中で終了すると、プロセスが残る)。
    #[test]
    fn an_unfinished_encoder_is_closed_and_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let (out, wav) = (dir.path().join("v.mp4"), dir.path().join("a.wav"));
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        for _ in 0..48_000 * 2 {
            writer.write_sample(0.0f32).unwrap();
        }
        writer.finalize().unwrap();
        let started = || {
            let encoder = EncoderWorker::spawn(&out, (640, 360), 30.0, (2_000_000, 192_000), Some(&wav));
            match encoder {
                Ok(encoder) => {
                    assert!(encoder.push(vec![0; 640 * 360 * 4]));
                    assert!(out.exists());
                    Some(encoder)
                }
                Err(e) => {
                    eprintln!("encoder unavailable ({e}); skipping");
                    None
                }
            }
        };
        let flag = std::sync::atomic::AtomicBool::new;

        let Some(encoder) = started() else { return };
        encoder.finish(Some(&wav), &flag(false)).unwrap();
        assert!(out.exists(), "最後まで書いたものは残す");

        let Some(encoder) = started() else { return };
        assert_eq!(encoder.finish(Some(&wav), &flag(true)), Err("export cancelled".to_string()));
        assert!(!out.exists());

        let Some(encoder) = started() else { return };
        drop(encoder);
        assert!(!out.exists());
    }

    /// End-to-end smoke: build a tiny project with one video track +
    /// one video clip pointing at an `ffmpeg`-generated source mp4,
    /// run `render_mp4`, and check the output exists + libav can re-read
    /// it (= the container + H.264 stream were finalized correctly).
    /// Audio is skipped (video-only mp4) to keep the test fast and
    /// avoid pulling AAC encode setup into the smoke.
    #[test]
    fn render_mp4_video_only_smoke() {
        let Some(ffmpeg) = locate_ffmpeg() else {
            eprintln!("{}", skip_reason("render_mp4"));
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let out_mp4 = dir.path().join("out.mp4");
        let src_mp4 = gen_blue_source(&ffmpeg, dir.path(), 320, 240);
        let song = build_one_video_song(src_mp4, 320, 240);

        let cfg = RenderConfig::new(&song, &out_mp4);
        let stats = match render_mp4(&cfg) {
            Ok(s) => s,
            Err(e) => {
                // The libav/NVENC backend needs an NVENC-capable GPU or a
                // software H.264 encoder; both may be absent. Skip rather than
                // fail when the encoder can't initialize.
                eprintln!("render_mp4_video_only_smoke: encoder unavailable ({e}); skipping");
                return;
            }
        };
        assert!(out_mp4.exists(), "output mp4 should exist");
        // 2 seconds @ 30fps = 60 frames (ceil rounding).
        assert!(
            stats.frames_written >= 58 && stats.frames_written <= 62,
            "frame count near 60, got {}",
            stats.frames_written
        );

        // Verify the file is a valid mp4 that libav can open + read
        // metadata back from. Re-uses the existing extract_metadata
        // path so we get the width / height / codec round-trip in
        // one call.
        let md = crate::import_video::extract_metadata(&out_mp4)
            .expect("output mp4 should be readable");
        assert_eq!(md.width, 320);
        assert_eq!(md.height, 240);
        assert_eq!(md.codec, "h264");
    }

    /// r.md #32 end-to-end: 書き出し範囲が `length_beats` を超えても、render loop は
    /// **範囲全体** ぶんの frame を実 encode する。旧実装は end を `length_beats` に
    /// clamp して映像を半分に truncate していた (loop が length_beats を超える実
    /// プロジェクトで映像だけ途中で凍結し、audio と長さが割れた)。
    #[test]
    fn render_mp4_range_past_length_beats_renders_full_range() {
        let Some(ffmpeg) = locate_ffmpeg() else {
            eprintln!("{}", skip_reason("render_mp4"));
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let out_mp4 = dir.path().join("out.mp4");
        let src_mp4 = gen_blue_source(&ffmpeg, dir.path(), 320, 240);
        // length_beats = 4 (= 2s @120bpm) の曲を、範囲 [0, 8] = 4s で書き出す。
        let song = build_one_video_song(src_mp4, 320, 240);
        assert_eq!(song.length_beats, 4.0, "fixture の length_beats は 4");

        let cfg = RenderConfig::new(&song, &out_mp4).with_range_beats(Some((0.0, 8.0)));
        let stats = match render_mp4(&cfg) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("range smoke: encoder unavailable ({e}); skipping");
                return;
            }
        };
        // 8 beats @120bpm = 4s、@30fps = 120 frames。旧 clamp なら end=4 → 2s → 60
        // frames に truncate されていた。
        assert!(
            stats.frames_written >= 118 && stats.frames_written <= 122,
            "range [0,8] は length_beats(4) を超えても ~120 frames (4s) 出す (旧: 60), got {}",
            stats.frames_written
        );
    }

    /// the per-export output resolution + fps override must propagate
    /// all the way through the OffscreenRenderer + encoder into the actual mp4 —
    /// output dimensions equal the override (1280x720), NOT the project canvas
    /// (320x240), and the higher fps (60) yields ~double the frame count. This is
    /// the end-to-end proof that "書き出し時だけ指定" works (project untouched).
    #[test]
    fn render_mp4_honors_output_resolution_and_fps_override() {
        let Some(ffmpeg) = locate_ffmpeg() else {
            eprintln!("{}", skip_reason("render_mp4"));
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let out_mp4 = dir.path().join("out.mp4");
        let src_mp4 = gen_blue_source(&ffmpeg, dir.path(), 320, 240);
        // Project canvas is 320x240 @ 30; the export overrides to 1280x720 @ 60.
        let song = build_one_video_song(src_mp4, 320, 240);

        let cfg = RenderConfig::new(&song, &out_mp4)
            .with_output_resolution(Some((1280, 720)))
            .with_output_framerate(Some(60.0));
        let stats = match render_mp4(&cfg) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("override smoke: encoder unavailable ({e}); skipping");
                return;
            }
        };
        assert!(out_mp4.exists(), "output mp4 should exist");
        // 2 seconds @ 60fps = 120 frames (ceil rounding).
        assert!(
            stats.frames_written >= 118 && stats.frames_written <= 122,
            "frame count near 120 (60fps override), got {}",
            stats.frames_written
        );
        let md = crate::import_video::extract_metadata(&out_mp4)
            .expect("output mp4 should be readable");
        assert_eq!(md.width, 1280, "output width = override, not project canvas");
        assert_eq!(md.height, 720, "output height = override, not project canvas");
        assert_eq!(md.codec, "h264");
    }

    /// 32x24 の画像 `path` を全面に映す、120 BPM・4 拍 (2 秒) の曲。
    fn image_song(path: PathBuf, format: &str) -> Song {
        let mut song = Song {
            bpm: 120.0,
            length_beats: 4.0,
            video_resolution: (320, 240),
            video_framerate: 30.0,
            ..Song::default()
        };
        let src_id = song.alloc_image_source_id();
        song.media.image_sources.insert(
            src_id,
            common::model::ImageSource {
                path: common::model::ImageSourcePath::Absolute(path),
                name: "image".into(),
                width: 32,
                height: 24,
                format: format.into(),
            },
        );
        let cid = song.alloc_content(
            common::model::ClipContent::Image(common::model::ImageContent {
                events: vec![common::model::ImageEvent {
                    source_id: src_id,
                    event_length_beats: 4.0,
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                    opacity: 1.0,
                    ..common::model::ImageEvent::default()
                }],
            }),
            String::new(),
        );
        let track_id = song.alloc_track_id();
        let mut track = crate::app::track_with(|t| t.id = track_id);
        let clip_id = track.alloc_clip_id();
        track.clips.push(common::model::Clip {
            id: clip_id,
            start_beat: 0.0,
            length_beats: 4.0,
            content_id: cid,
            ..Default::default()
        });
        song.tracks.push(track);
        song
    }

    /// アニメーション GIF (赤 0.5s → 青 0.5s) を置いた曲を書き出し、出来た mp4 を
    /// 読み戻して「前半は赤、後半は青、2 周目でまた赤」を確かめる。decode → フレームごとの
    /// texture → 経過秒でのフレーム選択 → 合成 → encode の全経路を通す。
    #[test]
    fn render_mp4_animated_gif_switches_frames() {
        use image::codecs::gif::{GifEncoder, Repeat};
        use image::{Delay, Frame, Rgba, RgbaImage};
        let dir = tempfile::tempdir().unwrap();
        let gif = dir.path().join("anim.gif");
        {
            let mut enc = GifEncoder::new(std::fs::File::create(&gif).unwrap());
            enc.set_repeat(Repeat::Infinite).unwrap();
            for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                let img = RgbaImage::from_pixel(32, 24, Rgba(color));
                let delay = Delay::from_numer_denom_ms(500, 1);
                enc.encode_frame(Frame::from_parts(img, 0, 0, delay)).unwrap();
            }
        }
        // 2 秒なので GIF は 2 周。
        let song = image_song(gif, "Gif");
        let out_mp4 = dir.path().join("out.mp4");
        if let Err(e) = render_mp4(&RenderConfig::new(&song, &out_mp4)) {
            eprintln!("animated gif export: encoder unavailable ({e}); skipping");
            return;
        }
        let mut dec = crate::libav_decoder::LibavVideoDecoder::new();
        // (秒, 赤が勝つか)
        for (secs, want_red) in [(0.25, true), (0.75, false), (1.25, true), (1.75, false)] {
            let f = dec
                .decode_at(1, &out_mp4, (secs * 1_000_000.0) as u64)
                .expect("decode output");
            let i = ((f.height / 2 * f.width + f.width / 2) * 4) as usize;
            let (b, r) = (f.bgra[i], f.bgra[i + 2]);
            assert_eq!(r > b, want_red, "t={secs}s center pixel r={r} b={b}");
        }
    }

    /// 無音の WAV (ステレオ Float32、48 kHz、`samples` サンプル)。
    fn write_wav(path: &Path, samples: u32) {
        let spec = hound::WavSpec { channels: 2, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
        let mut wav = hound::WavWriter::create(path, spec).unwrap();
        for _ in 0..samples * 2 {
            wav.write_sample(0.0f32).unwrap();
        }
        wav.finalize().unwrap();
    }

    /// mp4 の全コマ (gray) と、映像・音声それぞれの長さ (秒)。
    fn read_back(ffmpeg: &Path, mp4: &Path, (w, h): (usize, usize)) -> (Vec<Vec<u8>>, f64, f64) {
        let run = |args: &[&str]| {
            let out = std::process::Command::new(ffmpeg).args(["-v", "error", "-i"]).arg(mp4).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            out.stdout
        };
        let gray = run(&["-map", "0:v", "-f", "rawvideo", "-pix_fmt", "gray", "-"]);
        let pcm = run(&["-map", "0:a", "-f", "f32le", "-ac", "1", "-ar", "48000", "-"]);
        let frames: Vec<Vec<u8>> = gray.chunks_exact(w * h).map(<[u8]>::to_vec).collect();
        let video_secs = frames.len() as f64 / 30.0;
        (frames, video_secs, pcm.len() as f64 / 4.0 / 48_000.0)
    }

    /// 動画は音の終わりまで続き、窓の後は最後のコマのまま止まる。音が窓ちょうどなら延ばさない。
    #[test]
    fn the_last_frame_holds_until_the_sound_ends() {
        let Some(ffmpeg) = locate_ffmpeg() else {
            eprintln!("{}", skip_reason("render_mp4"));
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let (src, wav, out) = (dir.path().join("src.mp4"), dir.path().join("a.wav"), dir.path().join("out.mp4"));
        // 毎コマ変わる絵。
        let made = std::process::Command::new(&ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x240:duration=4:rate=30", "-c:v", H264_ENCODER])
            .args(["-pix_fmt", "yuv420p", "-y"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(made.success());
        let mut song = build_one_video_song(src, 320, 240);
        song.media.video_sources.values_mut().for_each(|s| s.duration_micros = 4_000_000);
        for content in song.clip_contents.values_mut() {
            if let common::model::ClipContent::Video(v) = content {
                v.events[0].source_end_micros = 4_000_000;
            }
        }
        // (範囲, 音のサンプル数, 描くコマ, 止めるコマ)。窓は 60 と 30 コマ。
        for (range, samples, body, hold) in [
            (None, 96_000 + 63_000, 60, 40),
            (None, 96_000, 60, 0),
            (None, 96_001, 60, 0),
            (Some((1.0, 3.0)), 48_000 + 24_000, 30, 15),
        ] {
            write_wav(&wav, samples);
            let mut seen = Vec::new();
            let cfg = RenderConfig::new(&song, &out).with_range_beats(range).with_audio_wav(Some(&wav));
            let stats = match render_mp4_cancellable(&cfg, &false.into(), &mut |done, total| seen.push((done, total))) {
                Ok(stats) => stats,
                Err(e) => {
                    eprintln!("hold: encoder unavailable ({e}); skipping");
                    return;
                }
            };
            let what = format!("{range:?} {samples}");
            assert_eq!(stats.frames_written, body + hold, "{what}");
            assert!(seen.iter().map(|s| s.0).eq(0..=body + hold), "{what}: 進捗は 1 コマずつ {seen:?}");
            assert!(seen.iter().all(|s| s.1 == body + hold), "{what}: 進捗の分母");

            let (frames, video, audio) = read_back(&ffmpeg, &out, (320, 240));
            assert_eq!(frames.len() as u64, body + hold, "{what}");
            assert!((video - audio).abs() <= 1.0 / 30.0, "{what}: 絵 {video} 秒、音 {audio} 秒");
            let last = &frames[body as usize - 1];
            let far = |a: &[u8], b: &[u8]| a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 24).count();
            assert!(far(&frames[body as usize - 5], last) > 50, "{what}: 前提: 絵は動いている");
            for (i, held) in frames.iter().enumerate().skip(body as usize) {
                assert_eq!(far(held, last), 0, "{what}: コマ {i} は本体の最後のコマのまま");
            }
        }

        // 消えきる手前の絵を止めない。
        let mut faded = song.clone();
        for content in faded.clip_contents.values_mut() {
            if let common::model::ClipContent::Video(v) = content {
                v.events[0].fade_out_beats = 2.0;
            }
        }
        write_wav(&wav, 96_000 + 24_000);
        render_mp4_cancellable(&RenderConfig::new(&faded, &out).with_audio_wav(Some(&wav)), &false.into(), &mut |_, _| {}).unwrap();
        let (frames, ..) = read_back(&ffmpeg, &out, (320, 240));
        let brightest = |f: &[u8]| f.iter().copied().max().unwrap_or(0);
        assert_eq!(frames.len(), 75);
        assert!(brightest(&frames[59]) > 30, "前提: 描いた最後のコマには薄く残る");
        assert!(frames[60..].iter().all(|f| brightest(f) < 20), "止めた絵は真っ黒: {}", brightest(&frames[60]));

        // 変調で消える絵も、終わりちょうどに次の周の頭へ戻った値を拾わない。
        let white = dir.path().join("white.png");
        image::RgbaImage::from_pixel(32, 24, image::Rgba([255; 4])).save(&white).unwrap();
        let mut modulated = image_song(white, "Png");
        for content in modulated.clip_contents.values_mut() {
            if let common::model::ClipContent::Image(i) = content {
                i.events[0].opacity = 0.0;
            }
        }
        let opacity = common::model::AutomationTarget::ImageBuiltin(common::model::ImageBuiltinParam::Opacity);
        modulated.tracks[0].mod_routings.push(common::model::ModRouting {
            id: 1,
            target: opacity,
            source_id: 7,
            depth: 1.0,
            polarity: common::model::Polarity::Unipolar,
            enabled: true,
        });
        let mut baked = common::mod_sidecar::ModEnvSidecar::new(vec![7]);
        [(0.0, 1.0), (3.98, 0.0), (4.0, 1.0)].iter().for_each(|&(beat, v)| baked.push(beat, &[v]));
        baked.write(&common::mod_sidecar::ModEnvSidecar::sidecar_path(&wav)).unwrap();
        render_mp4_cancellable(&RenderConfig::new(&modulated, &out).with_audio_wav(Some(&wav)), &false.into(), &mut |_, _| {}).unwrap();
        let (frames, ..) = read_back(&ffmpeg, &out, (320, 240));
        assert!(brightest(&frames[59]) > 200, "前提: 描いた最後のコマには映る");
        assert!(frames[60..].iter().all(|f| brightest(f) < 20), "止めた絵は消えたまま: {}", brightest(&frames[60]));

        // 止めている間の中止も効き、途中のファイルを残さない。
        write_wav(&wav, 96_000 * 5);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let cfg = RenderConfig::new(&song, &out).with_audio_wav(Some(&wav));
        let stopped = render_mp4_cancellable(&cfg, &cancel, &mut |done, _| cancel.store(done >= 70, std::sync::atomic::Ordering::Relaxed));
        assert_eq!(stopped.err().as_deref(), Some("export cancelled"));
        assert!(!out.exists());
    }
}
