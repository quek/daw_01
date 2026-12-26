//! DAW の画面ごと動画に書き出す (`docs/plan_daw_screen_mv.md` P3)。
//!
//! 本体の窓の `Renderer` で、UI をプロジェクト解像度で組み直して 1 フレームずつ描き、映像トラックの絵
//! ([`VideoLayers`]、MP4 書き出しと同じ口) を上に重ねて読み戻し、encoder へ流す。UI を組むのには
//! `AppData` が要るので main thread で回す (event loop の 1 周で [`FRAME_BUDGET`] だけ進める)。窓のフレームに
//! 相乗りしない: フォーカスが無い (省電力) / 窓が隠れている (compositor が描かせない) 間も同じ速さで進む。
//! 窓の renderer を使うのは、UI が窓の device に上げた texture (サムネイル等) をそのまま描けるから。
//!
//! カメラのショット (`Song.camera`) があれば、その時刻のショットを画面に当てる (§5.3)。無ければ画面の状態は書き出しを
//! 始めたときのまま (書き出し中は進捗の modal が操作を止める) で、動くのは再生位置と追従スクロール
//! (`follow_playhead`) だけ。始めたときの画面は `ScreenExport::screen` に採り、終わったら戻す。書き出し用の
//! [`UiHost`] は窓のものと別に持つ (widget の状態を窓と混ぜない)。書き出し中の窓には、いま書いた
//! フレームの縮小と進捗の modal だけを描く ([`ScreenExport::draw_window`])。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::model::Song;
use common::protocol::{DeviceAddr, ProjectKey};
use daw_ui_core::{FrameInput, UiHost};
use daw_ui_platform::{PhysicalSize, WindowBackend, WinitWindow};
use daw_ui_renderer::{Primitive, Rect, RectCommand, Renderer, Scene, TextureHandle, TexturedQuad};

use winit::event_loop::{ActiveEventLoop, ControlFlow};

use super::Runner;
use crate::app::{AppData, AppEvent};
use crate::editor_reel::ReelPlayer;
use crate::export_layers::{ReadyImages, VideoLayers};
use crate::video_compositor::VideoCompositor;
use crate::render_video::EncoderWorker;
use crate::handler::camera::MAX_SETTLE_FRAMES;
use crate::state::camera::WholeScreen;
use crate::state::transport::ScreenExportRequest;

/// event loop の 1 周で書き出しに使う時間。超えたら event を捌いて窓を描き (進捗とキャンセルを生かして) 続ける。
const FRAME_BUDGET: Duration = Duration::from_millis(60);

/// 書き出し 1 回分の状態。
pub(super) struct ScreenExport {
    project: ProjectKey,
    ui: UiHost<AppData>,
    scene: Scene,
    video_scene: Scene,
    layers: VideoLayers,
    /// 映るプラグインエディタの絵。
    editors: ReelPlayer,
    /// ショットを当てたときの、その絵の大きさ (位置が大きさに依る)。
    editor_sizes: BTreeMap<DeviceAddr, (u32, u32)>,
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
    /// いま画面に当てているショット (`Shot::id`)。外側の `None` = まだ 1 コマも描いていない。
    shot: Option<Option<u32>>,
    /// 書き出しの前の再生位置 / 再生中か (終わったら戻す)。
    saved: (Option<f64>, bool),
    /// 書き出しの前の画面 (終わったら戻す)。
    screen: WholeScreen,
    /// 始めたときの文書 (`SongDoc::id_session`)。書き出し中に曲が差し替わったのを見分ける。
    document: u64,
}

impl ScreenExport {
    fn start(
        app: &mut AppData,
        renderer: &mut Renderer<WinitWindow>,
        overlay: Option<&VideoCompositor>,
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
        let ready = ReadyImages {
            whole: overlay.map(|c| c.share_images(renderer)).unwrap_or_default(),
            first: app.cur.peph.image_texture_cache.clone(),
        };
        let layers =
            VideoLayers::new(&song, project_dir.as_deref(), req.audio_wav.as_deref(), start_beat, ready, renderer);
        let total_frames = crate::render_video::frame_count(layers.window_seconds(end_beat), framerate);
        let mut ui = UiHost::<AppData>::no_redraw();
        ui.set_control_font_size(crate::theme::CONTROL_FONT_PX);
        let t = &app.cur.transport;
        let saved = (t.playhead_beat, t.is_playing);
        let screen = app.begin_screen_capture();
        tracing::info!(out_w = out.0, out_h = out.1, total_frames, start_beat, end_beat, "screen export: start");
        Ok(Self {
            project: req.project,
            ui,
            scene: Scene::new(),
            video_scene: Scene::new(),
            layers,
            editors: ReelPlayer::new(req.reel),
            editor_sizes: BTreeMap::new(),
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
            shot: None,
            saved,
            screen,
            document: app.cur.song_doc.id_session(),
        })
    }

