//! 映像トラックの合成を、描く窓から切り離す (`docs/plan_daw_screen_mv.md` P1)。
//!
//! - [`FramePlan`] — 窓に依らない「この瞬間に何を映すか」。runner が映像の fps で 1 回組み
//!   ([`build_frame_plan`])、Video Preview 窓と本体の窓の両方が同じものを描く。
//! - [`VideoCompositor`] — 窓 (= wgpu Device) ごとの texture と効果エンジン。`TextureHandle` は
//!   Renderer ごとに採番されるので (r.md #42)、plan は texture を持たず、各窓が自分の texture へ
//!   引き当てて ([`VideoCompositor::resolve`]) から描く ([`VideoCompositor::draw`])。

use std::collections::HashMap;

use common::model::{GroupTransform, ImageSourceId, VideoSourceId};
use daw_ui_platform::WinitWindow;
use daw_ui_renderer::{Rect, Renderer, Scene, TextureHandle, TexturedQuad};

use crate::app::AppData;
use crate::group_compose::{CompositeItem, TrackComposite};
use crate::image_frames::{ImagePixels, ImageTextures};
use crate::launcher_time::RowTimeline;
use crate::video_fx::{ResolvedEffect, VideoFxEngine};
use crate::video_playback::DecodedFrame;
use crate::video_playback_worker::PreviewDecodeWorker;

/// decode worker が最後に返したフレームの 1 枚分の目録 (texture は各窓の [`VideoCompositor`] にある)。
#[derive(Debug, Clone, Copy)]
pub(crate) struct CachedRingSlot {
    /// そのフレームを decode した source 側の時刻。
    pub target_micros: u64,
    /// `(source_id, slot_idx)` で texture を引く。libav の BGRA sink は 1-frame-latest なので常に 0。
    pub slot_idx: u8,
    pub width: u32,
    pub height: u32,
}

/// `target` に最も近い slot (`slots` は `target_micros` 昇順)。空なら `None` (= その層は出さない)。
pub(crate) fn nearest_ring_slot(slots: &[CachedRingSlot], target: u64) -> Option<CachedRingSlot> {
    slots.iter().min_by_key(|s| s.target_micros.abs_diff(target)).copied()
}

/// plan の 1 アイテム。[`CompositeItem`] から texture を抜いたもの。
#[derive(Debug, Clone)]
pub enum PlanItem {
    Video { key: (VideoSourceId, u8), dest: (f32, f32, f32, f32), alpha: f32 },
    Image {
        /// 配置編集のクリックで選ぶクリップ。
        clip: crate::app::ClipKey,
        source: ImageSourceId,
        anim_secs: f64,
        dest: (f32, f32, f32, f32),
        alpha: f32,
        rotation_radians: f32,
        flip_h: bool,
        flip_v: bool,
    },
    Text(crate::text_compose::ActiveTextFrame),
    /// `docs/plan_daw_screen_mv.md` P4: 可視化の絵 (CPU で描いた BGRA。窓ごとの texture へは
    /// [`VideoCompositor::sync_visualizers`] が上げる)。
    Vis { device_id: u64, image: std::sync::Arc<crate::visualizer::VisImage> },
    /// 音に反応する抽象図形 ([`CompositeItem::Figure`])。
    Figure { device_id: u64, frame: std::sync::Arc<crate::visualizer::figure::FigureFrame> },
    /// グループの子トラック ([`CompositeItem::Track`])。
    Track(Box<PlanTrack>),
}

/// 1 トラック分 ([`TrackComposite`] の texture 抜き)。
#[derive(Debug, Clone)]
pub struct PlanTrack {
    pub track_id: u32,
    pub items: Vec<PlanItem>,
    pub transform: Option<GroupTransform>,
    pub fx: Vec<ResolvedEffect>,
    pub selected: bool,
}

/// この瞬間の映像の全体 (bottom→top)。
#[derive(Debug, Clone, Default)]
pub struct FramePlan {
    pub tracks: Vec<PlanTrack>,
    /// マスター映像チェーン。空でなければ全トラックを 1 枚に集約してから適用する。
    pub master_fx: Vec<ResolvedEffect>,
    /// 時間系効果の `P.time` (秒、曲の時間)。
    pub fx_secs: f32,
    /// `Song.video_resolution`。正規化座標はこの縦横比の箱の中で展開する。
    pub project_resolution: (u32, u32),
    /// 選択中のクリップ (画像 / 字幕) の枠 (配置編集の描画と当たり判定が読む)。
    pub selection: Option<crate::placement_edit::SelectionOverlay>,
}

