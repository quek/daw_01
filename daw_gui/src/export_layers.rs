//! 書き出しの 1 フレームに映像トラックの絵 (動画 / 画像 / 字幕) を描く口。MP4 書き出し
//! (`render_video`、専用の `OffscreenRenderer`) と DAW 画面の書き出し (`view::runner::screen_export`、
//! 本体の窓の `Renderer`) が同じ [`VideoLayers`] を使う — 絵の出方を 2 本に割らない
//! (`docs/plan_daw_screen_mv.md` P3)。
//!
//! 動画は libav で **そのフレームを同期に** decode する (preview の非同期 ring は近いフレームを使うので
//! 書き出しには使えない)。変調 / ランチャーの走行は音声書き出しが焼いた sidecar から引く。

use std::collections::HashMap;
use std::path::Path;

use common::model::{ImageSourceId, Song, VideoSourceId};
use common::tempo_map::TempoMap;
use daw_ui_renderer::{OffscreenRenderer, Scene, TextureHandle};

use crate::image_frames::ImageTextures;
use crate::launcher_time::RowTimeline;
use crate::video_fx::VideoFxRenderer;
use crate::video_playback::VideoPlaybackEngine;

/// 書き出しが絵を描く先。texture の確保 / upload / 破棄と、映像効果の口 ([`VideoFxRenderer`])。
pub(crate) trait ExportCanvas: VideoFxRenderer {
    fn create_texture_bgra(&mut self, width: u32, height: u32) -> TextureHandle;
    fn upload_texture_bgra(&mut self, handle: TextureHandle, bgra: &[u8]);
    fn destroy_texture(&mut self, handle: TextureHandle);
    /// 別の持ち主が載せた寸法 `size` の texture を共用する (違えば `false`)。
    fn retain_texture(&mut self, handle: TextureHandle, size: (u32, u32)) -> bool;
}

impl ExportCanvas for OffscreenRenderer {
    fn create_texture_bgra(&mut self, width: u32, height: u32) -> TextureHandle {
        OffscreenRenderer::create_texture_bgra(self, width, height)
    }
    fn upload_texture_bgra(&mut self, handle: TextureHandle, bgra: &[u8]) {
        OffscreenRenderer::upload_texture_bgra(self, handle, bgra);
    }
    fn destroy_texture(&mut self, handle: TextureHandle) {
        OffscreenRenderer::destroy_texture(self, handle);
    }
    fn retain_texture(&mut self, _handle: TextureHandle, _size: (u32, u32)) -> bool {
        false // 書き出し専用の device で、他の持ち主がいない
    }
}

impl ExportCanvas for daw_ui_renderer::Renderer<daw_ui_platform::WinitWindow> {
    fn create_texture_bgra(&mut self, width: u32, height: u32) -> TextureHandle {
        daw_ui_renderer::Renderer::create_texture_bgra(self, width, height)
    }
    fn upload_texture_bgra(&mut self, handle: TextureHandle, bgra: &[u8]) {
        daw_ui_renderer::Renderer::upload_texture_bgra(self, handle, bgra);
    }
    fn destroy_texture(&mut self, handle: TextureHandle) {
        daw_ui_renderer::Renderer::destroy_texture(self, handle);
    }
    fn retain_texture(&mut self, handle: TextureHandle, size: (u32, u32)) -> bool {
        self.texture_size(handle) == Some(size) && daw_ui_renderer::Renderer::retain_texture(self, handle)
    }
}

/// 書き出す先の device に、もう載せてある画像 (もう 1 組載せると、画像の多い曲では GPU のメモリが足りなくなる)。
#[derive(Default)]
pub(crate) struct ReadyImages {
    /// 全フレーム (受け取った側が捨てる)。
    pub whole: HashMap<ImageSourceId, ImageTextures>,
    /// 先頭フレームだけ (持ち主は別にいる)。
    pub first: HashMap<ImageSourceId, TextureHandle>,
}