    /// 1 フレームを描いて encoder へ渡す。
    fn render_one(&mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) -> Result<(), String> {
        // 窓が隠れていると `render` (合成先の区切り) が来ない。1 コマごとに区切らないと VRAM を使い切る。
        renderer.end_composite_cycle();
        let secs = self.next_frame as f64 / f64::from(self.framerate);
        let beat = self.layers.beat_at(secs);
        // 再生中のように見せる: 再生位置を置き、追従スクロールを効かせる (`follow_playhead` は再生中だけ動く)。
        app.cur.transport.playhead_beat = Some(beat);
        app.cur.transport.is_playing = true;
        // 画面に出している絵ではなく、音と一緒に撮った絵を映す。
        app.ui_ephemeral.editor_panels = self.editors.at(self.next_frame, renderer)?;
        let id = self.song.camera.shot_at(beat).map(|s| s.id);
        let sizes = app.ui_ephemeral.editor_panels.iter().map(|(d, p)| (*d, p.picture.size)).collect();
        if self.shot != Some(id) || self.editor_sizes != sizes {
            self.settle(app, renderer, beat);
            (self.shot, self.editor_sizes) = (Some(id), sizes);
        }
        self.place(app, beat);
        self.build_ui(app, renderer);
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

    /// 書き出しの解像度で UI を組む (`self.scene` に積む)。
    fn build_ui(&mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) {
        let size = PhysicalSize { width: self.out.0, height: self.out.1 };
        self.ui.set_palette(app.theme.core.clone());
        self.scene.clear();
        app.ui_ephemeral.capturing_screen = true;
        app.ui_ephemeral.screen_size = (size.width as f32, size.height as f32);
        self.ui.frame_with_fonts(app, &mut self.scene, size, FrameInput::default(), renderer.font_system_mut(), |app, ui| {
            crate::view::root::build_root(app, ui, size);
        });
        app.ui_ephemeral.capturing_screen = false;
    }

    /// 時刻 `beat` の横の位置を置く: ショットがあればその方式、無ければ手元の追従スクロール。
    fn place(&self, app: &mut AppData, beat: f64) {
        match self.song.camera.shot_at(beat) {
            Some(shot) => app.place_shot(shot, beat),
            None => app.follow_playhead(),
        }
    }

    /// 1 コマ目とカットの直後: ショットを当て、前のフレームの寸法に依る値が動かなくなるまでフレームを捨てる
    /// (しないと、カットの最初の数コマに途中の配置が映る)。
    fn settle(&mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>, beat: f64) {
        let mut before = None;
        for _ in 0..MAX_SETTLE_FRAMES {
            if let Some(shot) = self.song.camera.shot_at(beat) {
                app.apply_shot_look(shot);
            }
            self.place(app, beat);
            self.build_ui(app, renderer);
            let now = app.layout_probe();
            if before.as_ref() == Some(&now) {
                return;
            }
            before = Some(now);
        }
        tracing::warn!(beat, "screen export: 画面の寸法が落ち着かないまま書き出します");
    }

    /// 書き出しの後片付け: 画面の状態を戻し、texture を捨て、encoder を閉じる (trailer と音声は別スレッドで
    /// 書き、終わったら `ExportFinished` を送る)。`result` が `Err` なら途中の mp4 を消す。
    fn finish(mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>, result: Result<(), String>) {
        // タブが替わっていても、書き出しを始めたタブへ戻す (再生位置は `drive` が 1 周ごとに戻している)。
        // 曲が差し替わっていれば、見方は差し替えが新しい曲のものにしているので触らない。
        let (screen, document) = (self.screen, self.document);
        app.with_project(self.project, |app| {
            if app.cur.song_doc.id_session() == document {
                app.end_screen_capture(screen);
            }
        });
        self.layers.release(renderer);
        self.editors.release(renderer);
        let Some(encoder) = self.encoder.take() else { return };
        let (project, output, wav) = (self.project, self.output, self.audio_wav);
        let proxy = app.ipc.event_proxy.clone();
        let frames = self.total_frames;
        let editors = self.editors;
        std::thread::spawn(move || {
            // 撮った絵の一時フォルダを消すのは、枚数しだいで長くかかる。
            drop(editors);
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
        self.finish(app, renderer, Err("GPU が使えなくなった (メモリ不足など) ため、画面の書き出しを中止しました".to_string()));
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

impl Runner {
    /// 画面の書き出しを進める (`about_to_wait` = event loop の 1 周ごと)。走っている間は待たずに回り続け、終われば待ちへ戻す。
    pub(super) fn drive_screen_export(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(state) = self.state.as_mut() else { return };
        if state.screen_export.is_none() && state.app.cur.transport.screen_export_request.is_none() {
            return;
        }
        if !state.renderer.is_live() {
            // 走っている分は中止して作り直す (要求だけなら、復旧のあとで始まる)。
            if state.screen_export.is_some() {
                self.begin_gpu_recovery(event_loop);
            }
            return;
        }
        Self::sync_gpu_uploads(state);
        drive(&mut state.screen_export, &mut state.app, &mut state.renderer, state.screen_compositor.as_ref());
        state.window.request_redraw();
        if state.screen_export.is_some() {
            event_loop.set_control_flow(ControlFlow::Poll);
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
            // 終了の待ちが張った期限を消したので張り直す (終了中でなければ何もしない)。
            self.drive_shutdown(event_loop);
        }
    }
}

/// 要求が来ていれば始め、走っていれば [`FRAME_BUDGET`] だけ進め、終わったら畳む。
fn drive(
    slot: &mut Option<ScreenExport>,
    app: &mut AppData,
    renderer: &mut Renderer<WinitWindow>,
    overlay: Option<&VideoCompositor>,
) {
    if slot.is_none() {
        let Some(req) = app.cur.transport.screen_export_request.take() else { return };
        let project = req.project;
        match ScreenExport::start(app, renderer, overlay, req) {
            Ok(ex) => *slot = Some(ex),
            Err(e) => {
                app.handle_event(AppEvent::ExportFinished { project, result: Err(e) });
                return;
            }
        }
    }
    let Some(ex) = slot.as_mut() else { return };
    // 書き出し中にタブが替わったら (操作は modal が止めているが念のため) 中止する。
    // 同じタブの曲が差し替わったときも同じ。
    let outcome = if app.pk() != ex.project || app.cur.song_doc.id_session() != ex.document {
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
    if app.pk() == ex.project {
        (app.cur.transport.playhead_beat, app.cur.transport.is_playing) = ex.saved;
    }
    if let Some(result) = outcome
        && let Some(ex) = slot.take()
    {
        ex.finish(app, renderer, result);
    }
}