impl FramePlan {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// 木の全アイテム (子トラックの中まで)。
    pub fn items(&self) -> impl Iterator<Item = &PlanItem> {
        let mut stack: Vec<&PlanItem> = self.tracks.iter().rev().flat_map(|t| t.items.iter().rev()).collect();
        std::iter::from_fn(move || {
            let item = stack.pop()?;
            if let PlanItem::Track(child) = item {
                stack.extend(child.items.iter().rev());
            }
            Some(item)
        })
    }

    /// 大きさ `size` の面にプロジェクトの縦横比で収めた箱 `(x, y, w, h)` (正規化座標はこの中で展開する)。
    /// 描画と当たり判定が同じこの 1 本を通る。
    #[must_use]
    pub fn project_box(&self, size: daw_ui_platform::PhysicalSize) -> (f32, f32, f32, f32) {
        let res = self.project_resolution;
        aspect_fit_rect((size.width as f32, size.height as f32), (res.0 as f32, res.1 as f32))
    }
}

/// 再生ヘッド `playhead_beat` で映すものを組み、動画の decode を worker へ頼む。
///
/// `rings` は worker が返したフレームの目録 (どの窓の texture にも同じ key で上がっている)。
pub(crate) fn build_frame_plan(
    app: &AppData,
    rings: &HashMap<VideoSourceId, Vec<CachedRingSlot>>,
    worker: &PreviewDecodeWorker,
    vis: &mut crate::visualizer::VisLive,
    playhead_beat: f64,
) -> FramePlan {
    let song = app.cur.song_doc.song();
    let mods = app.cur.transport.live.mod_plane.as_ref();
    // r.md #87: 「どの行が今なにを、どの拍で映すか」の解決器。映像 / 画像 / 字幕 /
    // グループ変換 / 映像効果が全部これを通る (書き出しは `render_video` が
    // `LauncherSidecar` から差した `RowTimeline::with_running`)。
    // engine の走行状態を差す (フォローアクションで移った先まで絵が追う)。
    // publish されていない行は `RowTimeline` が `Song.launcher` へ倒す。
    let running = app.launcher_running_rows();
    let rows = RowTimeline::with_running(0.0, playhead_beat, &running);
    let active = {
        let tempo = app.tempo_map_cached();
        crate::video_playback::VideoPlaybackEngine::active_sources_with_tempo(song, tempo.as_ref(), &rows)
    };
    let project_dir = app
        .cur
        .song_doc
        .file_path
        .as_ref()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf));

    // 各 source の今のフレームを worker に頼む (libav の BGRA sink は 1-frame-latest)。
    for frame_info in &active {
        let Some(abs_path) = song
            .media
            .video_sources
            .get(&frame_info.video_source_id)
            .and_then(|s| s.path.resolve(project_dir.as_deref()))
        else {
            tracing::warn!(
                video_source_id = frame_info.video_source_id,
                "video path unresolved (unsaved project + ProjectRelative?), skipping layer"
            );
            continue;
        };
        worker.request(frame_info.video_source_id, abs_path, frame_info.source_micros);
    }

    // 動画フレーム / PiP 画像 / テキストを **owning track ごと** に集め、track 順 (= z 順) に
    // 1 [`PlanTrack`] にする。立ち絵 group の子画像は親 group の bucket へ吸収 (approach X)。
    let (proj_w, proj_h) = song.video_resolution;
    let canvas = (proj_w.max(1) as f32, proj_h.max(1) as f32);
    let mut buckets: HashMap<u32, Vec<PlanItem>> = HashMap::new();

    // 動画フレーム → owning track の bucket (canvas 内 aspect-fit normalized)。
    for frame_info in active {
        let Some(slot) = rings
            .get(&frame_info.video_source_id)
            .and_then(|ring| nearest_ring_slot(ring, frame_info.source_micros))
        else {
            continue; // worker がまだフレームを返していない
        };
        let dest = crate::group_compose::aspect_fit_norm(canvas, (slot.width as f32, slot.height as f32));
        buckets.entry(frame_info.owning_track_id).or_default().push(PlanItem::Video {
            key: (frame_info.video_source_id, slot.slot_idx),
            dest,
            alpha: frame_info.alpha,
        });
    }

    // PiP 画像 → owning track の bucket (グループの変形は木の上の親がかける)。
    let image_frames = {
        let tempo = app.tempo_map_cached();
        crate::image_compose::active_image_sources_at(song, &rows, mods, tempo.as_ref())
    };
    for frame_info in image_frames {
        let dims = song
            .media
            .image_sources
            .get(&frame_info.image_source_id)
            .map(|s| (s.width, s.height))
            .unwrap_or((0, 0));
        if dims.0 == 0 || dims.1 == 0 {
            continue;
        }
        buckets.entry(frame_info.owning_track_id).or_default().push(PlanItem::Image {
            clip: crate::app::ClipKey { track_id: frame_info.owning_track_id, clip_id: frame_info.clip_id },
            source: frame_info.image_source_id,
            anim_secs: frame_info.anim_secs,
            dest: (frame_info.x, frame_info.y, frame_info.w, frame_info.h),
            alpha: frame_info.alpha,
            rotation_radians: frame_info.rotation_radians,
            flip_h: frame_info.flip_h,
            flip_v: frame_info.flip_v,
        });
    }

    // テキスト → owning track の bucket (合成画に焼き込んで track 効果を乗せる)。
    for tf in crate::text_compose::active_text_sources_at(song, &rows, mods) {
        buckets.entry(tf.owning_track_id).or_default().push(PlanItem::Text(tf));
    }

    // グループの木 (bottom→top)。子トラックは親の合成画の中に入り、親の Transform と効果が子孫全体にかかる。
    // r.md #131: 実効的に無効なトラックは合成しない (`nest_tracks`)。
    let mut vis_ids = Vec::new();
    // preview / export 一致のため wall-clock でなく曲の時間 (テンポ積分)。
    let song_secs = app.song_beat_to_seconds(playhead_beat);
    let tracks = crate::group_compose::nest_tracks(song, |track, children| {
        let mut items: Vec<PlanItem> = children.into_iter().map(|c| PlanItem::Track(Box::new(c))).collect();
        items.extend(buckets.remove(&track.id).unwrap_or_default());
        // 可視化は合成画の上 (動画 / 画像 / 字幕の後) に置く。
        for v in crate::video_fx::resolve_track_visualizers(song, track, &rows, mods) {
            vis_ids.push(v.device_id);
            items.push(match vis.picture(&v, song_secs, song.video_resolution) {
                crate::visualizer::VisPicture::Image(image) => PlanItem::Vis { device_id: v.device_id, image },
                crate::visualizer::VisPicture::Figure(frame) => PlanItem::Figure { device_id: v.device_id, frame },
            });
        }
        // 配置 transform はどのトラックでも Transform device から解決 (device が無ければ identity)。
        let transform = crate::video_fx::resolve_track_transform(song, track, &rows, mods);
        let selected = app.cursor_track_id() == Some(track.id);
        if items.is_empty() && !(transform.is_some() && selected) {
            return None;
        }
        let fx = crate::video_fx::resolve_track_effects(song, track, &rows, mods);
        Some(PlanTrack { track_id: track.id, items, transform, fx, selected })
    });

    vis.retain(|id| vis_ids.contains(&id));
    let selection = crate::placement_edit::selection_overlay(app, &rows);
    FramePlan {
        tracks,
        selection,
        master_fx: crate::video_fx::resolve_master_effects(song, &rows, mods),
        fx_secs: song_secs as f32,
        project_resolution: song.video_resolution,
    }
}