/// 書き出し 1 回分の映像レイヤーの状態 (decoder / texture / 効果 / sidecar)。
pub(crate) struct VideoLayers {
    decoder: crate::libav_decoder::LibavVideoDecoder,
    video_textures: HashMap<VideoSourceId, (TextureHandle, u32, u32)>,
    image_textures: HashMap<ImageSourceId, ImageTextures>,
    fx_engine: crate::video_fx::VideoFxEngine,
    mod_sidecar: common::mod_sidecar::ModEnvSidecar,
    mod_plane_buf: common::mod_plane::ModPlane,
    launcher_sidecar: common::launcher_sidecar::LauncherSidecar,
    launcher_states_buf: Vec<common::launcher_sidecar::LauncherRowState>,
    launcher_rows_buf: Vec<crate::launcher_time::RunningRow>,
    tempo_map: TempoMap,
    /// 映像 source 時間をテンポ表で引くか (テンポカーブのある曲だけ。無い曲は定数 BPM の経路で preview と同じ)。
    has_tempo_automation: bool,
    start_beat: f64,
    start_secs: f64,
    /// いま描くコマの、出力の先頭からの秒と、その拍 ([`Self::seek`])。
    frame_secs: f64,
    frame_beat: f64,
    /// 止めて映し続ける絵なら、値を読む終わりの拍 ([`RowTimeline::settling_at`])。
    settle: Option<f64>,
    /// `docs/plan_daw_screen_mv.md` P4: 可視化の音 (`.vis` sidecar) と絵の器。sidecar が無ければ無音で描く。
    vis: crate::visualizer::VisExport,
}

impl VideoLayers {
    /// 画像を全部 decode して `canvas` へ上げ、sidecar を読む。`audio_wav` は音声書き出しの WAV
    /// (隣に `.modenv` / `.launcher` がある)。`start_beat` が出力フレーム 0。
    pub(crate) fn new<R: ExportCanvas>(
        song: &Song,
        project_dir: Option<&Path>,
        audio_wav: Option<&Path>,
        start_beat: f64,
        ready: ReadyImages,
        canvas: &mut R,
    ) -> Self {
        let image_textures = upload_images(song, project_dir, ready, canvas);
        // docs/plan_modulation.md §7 / r.md #87 §3.6: 音声書き出しが焼いた変調 env と行の走行状態。
        // 無い / 読めない → 空 (変調なし / `Song.launcher` を範囲の先頭で撃った状態)。
        let mod_sidecar = audio_wav
            .map(common::mod_sidecar::ModEnvSidecar::sidecar_path)
            .and_then(|p| common::mod_sidecar::ModEnvSidecar::read(&p).ok())
            .unwrap_or_default();
        let launcher_sidecar = audio_wav
            .map(common::launcher_sidecar::LauncherSidecar::sidecar_path)
            .and_then(|p| common::launcher_sidecar::LauncherSidecar::read(&p).ok())
            .unwrap_or_default();
        // M2 (r.md #8): frame↔beat はテンポ automation を積分する `TempoMap` で写す (音声と同じ)。
        let tempo_map = TempoMap::from_song(song);
        let start_secs = tempo_map.beat_to_seconds(start_beat);
        Self {
            decoder: crate::libav_decoder::LibavVideoDecoder::new(),
            video_textures: HashMap::new(),
            image_textures,
            fx_engine: crate::video_fx::VideoFxEngine::new(),
            mod_sidecar,
            mod_plane_buf: common::mod_plane::ModPlane::default(),
            launcher_sidecar,
            launcher_states_buf: Vec::new(),
            launcher_rows_buf: Vec::new(),
            has_tempo_automation: common::tempo_map::has_tempo_automation(song),
            tempo_map,
            start_beat,
            start_secs,
            frame_secs: 0.0,
            frame_beat: start_beat,
            settle: None,
            vis: crate::visualizer::VisExport::load(audio_wav).unwrap_or_default(),
        }
    }

    /// 出力の先頭から `end_beat` までの秒数。
    pub(crate) fn window_seconds(&self, end_beat: f64) -> f64 {
        self.tempo_map.beat_to_seconds(end_beat) - self.start_secs
    }

    /// 出力の先頭から `frame_secs` 秒の拍。
    pub(crate) fn beat_at(&self, frame_secs: f64) -> f64 {
        self.tempo_map.seconds_to_beat(self.start_secs + frame_secs)
    }

