//! DAW の画面ごと動画に書き出す (`docs/plan_daw_screen_mv.md` P3)。
//!
//! 本体の窓の `Renderer` で、UI をプロジェクト解像度で組み直して 1 フレームずつ描き、映像トラックの絵
//! ([`VideoLayers`]、MP4 書き出しと同じ口) を上に重ねて読み戻し、encoder へ流す。UI を組むのには
//! `AppData` が要るので main thread で回す (1 回の窓のフレームで [`FRAME_BUDGET`] だけ進める)。
//! 窓の renderer を使うのは、UI が窓の device に上げた texture (サムネイル等) をそのまま描けるから。
//!
//! 画面の状態は書き出しを始めたときのまま (書き出し中は進捗の modal が操作を止める)。動くのは
//! 再生位置と、追従スクロール (`follow_playhead`) が動かすスクロールだけ。書き出し用の
//! [`UiHost`] は窓のものと別に持つ (widget の状態を窓と混ぜない)。書き出し中の窓には、いま書いた
//! フレームの縮小と進捗の modal だけを描く ([`ScreenExport::draw_window`])。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::model::Song;
use common::protocol::ProjectKey;
use daw_ui_core::{FrameInput, UiHost};
use daw_ui_platform::{PhysicalSize, WinitWindow};
use daw_ui_renderer::{Primitive, Rect, RectCommand, Renderer, Scene, TextureHandle, TexturedQuad};

use crate::app::{AppData, AppEvent};
use crate::export_layers::VideoLayers;
use crate::render_video::EncoderWorker;
use crate::state::transport::ScreenExportRequest;

/// 窓の 1 フレームで書き出しに使う時間。超えたら窓を 1 回描いて (進捗とキャンセルを生かして) 続ける。
const FRAME_BUDGET: Duration = Duration::from_millis(60);

/// 書き出し 1 回分の状態。
pub(super) struct ScreenExport {
    project: ProjectKey,
    ui: UiHost<AppData>,
    scene: Scene,
    video_scene: Scene,
    layers: VideoLayers,
    encoder: Option<EncoderWorker>,
    song: Song,
    project_dir: Option<PathBuf>,
    output: PathBuf,
    audio_wav: Option<PathBuf>,
    out: (u32, u32),
    framerate: f32,
    total_frames: u64,
    next_frame: u64,
    /// 窓に出す、最後に書いたフレーム。
    last_frame: Option<TextureHandle>,
    /// 書き出しの前の再生位置 / 再生中か / アレンジの横スクロール (終わったら戻す)。
    saved: (Option<f64>, bool, f64),
}

impl ScreenExport {
    fn start(
        app: &mut AppData,
        renderer: &mut Renderer<WinitWindow>,
        req: ScreenExportRequest,
    ) -> Result<Self, String> {
        let out = req.opts.resolution;
        let framerate = req.opts.framerate;
        if out.0 == 0 || out.1 == 0 || framerate <= 0.0 {
            return Err(format!("invalid export size {}x{} @ {framerate}", out.0, out.1));
        }
        let song = app.cur.song_doc.song().clone();
        let project_dir = app.cur.song_doc.file_path.as_ref().and_then(|p| p.parent().map(PathBuf::from));
        let (start_beat, end_beat) = crate::render_video::resolve_render_window(
            req.range_beats,
            common::timing::song_end_beat(&song),
        );
        let encoder = EncoderWorker::spawn(
            &req.path,
            out,
            framerate,
            (crate::render_video::DEFAULT_VIDEO_BITRATE, crate::render_video::DEFAULT_AUDIO_BITRATE),
            req.audio_wav.as_deref(),
        )?;
        let layers = VideoLayers::new(&song, project_dir.as_deref(), req.audio_wav.as_deref(), start_beat, renderer);
        let total_frames = crate::render_video::frame_count(layers.window_seconds(end_beat), framerate);
        let mut ui = UiHost::<AppData>::no_redraw();
        ui.set_control_font_size(crate::theme::CONTROL_FONT_PX);
        let t = &app.cur.transport;
        let saved = (t.playhead_beat, t.is_playing, app.cur.view.arrange_scroll_beat);
        tracing::info!(out_w = out.0, out_h = out.1, total_frames, start_beat, end_beat, "screen export: start");
        Ok(Self {
            project: req.project,
            ui,
            scene: Scene::new(),
            video_scene: Scene::new(),
            layers,
            encoder: Some(encoder),
            song,
            project_dir,
            output: req.path,
            audio_wav: req.audio_wav,
            out,
            framerate,
            total_frames,
            next_frame: 0,
            last_frame: None,
            saved,
        })
    }