/// 1 つの窓 (Renderer) が持つ合成の資源。
pub struct VideoCompositor {
    /// `(source, slot)` ごとの動画フレーム texture `(handle, w, h)`。
    frame_textures: HashMap<(VideoSourceId, u8), (TextureHandle, u32, u32)>,
    /// 画像 (アニメーションは全フレーム)。
    image_textures: HashMap<ImageSourceId, ImageTextures>,
    /// 映像効果の pipeline cache + target pool (frame を跨いで持つ)。
    fx_engine: VideoFxEngine,
    /// 可視化の絵 (device id → texture と、上げた絵)。絵が替わったら上げ直す。
    vis_textures: HashMap<u64, (TextureHandle, std::sync::Arc<crate::visualizer::VisImage>)>,
}

impl Default for VideoCompositor {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoCompositor {
    pub fn new() -> Self {
        Self {
            frame_textures: HashMap::new(),
            image_textures: HashMap::new(),
            fx_engine: VideoFxEngine::new(),
            vis_textures: HashMap::new(),
        }
    }

    /// `plan` の可視化の絵をこの窓の texture へ上げる (替わったものだけ)。映さなくなった device の texture は捨てる。
    pub fn sync_visualizers(&mut self, renderer: &mut Renderer<WinitWindow>, plan: &FramePlan) {
        let mut live = Vec::new();
        for item in plan.items() {
            let PlanItem::Vis { device_id, image } = item else { continue };
            live.push(*device_id);
            match self.vis_textures.get_mut(device_id) {
                Some((_, shown)) if std::sync::Arc::ptr_eq(shown, image) => {}
                Some((handle, shown)) if (shown.width, shown.height) == (image.width, image.height) => {
                    renderer.upload_texture_bgra(*handle, &image.bgra);
                    *shown = std::sync::Arc::clone(image);
                }
                _ => {
                    if let Some((old, _)) = self.vis_textures.remove(device_id) {
                        renderer.destroy_texture(old);
                    }
                    let handle = renderer.create_texture_bgra(image.width, image.height);
                    renderer.upload_texture_bgra(handle, &image.bgra);
                    self.vis_textures.insert(*device_id, (handle, std::sync::Arc::clone(image)));
                }
            }
        }
        let stale: Vec<u64> = self.vis_textures.keys().copied().filter(|id| !live.contains(id)).collect();
        for id in stale {
            if let Some((handle, _)) = self.vis_textures.remove(&id) {
                renderer.destroy_texture(handle);
            }
        }
    }