    /// 描くコマを出力の先頭から `frame_secs` 秒にする: その時刻の変調と行の走行状態を引く。コマごとに 1 回、描く前に呼ぶ。
    /// `settle` は、最後に止めて映す絵のときの、書き出し窓の終わりの拍 ([`RowTimeline::settling_at`])。
    pub(crate) fn seek(&mut self, frame_secs: f64, settle: Option<f64>) {
        let playhead_beat = self.beat_at(frame_secs);
        (self.frame_secs, self.frame_beat, self.settle) = (frame_secs, playhead_beat, settle);
        // docs/plan_modulation.md §7: 焼いた follower env をこのフレームの拍で引く (live と同じ合成)。
        match settle {
            Some(end) => self.mod_sidecar.sample_before(end, &mut self.mod_plane_buf),
            None => self.mod_sidecar.sample_at(playhead_beat, &mut self.mod_plane_buf),
        }
        // r.md #87 (計画書 Q9 / §2.5): 書き出しは「範囲の先頭で今の `Track.launcher` を一斉に撃った」
        // 状態から始まり、フォローアクションの遷移列は sidecar が持つ (音と絵が同じ走行を見る)。
        self.launcher_sidecar.sample_at(playhead_beat, &mut self.launcher_states_buf);
        self.launcher_rows_buf.clear();
        self.launcher_rows_buf.extend(
            self.launcher_states_buf.iter().copied().map(crate::launcher_time::RunningRow::from),
        );
    }

    /// いまのコマ ([`Self::seek`]) で DAW の画面へかける効果。
    pub(crate) fn screen_effects(&self, song: &Song) -> crate::video_fx::TimedChain {
        let rows = frame_rows(self.start_beat, self.frame_beat, self.settle, &self.launcher_rows_buf);
        crate::video_fx::TimedChain {
            effects: crate::video_fx::resolve_master_effects(song, &rows, self.mod_plane_buf.as_ref()),
            secs: (self.start_secs + self.frame_secs) as f32,
        }
    }

    /// いまのコマ ([`Self::seek`]) の映像レイヤーを `scene` に積む (`out` = 出力の px、絵はその全面に
    /// 配置する)。マスターの映像効果は画面のものなので、ここではかけない。
    pub(crate) fn push_frame<R: ExportCanvas>(
        &mut self,
        song: &Song,
        project_dir: Option<&Path>,
        canvas: &mut R,
        out: (u32, u32),
        scene: &mut Scene,
    ) {
        let frame_secs = self.frame_secs;
        let rows = frame_rows(self.start_beat, self.frame_beat, self.settle, &self.launcher_rows_buf);
        build_frame_scene(
            song,
            project_dir,
            &mut self.decoder,
            canvas,
            &mut self.fx_engine,
            &mut self.video_textures,
            &self.image_textures,
            &rows,
            self.has_tempo_automation.then_some(&self.tempo_map),
            self.start_secs + frame_secs,
            self.mod_plane_buf.as_ref(),
            out.0,
            out.1,
            scene,
            &mut |vis, canvas| self.vis.item(vis, frame_secs, self.start_secs + frame_secs, song.video_resolution, canvas),
        );
    }

    /// 上げた texture を全部捨てる (書き出しの終わり / 中止)。
    pub(crate) fn release<R: ExportCanvas>(&mut self, canvas: &mut R) {
        for (_, (handle, _, _)) in self.video_textures.drain() {
            canvas.destroy_texture(handle);
        }
        for (_, textures) in self.image_textures.drain() {
            for handle in textures.frames {
                canvas.destroy_texture(handle);
            }
        }
        self.fx_engine.clear(canvas);
        self.vis.release(canvas);
    }
}

/// 1 コマの行の時刻。
fn frame_rows(origin: f64, beat: f64, settle: Option<f64>, running: &[crate::launcher_time::RunningRow]) -> RowTimeline<'_> {
    let rows = RowTimeline::with_running(origin, beat, running);
    settle.map_or(rows, |end| rows.settling_at(end))
}