    /// 1 フレームを描いて encoder へ渡す。
    fn render_one(&mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) -> Result<(), String> {
        let secs = self.next_frame as f64 / f64::from(self.framerate);
        let beat = self.layers.beat_at(secs);
        // 再生中のように見せる: 再生位置を置き、追従スクロールを効かせる (`follow_playhead` は再生中だけ動く)。
        app.cur.transport.playhead_beat = Some(beat);
        app.cur.transport.is_playing = true;
        app.follow_playhead();
        let size = PhysicalSize { width: self.out.0, height: self.out.1 };
        self.ui.set_palette(app.theme.core.clone());
        self.scene.clear();
        app.ui_ephemeral.capturing_screen = true;
        self.ui.frame_with_fonts(app, &mut self.scene, size, FrameInput::default(), renderer.font_system_mut(), |app, ui| {
            crate::view::root::build_root(app, ui, size);
        });
        app.ui_ephemeral.capturing_screen = false;
        // 合成先は透明で clear されるので、窓の背景色 (panel の隙間の色) を一番下に敷く。
        let full = Rect::new(0.0, 0.0, self.out.0 as f32, self.out.1 as f32);
        self.scene
            .primitives
            .insert(0, Primitive::Rect(RectCommand::uniform_radius(full, app.theme.core.window_bg, 0.0)));
        // 映像トラックの絵を UI の上に重ねる (マスター映像チェーンは映像だけに掛かる)。
        self.video_scene.clear();
        self.layers
            .push_frame(&self.song, self.project_dir.as_deref(), renderer, secs, self.out, &mut self.video_scene);
        self.scene.primitives.append(&mut self.video_scene.primitives);
        let frame = renderer
            .composite_scene_to_texture(&self.scene, self.out.0, self.out.1)
            .map_err(|e| format!("frame {}: {e}", self.next_frame))?;
        let rgba = renderer.read_texture_rgba(frame).map_err(|e| format!("frame {}: {e}", self.next_frame))?;
        self.last_frame = Some(frame);
        if !self.encoder.as_ref().is_some_and(|e| e.push(rgba)) {
            return Err("encoder が止まりました".into());
        }
        self.next_frame += 1;
        Ok(())
    }

    /// 書き出しの後片付け: 画面の状態を戻し、texture を捨て、encoder を閉じる (trailer と音声は別スレッドで
    /// 書き、終わったら `ExportFinished` を送る)。`result` が `Err` なら途中の mp4 を消す。
    fn finish(mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>, result: Result<(), String>) {
        let (playhead, playing, scroll) = self.saved;
        app.cur.transport.playhead_beat = playhead;
        app.cur.transport.is_playing = playing;
        app.cur.view.arrange_scroll_beat = scroll;
        self.layers.release(renderer);
        let Some(encoder) = self.encoder.take() else { return };
        let (project, output, wav) = (self.project, self.output, self.audio_wav);
        let proxy = app.ipc.event_proxy.clone();
        let frames = self.total_frames;
        std::thread::spawn(move || {
            let result = match result {
                Ok(()) => encoder.finish(wav.as_deref()).map(|()| output),
                Err(e) => {
                    encoder.cancel(&output);
                    Err(e)
                }
            };
            tracing::info!(frames, ok = result.is_ok(), "screen export: finished");
            proxy.send(AppEvent::ExportFinished { project, result });
        });
    }

    /// GPU が失われた: 旧 device の texture を (作り直す前に) 捨てて、書き出しを失敗で終える
    /// (作り直した後に続けると、旧 device の handle が新しい texture と取り違えられる)。
    pub(super) fn abort_gpu_lost(self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) {
        tracing::warn!(done = self.next_frame, total = self.total_frames, "screen export: GPU lost");
        self.finish(app, renderer, Err("GPU が失われたため画面の書き出しを中止しました".to_string()));
    }

    /// 書き出し中の窓: いま書いたフレームを窓に合わせて縮小して敷く (進捗の modal はこの上に UI が描く)。
    pub(super) fn draw_window_backdrop(&self, scene: &mut Scene, screen: PhysicalSize) {
        let Some(texture) = self.last_frame else { return };
        let (x, y, w, h) = crate::video_compositor::aspect_fit_rect(
            (screen.width as f32, screen.height as f32),
            (self.out.0 as f32, self.out.1 as f32),
        );
        scene.primitives.insert(
            0,
            Primitive::Texture(TexturedQuad::new(Rect::new(x, y, w, h), texture)),
        );
    }
}

/// 窓の 1 フレームごとに呼ぶ: 要求が来ていれば始め、走っていれば [`FRAME_BUDGET`] だけ進め、終わったら畳む。
pub(super) fn drive(slot: &mut Option<ScreenExport>, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) {
    if slot.is_none() {
        let Some(req) = app.cur.transport.screen_export_request.take() else { return };
        let project = req.project;
        match ScreenExport::start(app, renderer, req) {
            Ok(ex) => *slot = Some(ex),
            Err(e) => {
                app.handle_event(AppEvent::ExportFinished { project, result: Err(e) });
                return;
            }
        }
    }
    let Some(ex) = slot.as_mut() else { return };
    // 書き出し中にタブが替わったら (操作は modal が止めているが念のため) 中止する。
    let outcome = if app.pk() != ex.project {
        Some(Err("書き出し中にプロジェクトが切り替わりました".to_string()))
    } else if app.cur.transport.export_cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
        Some(Err("export cancelled".to_string()))
    } else {
        let started = Instant::now();
        let mut outcome = None;
        while outcome.is_none() && started.elapsed() < FRAME_BUDGET {
            if ex.next_frame >= ex.total_frames {
                outcome = Some(Ok(()));
            } else if let Err(e) = ex.render_one(app, renderer) {
                outcome = Some(Err(e));
            }
        }
        // 進捗。表示は書き出し前の状態に戻してから (ここで戻さないと窓の追従などがずれる)。
        app.handle_event(AppEvent::ExportProgress { project: ex.project, done: ex.next_frame, total: ex.total_frames });
        outcome
    };
    let (playhead, playing, _) = ex.saved;
    app.cur.transport.playhead_beat = playhead;
    app.cur.transport.is_playing = playing;
    if let Some(result) = outcome
        && let Some(ex) = slot.take()
    {
        ex.finish(app, renderer, result);
    }
}
