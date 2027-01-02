//! DAW の画面ごと動画に書き出す (`docs/plan_daw_screen_mv.md` P3)。
//!
//! 本体の窓の `Renderer` で、UI を [`canvas_size`] の大きさで組み直して 1 フレームずつ描き、書き出す大きさへ縮め、映像トラックの
//! 絵 ([`VideoLayers`]、MP4 書き出しと同じ口) を上に重ねて読み戻し、encoder へ流す。UI を組むのには
//! `AppData` が要るので main thread で回す (event loop の 1 周で [`FRAME_BUDGET`] だけ進める)。窓のフレームに
//! 相乗りしない: フォーカスが無い (省電力) / 窓が隠れている (compositor が描かせない) 間も同じ速さで進む。
//! 窓の renderer を使うのは、UI が窓の device に上げた texture (サムネイル等) をそのまま描けるから。
//!
//! カメラのショット (`Song.camera`) があれば、その時刻のショットを画面に当てる (§5.3)。無ければ画面の状態は書き出しを
//! 始めたときのまま (書き出し中は進捗の modal が操作を止める)。始めたときの画面は `ScreenExport::screen` に採り、終わったら
//! 戻す。時刻で動く値 (再生位置・メーター・時計) は [`Moment`] が持ち、音から測る表示値は [`LiveReplay`] が作る。書き出し用の
//! [`UiHost`] は窓のものと別に持つ (widget の状態を窓と混ぜない)。書き出し中の窓には、いま書いた
//! フレームの縮小と進捗の modal だけを描く ([`ScreenExport::draw_window`])。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::audio_bridge::LauncherRowSnapshot;
use common::model::Song;
use common::protocol::{DeviceAddr, ProjectKey};
use daw_ui_core::{FrameInput, UiHost};
use daw_ui_platform::{PhysicalSize, WindowBackend, WinitWindow};
use daw_ui_renderer::{Primitive, Rect, RenderError, Renderer, Scene, TextureHandle, TexturedQuad};

use winit::event_loop::{ActiveEventLoop, ControlFlow};

use super::{Runner, screen_fx};
use crate::app::{AppData, AppEvent};
use crate::editor_reel::ReelPlayer;
use crate::export_layers::{ReadyImages, VideoLayers};
use crate::live_replay::{LiveReplay, Shown};
use crate::state::live_readouts::LiveReadouts;
use crate::state::midi_capture::MidiCaptureState;
use crate::state::sampler::SamplerState;
use crate::video_compositor::VideoCompositor;
use crate::render_video::{EncoderWorker, FramePlan};
use crate::handler::device_window::DeviceWindow;
use crate::handler::camera::MAX_SETTLE_FRAMES;
use crate::state::camera::WholeScreen;
use crate::state::transport::ScreenExportRequest;

/// event loop の 1 周で書き出しに使う時間。超えたら event を捌いて窓を描き (進捗とキャンセルを生かして) 続ける。
const FRAME_BUDGET: Duration = Duration::from_millis(60);

/// 書き出しが画面に出す、時刻で動く値。event loop へ戻るたびに `AppData` のものと入れ替える (手元の値は、書き出し中も
/// telemetry の tick が書き続ける)。
struct Moment {
    playhead_beat: Option<f64>,
    is_playing: bool,
    live: LiveReadouts,
    launcher_rows: Vec<(u64, LauncherRowSnapshot)>,
    frame_now: Instant,
    /// 手元の録音の帯は、書き出しを始めたときのまま映す (曲の時刻とは関わりなく流れ続けるもの)。
    sampler: SamplerState,
    midi_capture: MidiCaptureState,
}

impl Moment {
    fn swap(&mut self, app: &mut AppData) {
        use std::mem::swap;
        let t = &mut app.cur.transport;
        swap(&mut self.playhead_beat, &mut t.playhead_beat);
        swap(&mut self.is_playing, &mut t.is_playing);
        swap(&mut self.live, &mut t.live);
        swap(&mut self.launcher_rows, &mut app.cur.launcher.running);
        swap(&mut self.frame_now, &mut app.ui_ephemeral.frame_now);
        swap(&mut self.sampler, &mut app.sampler);
        swap(&mut self.midi_capture, &mut app.midi_capture);
    }
}

/// 書き出す大きさ `out` に対して、UI を組む大きさ。`shown` (手元で UI を組んでいる大きさ) の方が大きければ、それが全部入るまで
/// `out` を縦横比のまま広げる: 手元で見えている行や列が書き出しで切れない。縦型と正方形は、横長の画面を入れると字が読めない
/// 小ささになるので、`out` のまま並べ直す。
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss)]
fn canvas_size(out: (u32, u32), shown: (f32, f32)) -> PhysicalSize {
    let (w, h) = (out.0 as f32, out.1 as f32);
    let scale = if out.0 > out.1 { (shown.0 / w).max(shown.1 / h).max(1.0) } else { 1.0 };
    PhysicalSize { width: (w * scale).round() as u32, height: (h * scale).round() as u32 }
}