/// 曲の画像のうち `ready` に無いものを全部 decode して `canvas` へ上げる (docs/plan_image_overlay.md §P3: MV の画像は 10 枚未満なので常駐させる)。
fn upload_images<R: ExportCanvas>(
    song: &Song,
    project_dir: Option<&Path>,
    ready: ReadyImages,
    canvas: &mut R,
) -> HashMap<ImageSourceId, ImageTextures> {
    let mut image_textures = ready.whole;
    for (image_source_id, source) in &song.media.image_sources {
        if image_textures.contains_key(image_source_id) {
            continue;
        }
        let Some(abs) = source.path.resolve(project_dir) else {
            tracing::warn!(image_source_id, path = ?source.path, "image is project-relative but project_dir is None; skipping");
            continue;
        };
        match crate::image_frames::decode_image_pixels(&abs) {
            Ok(pixels) => {
                let first = ready.first.get(image_source_id).copied();
                image_textures.insert(*image_source_id, ImageTextures::upload(canvas, &pixels, first));
            }
            Err(e) => tracing::warn!(image_source_id, path = %abs.display(), error = %e, "image decode failed; skipping layer"),
        }
    }
    image_textures
}

/// Build the `Scene` for one output frame by walking active video +
/// image layers and pushing one textured-quad per layer. 「どの行が今
/// 何を映すか」は `rows` ([`RowTimeline`]) が解く — preview と同じ 1 本
/// (r.md #87)。Bottom-up
/// order (= `active_*_sources_at` returns `z_index` ascending) drives
/// gui_01's call-order interleave so the top track wins at
/// `alpha = 1.0` and crossfades blend at intermediate alphas. Image
/// rotation is preserved through `TexturedQuad.rotation_radians`
/// (gui_01 #047) so the export now matches preview rotation byte-for-
/// byte.
#[allow(clippy::too_many_arguments)]
fn build_frame_scene<R: ExportCanvas>(
    song: &Song,
    project_dir: Option<&Path>,
    decoder: &mut crate::libav_decoder::LibavVideoDecoder,
    canvas: &mut R,
    fx_engine: &mut crate::video_fx::VideoFxEngine,
    video_textures: &mut HashMap<VideoSourceId, (TextureHandle, u32, u32)>,
    image_textures: &HashMap<ImageSourceId, ImageTextures>,
    rows: &RowTimeline<'_>,
    source_tempo: Option<&TempoMap>,
    playhead_secs: f64,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
    out_w: u32,
    out_h: u32,
    scene: &mut Scene,
    // 可視化 device 1 つの絵を描いて合成アイテムにする口 (`VisExport::item`)。
    vis_item: &mut dyn FnMut(&crate::visualizer::VisualizerFrame, &mut R) -> crate::group_compose::CompositeItem,
) {
    // 前 frame の効果 target を解放 (前 frame は submit_readback で sample 済み)。
    // 今 frame の apply_chain が同寸でも別 target を払い出し、レイヤー間衝突を防ぐ。
    fx_engine.end_frame(canvas);
    // 時間系効果の P.time（秒）。preview と同じ song 時間 (tempo 積分済み、
    // caller の frame→秒がそのまま真値) を渡して時間系効果も一致させる。
    fx_engine.set_time(playhead_secs as f32);
    // 動画 / PiP 画像 / テキストを owning track
    // ごとに 1 枚へ合成する (preview と同一の per-track composite。byte parity)。各 track の
    // 視覚アイテムを bucket に集め、track 順 (z 順) に共通の composite_and_place で描く。
    use crate::group_compose::CompositeItem;
    let canvas_size = (out_w.max(1) as f32, out_h.max(1) as f32);
    let mut buckets: HashMap<u32, Vec<CompositeItem>> = HashMap::new();

    // 動画フレーム (in-process libav software decode → BGRA texture) → owning track bucket。
    let video_layers = VideoPlaybackEngine::active_sources_with_tempo(song, source_tempo, rows);
    for layer in video_layers {
        let Some(path) =
            song.media.video_sources.get(&layer.video_source_id).and_then(|s| s.path.resolve(project_dir))
        else {
            continue;
        };
        // decode errors はログのみ (黙って黒くしない)。
        let frame = match decoder.decode_at(layer.video_source_id, &path, layer.source_micros) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(
                    video_source_id = layer.video_source_id,
                    source_micros = layer.source_micros,
                    error = %e,
                    "export: video decode failed; layer skipped"
                );
                continue;
            }
        };
        let (bgra, width, height) = (&frame.bgra, frame.width, frame.height);
        // Get-or-create the per-source BGRA texture, recreating on dimension change。
        let recreate = match video_textures.get(&layer.video_source_id) {
            Some((_, w, h)) => *w != width || *h != height,
            None => true,
        };
        if recreate {
            if let Some((old, _, _)) = video_textures.remove(&layer.video_source_id) {
                canvas.destroy_texture(old);
            }
            let handle = canvas.create_texture_bgra(width, height);
            video_textures.insert(layer.video_source_id, (handle, width, height));
        }
        let texture = video_textures
            .get(&layer.video_source_id)
            .map(|(h, _, _)| *h)
            .expect("just inserted");
        canvas.upload_texture_bgra(texture, bgra);
        let dest = crate::group_compose::aspect_fit_norm(canvas_size, (width as f32, height as f32));
        buckets.entry(layer.owning_track_id).or_default().push(CompositeItem::Quad {
            texture,
            dest,
            alpha: layer.alpha,
            rotation_radians: 0.0,
            flip_h: false,
            flip_v: false,
        });
    }

    // PiP 画像 → owning track bucket (グループの変形は木の上の親がかける。preview と同じ)。
    let image_layers =
        crate::image_compose::active_image_sources_at(song, rows, mod_plane, source_tempo);
    for layer in image_layers {
        // アニメーション画像はイベント開始からの経過秒でフレームを選ぶ (preview と同じ)。
        let Some(texture) =
            image_textures.get(&layer.image_source_id).and_then(|t| t.handle_at(layer.anim_secs))
        else {
            continue; // not decoded / failed import
        };
        buckets.entry(layer.owning_track_id).or_default().push(CompositeItem::Quad {
            texture,
            dest: (layer.x, layer.y, layer.w, layer.h),
            alpha: layer.alpha,
            rotation_radians: layer.rotation_radians,
            flip_h: layer.flip_h,
            flip_v: layer.flip_v,
        });
    }

    // テキスト → owning track bucket (合成画に焼き込んで track 効果を乗せる)。
    let text_layers = crate::text_compose::active_text_sources_at(song, rows, mod_plane);
    for tf in text_layers {
        buckets.entry(tf.owning_track_id).or_default().push(CompositeItem::Text(tf));
    }

    // グループの木 (bottom→top) を共通 composite_and_place で描く (preview と同一 SSoT、byte parity)。
    // export は選択オーバーレイ無し。
    let project_box = (0.0, 0.0, out_w as f32, out_h as f32);
    let roots = crate::group_compose::nest_tracks(song, |track, children| {
        let mut items: Vec<CompositeItem> = children.into_iter().map(|c| CompositeItem::Track(Box::new(c))).collect();
        items.extend(buckets.remove(&track.id).unwrap_or_default());
        // 可視化は合成画の上 (preview の `build_frame_plan` と同じ並び)。
        for v in crate::video_fx::resolve_track_visualizers(song, track, rows, mod_plane, playhead_secs, source_tempo) {
            items.push(vis_item(&v, canvas));
        }
        if items.is_empty() {
            return None; // export は overlay 不要なので空 bucket は skip。
        }
        // 配置 transform は Transform device から解決（preview と同一 SSoT）。
        let transform = crate::video_fx::resolve_track_transform(song, track, rows, mod_plane);
        let fx = crate::video_fx::resolve_track_effects(song, track, rows, mod_plane);
        Some(crate::group_compose::TrackComposite { track_id: track.id, items, transform, fx, selected: false })
    });
    for tc in &roots {
        crate::group_compose::composite_and_place(
            tc,
            project_box,
            (out_w, out_h),
            canvas,
            fx_engine,
            scene,
        );
    }
}