    /// 画像を (アニメーションなら全フレーム) 上げる。同じ id の再 upload は差し替え。`first` = 同じ画像の先頭フレームを
    /// 同じ renderer に既に載せた texture。
    pub fn upload_image_bgra(
        &mut self,
        renderer: &mut Renderer<WinitWindow>,
        source: ImageSourceId,
        pixels: &ImagePixels,
        first: Option<TextureHandle>,
    ) {
        if let Some(old) = self.image_textures.remove(&source) {
            for h in old.frames {
                renderer.destroy_texture(h);
            }
        }
        self.image_textures.insert(source, ImageTextures::upload(renderer, pixels, first));
    }

    /// 載せてある画像を、同じ renderer の別の持ち主 (画面の書き出し) と共用する。
    pub fn share_images(&self, renderer: &mut Renderer<WinitWindow>) -> HashMap<ImageSourceId, ImageTextures> {
        self.image_textures.iter().filter_map(|(id, t)| Some((*id, t.share(renderer)?))).collect()
    }

    /// decode 済みフレームを `(source, slot)` の texture へ上げる。寸法が同じなら handle を使い回す。
    pub fn upload_frame(
        &mut self,
        renderer: &mut Renderer<WinitWindow>,
        source: VideoSourceId,
        slot_idx: u8,
        frame: &DecodedFrame,
    ) {
        let key = (source, slot_idx);
        let handle = match self.frame_textures.get(&key) {
            Some(&(h, w, ht)) if w == frame.width && ht == frame.height => h,
            _ => {
                if let Some((old, _, _)) = self.frame_textures.remove(&key) {
                    renderer.destroy_texture(old);
                }
                let h = renderer.create_texture_bgra(frame.width, frame.height);
                self.frame_textures.insert(key, (h, frame.width, frame.height));
                h
            }
        };
        renderer.upload_texture_bgra(handle, &frame.bgra);
    }

    /// texture を全部解放する (プロジェクトの切り替え / 窓や重ね表示を閉じる前)。
    pub fn clear_all(&mut self, renderer: &mut Renderer<WinitWindow>) {
        for (_, (h, _, _)) in self.frame_textures.drain() {
            renderer.destroy_texture(h);
        }
        for (_, textures) in self.image_textures.drain() {
            for h in textures.frames {
                renderer.destroy_texture(h);
            }
        }
        for (_, (h, _)) in self.vis_textures.drain() {
            renderer.destroy_texture(h);
        }
        self.fx_engine.clear(renderer);
    }

    /// GPU device が作り直された後。旧 device の handle は destroy せずに捨てる
    /// (死んだ store に触るだけ)。効果エンジンも旧 device のものなので丸ごと差し替える。
    pub fn forget_gpu(&mut self) {
        self.frame_textures.clear();
        self.image_textures.clear();
        self.vis_textures.clear();
        self.fx_engine = VideoFxEngine::new();
    }

    /// plan をこの窓の texture へ引き当てる。texture がまだ無いアイテムは落とす。
    pub fn resolve(&self, plan: &FramePlan) -> Vec<TrackComposite> {
        plan.tracks.iter().filter_map(|t| self.resolve_track(t)).collect()
    }

    fn resolve_track(&self, t: &PlanTrack) -> Option<TrackComposite> {
        let items: Vec<CompositeItem> = t.items.iter().filter_map(|item| self.resolve_item(item)).collect();
        // texture 待ちで空になったトラックは、plan を組むときと同じ述語で落とす。
        if items.is_empty() && !(t.transform.is_some() && t.selected) {
            return None;
        }
        Some(TrackComposite { track_id: t.track_id, items, transform: t.transform, fx: t.fx.clone(), selected: t.selected })
    }