/// 書き出し 1 回分の状態。
pub(super) struct ScreenExport {
    project: ProjectKey,
    ui: UiHost<AppData>,
    scene: Scene,
    video_scene: Scene,
    layers: VideoLayers,
    /// UI にかけるマスターの映像効果。
    screen_fx: screen_fx::ScreenFx,
    /// 映るプラグインエディタの絵。
    editors: ReelPlayer,
    /// ショットを当てたときの、その絵の大きさ (位置が大きさに依る)。
    editor_sizes: BTreeMap<DeviceAddr, (u32, u32)>,
    /// いま画面に当てている浮かぶ画面。撮り終えた後でエディタが閉じても、撮った絵を映し続ける。
    windows: Vec<DeviceWindow>,
    encoder: Option<EncoderWorker>,
    song: Song,
    project_dir: Option<PathBuf>,
    output: PathBuf,
    audio_wav: PathBuf,
    out: (u32, u32),
    /// UI を組む大きさ ([`canvas_size`])。
    canvas: PhysicalSize,
    plan: FramePlan,
    next_frame: u64,
    /// 窓に出す、最後に書いたフレーム。
    last_frame: Option<TextureHandle>,
    /// いま画面に当てているショット (`Shot::id`)。外側の `None` = まだ 1 コマも描いていない。
    shot: Option<Option<u32>>,
    /// 1 周の間は手元の値、それ以外は書き出しの値。
    moment: Moment,
    /// 音から測る表示値。
    replay: LiveReplay,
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
        // 出力のファイルを作る前に、読むものを確かめる。
        let replay = LiveReplay::open(&req.audio_wav, app.ui_prefs.meter_settings)?;
        let encoder = EncoderWorker::spawn(
            &req.path,
            out,
            framerate,
            (crate::render_video::DEFAULT_VIDEO_BITRATE, crate::render_video::DEFAULT_AUDIO_BITRATE),
            Some(&req.audio_wav),
        )?;
        let ready = ReadyImages {
            whole: overlay.map(|c| c.share_images(renderer)).unwrap_or_default(),
            first: app.cur.peph.image_texture_cache.clone(),
        };
        let layers =
            VideoLayers::new(&song, project_dir.as_deref(), Some(&req.audio_wav), start_beat, ready, renderer);
        let plan = FramePlan::new(layers.window_seconds(end_beat), end_beat, framerate, Some(&req.audio_wav))?;
        let mut ui = UiHost::<AppData>::no_redraw();
        ui.set_control_font_size(crate::theme::CONTROL_FONT_PX);
        let canvas = canvas_size(out, app.ui_ephemeral.screen_size);
        let screen = app.begin_screen_capture();
        tracing::info!(out_w = out.0, out_h = out.1, ?canvas, ?plan, start_beat, end_beat, "screen export: start");
        Ok(Self {
            project: req.project,
            ui,
            scene: Scene::new(),
            video_scene: Scene::new(),
            screen_fx: screen_fx::ScreenFx::default(),
            layers,
            editors: ReelPlayer::new(req.reel),
            editor_sizes: BTreeMap::new(),
            windows: app.cur.view.look.device_windows.clone(),
            encoder: Some(encoder),
            song,
            project_dir,
            output: req.path,
            audio_wav: req.audio_wav,
            out,
            canvas,
            plan,
            next_frame: 0,
            last_frame: None,
            shot: None,
            // 再生中のように見せる: 追従スクロールは再生中だけ動く (`follow_playhead`)。
            moment: Moment {
                playhead_beat: None,
                is_playing: true,
                live: LiveReadouts::default(),
                launcher_rows: Vec::new(),
                frame_now: app.ui_ephemeral.anim_epoch,
                sampler: app.sampler.clone(),
                midi_capture: app.midi_capture.frozen(),
            },
            replay,
            screen,
            document: app.cur.song_doc.id_session(),
        })
    }

    /// 次の 1 フレームを書く。描くコマの後は、音が終わるまで最後のコマを続ける。
    fn write_one(&mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) -> Result<(), String> {
        if self.next_frame < self.plan.drawn() {
            return self.render_one(app, renderer);
        }
        if let Some(frame) = self.last_frame {
            renderer.keep_composite(frame);
        }
        if !self.encoder.as_ref().is_some_and(EncoderWorker::repeat_last) {
            return Err("encoder が止まりました".into());
        }
        self.next_frame += 1;
        Ok(())
    }

    /// 1 フレームを描いて encoder へ渡す。
    fn render_one(&mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) -> Result<(), String> {
        // 窓が隠れていると `render` (合成先の区切り) が来ない。1 コマごとに区切らないと VRAM を使い切る。
        renderer.end_composite_cycle();
        // 止めて映す絵 (`settle`) は、最後のコマの画面のまま、映像の値だけを窓の終わりまで進める。
        let (secs, settle) = self.plan.moment(self.next_frame);
        let beat = self.layers.beat_at(secs);
        app.cur.transport.playhead_beat = Some(beat);
        // 出力の頭を時計の起点に置く: 点滅などの位相が、書き出すたびに変わらない。
        app.ui_ephemeral.frame_now = app.ui_ephemeral.anim_epoch + Duration::from_secs_f64(secs);
        if settle.is_none() {
            let shown = Shown { live: &mut app.cur.transport.live, launcher_rows: &mut app.cur.launcher.running };
            self.replay.advance(secs, &self.song, shown).map_err(|e| format!("frame {}: {e}", self.next_frame))?;
        }
        // 画面に出している絵ではなく、音と一緒に撮った絵を映す。
        app.ui_ephemeral.editor_panels = self.editors.at(self.next_frame.min(self.plan.body - 1), renderer)?;
        let id = self.song.camera.shot_at(beat).map(|s| s.id);
        let sizes = app.ui_ephemeral.editor_panels.iter().map(|(d, p)| (*d, p.picture.size)).collect();
        app.cur.view.look.device_windows.clone_from(&self.windows);
        if self.shot != Some(id) || self.editor_sizes != sizes {
            self.settle(app, renderer, beat);
            self.windows.clone_from(&app.cur.view.look.device_windows);
            (self.shot, self.editor_sizes) = (Some(id), sizes);
        }
        self.place(app, beat);
        self.build_ui(app, renderer);
        let size = PhysicalSize { width: self.out.0, height: self.out.1 };
        if self.canvas != size {
            self.shrink_ui(app, renderer, size).map_err(|e| format!("frame {}: {e}", self.next_frame))?;
        }
        self.scene.primitives.insert(0, screen_fx::backdrop(size, app.theme.core.window_bg));
        self.layers.seek(secs, settle);
        // 手元の表示の ON / OFF には依らず、常にかける。
        self.screen_fx
            .apply(renderer, &mut self.scene, size, &self.layers.screen_effects(&self.song))
            .map_err(|e| format!("frame {}: {e}", self.next_frame))?;
        // 映像トラックの絵を UI の上に重ねる (効果をかけた後)。
        self.video_scene.clear();
        self.layers.push_frame(&self.song, self.project_dir.as_deref(), renderer, self.out, &mut self.video_scene);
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

    /// 組んだ UI を、書き出す大きさ `size` の 1 枚に縮めて置き換える。効果と映像の絵はこの後なので、縮まない。
    /// 一度に 2 倍を超えて縮めると、拾われない画素が出て細い線が消えるので、そこまでは半分ずつ縮める。
    #[allow(clippy::cast_precision_loss)]
    fn shrink_ui(
        &mut self,
        app: &AppData,
        renderer: &mut Renderer<WinitWindow>,
        size: PhysicalSize,
    ) -> Result<(), RenderError> {
        self.scene.primitives.insert(0, screen_fx::backdrop(self.canvas, app.theme.core.window_bg));
        let PhysicalSize { mut width, mut height } = self.canvas;
        loop {
            let ui = renderer.composite_scene_to_texture(&self.scene, width, height)?;
            let last = width <= size.width * 2;
            (width, height) = if last { (size.width, size.height) } else { (width.div_ceil(2), height.div_ceil(2)) };
            self.scene.clear();
            self.scene.push_textured_quad(TexturedQuad::new(Rect::new(0.0, 0.0, width as f32, height as f32), ui));
            if last {
                return Ok(());
            }
        }
    }

    /// UI を [`canvas_size`] の大きさで組む (`self.scene` に積む)。
    fn build_ui(&mut self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) {
        let size = self.canvas;
        self.ui.set_palette(app.theme.core.clone());
        self.scene.clear();
        app.ui_ephemeral.capturing_screen = true;
        app.ui_ephemeral.screen_size = (size.width as f32, size.height as f32);
        // 捨てるフレーム ([`Self::settle`]) も同じ時刻で組む: 弾道は進まない。
        let input = FrameInput { now: Some(app.ui_ephemeral.frame_now), ..FrameInput::default() };
        self.ui.frame_with_fonts(app, &mut self.scene, size, input, renderer.font_system_mut(), |app, ui| {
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
        // タブが替わっていても、書き出しを始めたタブへ戻す (時刻で動く値は `drive` が 1 周ごとに戻している)。
        // 曲が差し替わっていれば、見方は差し替えが新しい曲のものにしているので触らない。
        let (screen, document) = (self.screen, self.document);
        app.with_project(self.project, |app| {
            if app.cur.song_doc.id_session() == document {
                app.end_screen_capture(screen);
            }
        });
        self.layers.release(renderer);
        self.screen_fx.release(renderer);
        self.editors.release(renderer);
        let Some(encoder) = self.encoder.take() else { return };
        let (project, output, wav) = (self.project, self.output, self.audio_wav);
        let proxy = app.ipc.event_proxy.clone();
        let frames = self.plan.total();
        let editors = self.editors;
        let cancel = app.tab(project).and_then(|ps| ps.transport.export_cancel.clone()).unwrap_or_default();
        let worker = std::thread::spawn(move || {
            let result = match result {
                Ok(()) => encoder.finish(Some(&wav), &cancel).map(|()| output),
                Err(e) => {
                    drop(encoder);
                    Err(e)
                }
            };
            tracing::info!(frames, ok = result.is_ok(), "screen export: finished");
            proxy.send(AppEvent::ExportFinished { project, result });
            // 撮った絵の一時フォルダを消すのは、枚数しだいで長くかかる。終了の処理はこのスレッドの終わりを待つので、分ける
            // (消し残しは次に撮るときに消える)。
            std::thread::spawn(move || drop(editors));
        });
        app.with_project(project, |app| app.cur.transport.export_worker = Some(worker));
    }

    /// GPU が失われた: 旧 device の texture を (作り直す前に) 捨てて、書き出しを失敗で終える
    /// (作り直した後に続けると、旧 device の handle が新しい texture と取り違えられる)。
    pub(super) fn abort_gpu_lost(self, app: &mut AppData, renderer: &mut Renderer<WinitWindow>) {
        tracing::warn!(done = self.next_frame, total = self.plan.total(), "screen export: GPU lost");
        self.finish(app, renderer, Err("GPU が使えなくなった (メモリ不足など) ため、画面の書き出しを中止しました".to_string()));
    }

    /// 書き出し中の窓: いま書いたフレームを窓に合わせて縮小して敷く (進捗の modal はこの上に UI が描く)。
    pub(super) fn draw_window_backdrop(&self, scene: &mut Scene, screen: PhysicalSize) {
        let Some(texture) = self.last_frame else { return };
        let (x, y, w, h) = crate::aspect_fit::aspect_fit_rect(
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
        // 書き出しの間は手元の画面にかけない。GPU のメモリを書き出しに空ける (残像も、終わった後へ持ち越さない)。
        state.screen_fx.release(&mut state.renderer);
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
        ex.moment.swap(app);
        while outcome.is_none() && started.elapsed() < FRAME_BUDGET {
            if ex.next_frame >= ex.plan.total() {
                outcome = Some(Ok(()));
            } else if let Err(e) = ex.write_one(app, renderer) {
                outcome = Some(Err(e));
            }
        }
        ex.moment.swap(app);
        app.handle_event(AppEvent::ExportProgress { project: ex.project, done: ex.next_frame, total: ex.plan.total() });
        outcome
    };
    if let Some(result) = outcome
        && let Some(ex) = slot.take()
    {
        ex.finish(app, renderer, result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 手元の画面が全部入る大きさで_ui_を組む() {
        let canvas = |out, shown| {
            let size = canvas_size(out, shown);
            (size.width, size.height)
        };
        assert_eq!(canvas((1920, 1080), (2560.0, 1440.0)), (2560, 1440));
        // 縦横比が違えば、足りない向きに合わせて広げる。
        assert_eq!(canvas((1920, 1080), (1280.0, 1440.0)), (2560, 1440));
        assert_eq!(canvas((1920, 1080), (2560.0, 1000.0)), (2560, 1440));
        // 手元の方が小さい / まだ描いていない / 縦型と正方形は、書き出す大きさのまま。
        assert_eq!(canvas((3840, 2160), (2560.0, 1440.0)), (3840, 2160));
        assert_eq!(canvas((1920, 1080), (0.0, 0.0)), (1920, 1080));
        assert_eq!(canvas((1080, 1920), (2560.0, 1440.0)), (1080, 1920));
        assert_eq!(canvas((1080, 1080), (2560.0, 1440.0)), (1080, 1080));
    }
}