    fn resolve_item(&self, item: &PlanItem) -> Option<CompositeItem> {
        Some(match item {
            PlanItem::Video { key, dest, alpha } => CompositeItem::Quad {
                texture: self.frame_textures.get(key)?.0,
                dest: *dest,
                alpha: *alpha,
                rotation_radians: 0.0,
                flip_h: false,
                flip_v: false,
            },
            PlanItem::Image { source, anim_secs, dest, alpha, rotation_radians, flip_h, flip_v, .. } => CompositeItem::Quad {
                texture: self.image_textures.get(source)?.handle_at(*anim_secs)?,
                dest: *dest,
                alpha: *alpha,
                rotation_radians: *rotation_radians,
                flip_h: *flip_h,
                flip_v: *flip_v,
            },
            PlanItem::Text(tf) => CompositeItem::Text(tf.clone()),
            PlanItem::Vis { device_id, .. } => crate::visualizer::vis_item(self.vis_textures.get(device_id)?.0),
            PlanItem::Figure { device_id, frame } => {
                CompositeItem::Figure { device_id: *device_id, frame: std::sync::Arc::clone(frame) }
            }
            PlanItem::Track(child) => CompositeItem::Track(Box::new(self.resolve_track(child)?)),
        })
    }

    /// `composites` を `scene` の `project_box` (画面 px) へ描く。preview / 本体 / export で同じ
    /// 合成経路 ([`crate::group_compose::composite_and_place`]) を通る。描く窓のフレームごとに
    /// 1 回呼ぶ (空でも。前フレームの効果 target を解放する)。
    pub fn draw(
        &mut self,
        renderer: &mut Renderer<WinitWindow>,
        scene: &mut Scene,
        composites: &[TrackComposite],
        plan: &FramePlan,
        project_box: (f32, f32, f32, f32),
    ) {
        // 前 frame の効果 target を解放 (前 frame は末尾の render() で sample 済み)。描くものが
        // 無くなった frame でも解放するので、ここより前で抜けない。
        self.fx_engine.end_frame(renderer);
        if composites.is_empty() {
            return;
        }
        self.fx_engine.set_time(plan.fx_secs);
        let proj_res = plan.project_resolution;
        if plan.master_fx.is_empty() {
            for tc in composites {
                crate::group_compose::composite_and_place(tc, project_box, proj_res, renderer, &mut self.fx_engine, scene);
            }
            return;
        }
        // マスター映像チェーン: 全トラックを project 解像度の 1 枚に集約 → チェーン順に適用 →
        // project_box へ配置 (export と同一 SSoT)。
        let (pw, ph) = (proj_res.0.max(1), proj_res.1.max(1));
        let content_box = (0.0, 0.0, pw as f32, ph as f32);
        let mut content = Scene::new();
        for tc in composites {
            crate::group_compose::composite_and_place(tc, content_box, proj_res, renderer, &mut self.fx_engine, &mut content);
        }
        match renderer.composite_scene_to_texture(&content, pw, ph) {
            Ok(handle) => {
                let handle = self.fx_engine.apply_chain(
                    renderer,
                    handle,
                    pw,
                    ph,
                    &plan.master_fx,
                    crate::video_fx::MASTER_CHAIN_KEY,
                );
                scene.push_textured_quad(TexturedQuad {
                    rect: Rect::new(project_box.0, project_box.1, project_box.2, project_box.3),
                    texture: handle,
                    alpha: 1.0,
                    uv_min: (0.0, 0.0),
                    uv_max: (1.0, 1.0),
                    clip_rect: None,
                    rotation_radians: 0.0,
                    rotation_pivot: None,
                });
            }
            Err(e) => tracing::warn!(error = %e, "master 映像 composite 失敗"),
        }
    }
}

/// `src` の縦横比で `dst` に収めた箱 (余りは中央寄せ)。`(x, y, w, h)`。
pub fn aspect_fit_rect(dst: (f32, f32), src: (f32, f32)) -> (f32, f32, f32, f32) {
    let (dw, dh) = dst;
    let (sw, sh) = src;
    if sw <= 0.0 || sh <= 0.0 || dw <= 0.0 || dh <= 0.0 {
        return (0.0, 0.0, dw.max(0.0), dh.max(0.0));
    }
    let src_aspect = sw / sh;
    if src_aspect >= dw / dh {
        // 横長: 上下に余り。
        let h = dw / src_aspect;
        (0.0, (dh - h) * 0.5, dw, h)
    } else {
        // 縦長: 左右に余り。
        let w = dh * src_aspect;
        ((dw - w) * 0.5, 0.0, w, dh)
    }
}
