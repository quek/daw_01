//! GPU 映像効果 実行基盤 (docs/plan_video_fx.md §1, §8)。
//!
//! [`common::video_fx`] の宣言的カタログ ([`VideoFxDef`]) を受け取り、トラックの
//! 合成画 (1 枚の RGBA `TextureHandle`) にチェーン順で WGSL fragment パスを
//! ping-pong 適用して、効果適用後の `TextureHandle` を返す。
//!
//! gui_01 #111 で公開された interop primitive (`raw_texture` / `create_render_target`
//! / `device` / `queue`) の上に、daw_01 が**自前の effect pipeline** を組む
//! (効果の定義は daw_01 ドメイン = SSoT、gui_01 は汎用レンダラのまま)。
//!
//! preview (`Renderer<WinitWindow>`) と export (`OffscreenRenderer`) の両方で
//! 同一適用するため、必要な操作を [`VideoFxRenderer`] trait に抽象化し両者へ実装する。
//!
//! ## submit 順序 (gui_01 #111 D2 契約)
//!
//! [`VideoFxEngine::apply_chain`] は効果 chain を **自前 encoder に積んで `queue.submit`
//! してから return** する。呼び出し側はその後で `composite_scene_to_texture` の結果や
//! 効果出力 handle を base scene に push し、`render()` / `render_to_rgba()` を呼ぶ
//! (= 別 submit)。GPU は submit 順に実行するので効果出力は後段 sample より前に完了する。
//!
//! ## パラメータ値ドメイン
//!
//! 映像 param は automation lane に 0..=1 正規化 plain で保存 ([`common::video_fx`]
//! モジュール doc)。[`resolve_track_effects`] が automation + 変調を合成して 0..=1 の
//! 実効値を出し、manifest の min/max で実レンジ値へ展開して uniform に流す。

use std::collections::HashMap;

use common::automation;
use common::model::{
    AutomationLane, AutomationTarget, GroupTransform, MASTER_TRACK_ID, ModRouting, Song, Track,
};
use common::tempo_map::TempoMap;
use common::video_fx::{PassKind, VideoFxCategory, VideoFxDef, VideoFxPass, def_by_id, device_param, param_lane, vis_param};

use crate::visualizer::figure::Flow;
use crate::launcher_time::RowTimeline;

/// chain_key for the master fx chain (track chains use the track id, which is a
/// `u32` and never collides with this reserved value). B9 feedback / r.md #8.
pub const MASTER_CHAIN_KEY: u64 = u64::MAX;

/// 内部用パススルー効果。feedback chain の末で「今フレーム出力」を per-chain の前フレーム
/// target へ退避 (blit) するのに使う (effect は src をそのまま返す)。`pipeline_for` は
/// `&'static VideoFxDef` を要求するので const で持つ。
static HISTORY_BLIT_FX: VideoFxDef = VideoFxDef {
    id: "builtin.video.__history_blit",
    name: "History Blit",
    category: VideoFxCategory::Time,
    params: &[],
    passes: &[VideoFxPass {
        kind: PassKind::Simple,
        wgsl: "fn effect(uv: vec2<f32>, src: vec4<f32>) -> vec4<f32> { return src; }",
    }],
    needs_history: false,
};
use daw_ui_renderer::{OffscreenRenderer, Renderer, TextureHandle};

use daw_ui_platform::WinitWindow;

/// preview / export の両レンダラを効果実行基盤から統一して触るための抽象。
/// gui_01 #111 で公開された interop primitive をそのまま薄く束ねる。
/// GPU 消失中 (r.md #42: スリープ復帰で device lost) は device / queue / target 確保が
/// すべて `None` を返す。効果チェーンはその場合 **何も適用せず入力をそのまま返す**
/// (`apply_chain` の早期 return)。通常 caller はその手前 (`Renderer::is_live()` /
/// `OffscreenRenderer::is_live()`) で弾くので、ここは防御的な二重ガード。
pub trait VideoFxRenderer {
    fn fx_device(&self) -> Option<&wgpu::Device>;
    fn fx_queue(&self) -> Option<&wgpu::Queue>;
    /// `handle` の wgpu テクスチャ (効果シェーダの sample 入力)。destroy 済は `None`。
    fn fx_raw_texture(&self, handle: TextureHandle) -> Option<&wgpu::Texture>;
    /// `RENDER_ATTACHMENT | TEXTURE_BINDING` な target を確保 (caller 管理 = この
    /// engine が pool で frame 跨ぎ使い回し、teardown で destroy)。`(handle, color view)`。
    /// GPU 消失中は `None`。
    fn fx_create_render_target(
        &mut self,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Option<(TextureHandle, wgpu::TextureView)>;
    fn fx_destroy_texture(&mut self, handle: TextureHandle);
    /// 効果 target / base pass の color format (preview = surface、export = Rgba8UnormSrgb)。
    fn fx_format(&self) -> wgpu::TextureFormat;
    /// `scene` を `width × height` の sampleable texture へ合成して handle を返す
    /// (トラック合成画 1 枚化)。preview = `Renderer::composite_scene_to_texture`、
    /// export = `OffscreenRenderer::composite_scene_to_texture`。
    fn fx_composite_scene(
        &mut self,
        scene: &daw_ui_renderer::Scene,
        width: u32,
        height: u32,
    ) -> Result<TextureHandle, daw_ui_renderer::RenderError>;
}

impl VideoFxRenderer for Renderer<WinitWindow> {
    fn fx_device(&self) -> Option<&wgpu::Device> {
        self.device()
    }
    fn fx_queue(&self) -> Option<&wgpu::Queue> {
        self.queue()
    }
    fn fx_raw_texture(&self, handle: TextureHandle) -> Option<&wgpu::Texture> {
        self.raw_texture(handle)
    }
    fn fx_create_render_target(
        &mut self,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Option<(TextureHandle, wgpu::TextureView)> {
        self.create_render_target(width, height, format)
    }
    fn fx_destroy_texture(&mut self, handle: TextureHandle) {
        self.destroy_texture(handle);
    }
    fn fx_format(&self) -> wgpu::TextureFormat {
        self.surface_format()
    }
    fn fx_composite_scene(
        &mut self,
        scene: &daw_ui_renderer::Scene,
        width: u32,
        height: u32,
    ) -> Result<TextureHandle, daw_ui_renderer::RenderError> {
        self.composite_scene_to_texture(scene, width, height)
    }
}

impl VideoFxRenderer for OffscreenRenderer {
    fn fx_device(&self) -> Option<&wgpu::Device> {
        if !self.is_live() {
            return None;
        }
        Some(self.device())
    }
    fn fx_queue(&self) -> Option<&wgpu::Queue> {
        if !self.is_live() {
            return None;
        }
        Some(self.queue())
    }
    fn fx_raw_texture(&self, handle: TextureHandle) -> Option<&wgpu::Texture> {
        self.raw_texture(handle)
    }
    fn fx_create_render_target(
        &mut self,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Option<(TextureHandle, wgpu::TextureView)> {
        if !self.is_live() {
            return None;
        }
        Some(self.create_render_target(width, height, format))
    }
    fn fx_destroy_texture(&mut self, handle: TextureHandle) {
        self.destroy_texture(handle);
    }
    fn fx_format(&self) -> wgpu::TextureFormat {
        self.target_format()
    }
    fn fx_composite_scene(
        &mut self,
        scene: &daw_ui_renderer::Scene,
        width: u32,
        height: u32,
    ) -> Result<TextureHandle, daw_ui_renderer::RenderError> {
        self.composite_scene_to_texture(scene, width, height)
    }
}

/// 振り直したシード (実値)。`current` とは必ず違う値を返す (押しても変わらない、が起きない)。
#[must_use]
pub fn random_seed(current: Option<f32>) -> f32 {
    let n = u32::from(common::video_fx::SEED_MAX) + 1;
    let r = common::model::fresh_nonzero_id();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seed = match current {
        Some(c) => (c as u32 + 1 + (r % u64::from(n - 1)) as u32) % n,
        None => (r % u64::from(n)) as u32,
    };
    seed as f32
}

/// チェーン上の 1 効果の **実効パラメータ**。`def` はカタログ定義、`params` は
/// `def.params` と同順の **実レンジ値** (automation + 変調を 0..=1 で合成後に展開)。
#[derive(Clone, Debug)]
pub struct ResolvedEffect {
    pub def: &'static VideoFxDef,
    /// `def.params[i]` に対応する実レンジ値。長さ = `def.params.len()`。
    pub params: Vec<f32>,
}

/// 1 枚の絵にかける効果の列と、その時刻。
#[derive(Clone, Debug, Default)]
pub struct TimedChain {
    pub effects: Vec<ResolvedEffect>,
    /// 時間系効果の `P.time` (秒、曲の時間)。
    pub secs: f32,
}

/// 1 video device の全 param を **実レンジ値**列に解決する（automation lane の default/curve
/// ⊕ 変調を 0..=1 で合成 → manifest の実レンジへ展開）。`lanes` / `mod_routings` は track の
/// （`track.automation_lanes` / `track.mod_routings`）か master の（`song.song_lanes` /
/// `song.song_mod_routings`）。lane が無い param は `device` の持つ値。
#[allow(clippy::too_many_arguments)]
fn resolve_device_real_params(
    song: &Song,
    row_track: u32,
    lanes: &[AutomationLane],
    mod_routings: &[ModRouting],
    device: &common::model::PluginInstance,
    def: &VideoFxDef,
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> Vec<f32> {
    def.params
        .iter()
        .map(|p| {
            let target = AutomationTarget::PluginParam {
                device_id: device.id,
                param_id: p.id,
                legacy_device_index: None,
            };
            // base = lane の default/curve (0..=1)、無ければ device の持つ値 (0..=1)。
            // r.md #87: lane の値はレーン行の主導権で供給元が変わる (アレンジ行は
            // song 拍で `lane.clips`、ランチャー行はセル 1 つ、停止中は既定値)。
            let lane = param_lane(device.id, p.id, lanes);
            // レーンのある間は、つまみの値もレーンの既定値が持つ。
            let fixed = lane.map_or_else(|| device_param(device, p), |l| l.default_value);
            let base = rows.param_value(row_track, lane, song, fixed);
            // 変調を 0..=1 領域で合成 (PluginParam は plain==norm なので恒等)。
            let eff_norm = automation::apply_modulation_with_plane(
                &target,
                base,
                mod_routings,
                mod_plane,
            );
            p.kind.norm_to_real(eff_norm)
        })
        .collect()
}

/// 合成した 1 枚に shader をかける効果の定義。配置 (合成段の GroupTransform) と可視化 (絵の素材)、字幕は `None`。
#[must_use]
pub fn shader_def(plugin_id: &str) -> Option<&'static VideoFxDef> {
    def_by_id(plugin_id).filter(|def| !matches!(def.category, VideoFxCategory::Transform | VideoFxCategory::Visualize))
}

/// `devices` 列のうち映像効果 device を [`ResolvedEffect`] に解決する共通ロジック。
/// Transform 配置 device は除外（GPU シェーダではない）。track / master で共有。
#[allow(clippy::too_many_arguments)]
fn resolve_video_chain(
    song: &Song,
    row_track: u32,
    devices: &[common::model::Device],
    lanes: &[AutomationLane],
    mod_routings: &[ModRouting],
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> Vec<ResolvedEffect> {
    let mut out = Vec::new();
    // r.md #110: Parallel の中の映像 FX も pre-order (= 信号順) で直列に適用する
    // (映像を並列合成はしない、`docs/plan_parallel.md` §6.4)。 bypass 中の Parallel は
    // 中身ごと外れる。
    for inst in common::model::plugins(devices) {
        if common::model::bypassed_by_parallel(devices, inst.id) {
            continue;
        }
        // r.md #105: bypass 中の映像 FX は解決しない (= 音声 chain の素通しと同じ)。
        if !inst.ports.is_video() || inst.bypassed {
            continue;
        }
        let Some(def) = shader_def(&inst.plugin_id) else {
            continue;
        };
        let params = resolve_device_real_params(
            song, row_track, lanes, mod_routings, inst, def, rows, mod_plane,
        );
        out.push(ResolvedEffect { def, params });
    }
    out
}

/// 抽象図形の「動きの速さ」のアレンジの線を、曲頭から再生位置 (曲の時刻 `song_secs`) まで積分したもの。`tempo` = テンポカーブの
/// ある曲のテンポ表。
fn speed_flow(
    song: &Song,
    inst: &common::model::PluginInstance,
    param: &common::video_fx::VideoFxParam,
    lanes: &[AutomationLane],
    rows: &RowTimeline<'_>,
    song_secs: f64,
    tempo: Option<&TempoMap>,
) -> Flow {
    let real = |norm: f64| param.kind.norm_to_real(norm);
    let Some(lane) = param_lane(inst.id, param.id, lanes) else { return Flow::steady(real(device_param(inst, param))) };
    if lane.clips.is_empty() || !lane.enabled {
        return Flow::steady(real(lane.default_value));
    }
    let beat_secs = 60.0 / f64::from(song.bpm.max(1.0));
    let beat_at = |secs: f64| match tempo {
        // 再生位置は、いまの値を引くのと同じ拍で引く (秒から戻すと丸めで段差の反対側に落ちることがある)。
        _ if secs >= song_secs => rows.playhead_beat(),
        Some(map) => map.seconds_to_beat(secs),
        None => secs / beat_secs,
    };
    let speed_at = |secs: f64| f64::from(real(automation::lane_value_at(lane, &song.clip_contents, beat_at(secs))));
    Flow::integrate(song_secs, speed_at)
}

/// トラックの可視化 device (`docs/plan_daw_screen_mv.md` P4) を、このフレームの実値で解決する。bypass 中
/// (と bypass 中の Parallel の中) は映さない。`song_secs` = 再生位置の曲の時刻、`tempo` = テンポカーブのある曲のテンポ表。
#[must_use]
pub fn resolve_track_visualizers(
    song: &Song,
    track: &Track,
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
    song_secs: f64,
    tempo: Option<&TempoMap>,
) -> Vec<crate::visualizer::VisualizerFrame> {
    common::video_fx::active_visualizers(song, track)
        .filter_map(|(inst, kind)| {
            let def = def_by_id(&inst.plugin_id)?;
            let params = resolve_device_real_params(
                song,
                track.id,
                &track.automation_lanes,
                &track.mod_routings,
                inst,
                def,
                rows,
                mod_plane,
            );
            let mut style = crate::visualizer::VisLook::from_params(kind, def, &params);
            if let crate::visualizer::VisLook::Figure(st) = &mut style
                && let Some(param) = def.param_index(vis_param::SPEED).map(|i| &def.params[i])
            {
                st.flow = speed_flow(song, inst, param, &track.automation_lanes, rows, song_secs, tempo);
            }
            Some(crate::visualizer::VisualizerFrame {
                device_id: inst.id,
                kind,
                style,
            })
        })
        .collect()
}

/// トラックの video device チェーンを解決して [`ResolvedEffect`] 列を返す。
#[must_use]
pub fn resolve_track_effects(
    song: &Song,
    track: &Track,
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> Vec<ResolvedEffect> {
    resolve_video_chain(
        song,
        track.id,
        &track.devices,
        &track.automation_lanes,
        &track.mod_routings,
        rows,
        mod_plane,
    )
}

/// マスター映像チェーン（`Song.master_fx_chain` の映像 device）を解決する。
/// automation / 変調は master 流儀の `song_lanes` / `song_mod_routings`（`song_lanes` と同じ
/// 「master 固有データは Song 直下」）。DAW の画面 1 枚へ作用する (`docs/plan_daw_screen_mv.md` §6)。重ねた映像には
/// かからない (映像全体への効果はグループトラックに挿す)。
#[must_use]
pub fn resolve_master_effects(
    song: &Song,
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> Vec<ResolvedEffect> {
    resolve_video_chain(
        song,
        MASTER_TRACK_ID,
        &song.master_fx_chain,
        &song.song_lanes,
        &song.song_mod_routings,
        rows,
        mod_plane,
    )
}

/// トラックの配置 [`GroupTransform`] を解決する（無ければ `None`）。
/// 「動かす変形」をチェーン上の Transform device に一本化。device が刺さっている
/// トラックだけ（立ち絵 group も通常トラックも）変換が効く（device を抜けば変換なし）。
/// 値・automation・変調は purpose-built な [`GroupTransform`] 系（`group_active_transform`、
/// log スケール・AE 流アンカー・実績あり）をそのまま使う。合成段（`composite_and_place`）が
/// approach X の配置に使う。
#[must_use]
pub fn resolve_track_transform(
    song: &Song,
    track: &Track,
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> Option<GroupTransform> {
    let has_transform_device = track
        .plugins()
        .any(|d| d.plugin_id == common::video_fx::TRANSFORM_ID && !d.bypassed && !common::model::bypassed_by_parallel(&track.devices, d.id));
    if !has_transform_device {
        return None;
    }
    crate::group_compose::group_active_transform(track, song, rows, mod_plane)
}

// ============================================================================
// GPU 実行基盤
// ============================================================================

/// 効果 pipeline のキャッシュキー: 効果 id + パス index + 出力 format。
#[derive(Clone, PartialEq, Eq, Hash)]
struct PipelineKey {
    id: &'static str,
    pass: usize,
    format: wgpu::TextureFormat,
}

/// 効果 target の 1 枚 (color attachment view 付き)。1 frame の間 `in_use` の target は
/// 他の `apply_chain` 呼び出しに払い出さない (= gui_01 `CompositePool` と同じ「同 cycle 内は
/// 別 target」方式)。これが無いと、遅延描画 (frame 末に 1 回 render) 環境で同寸の効果レイヤーが
/// 複数あると後の呼び出しが前の出力 target を上書きし、全レイヤーが最後の効果出力を表示してしまう
/// (動画クロスフェード等で発症)。`idle` は連続未使用 frame 数 (退避判定)。
struct PoolTarget {
    handle: TextureHandle,
    /// color attachment 用 view (描画先)。sample は `raw_texture(handle)` から別 view を作る。
    view: wgpu::TextureView,
    in_use: bool,
    idle: u32,
}

/// `(width, height)` ごとの target 群 (frame 跨ぎ使い回し、同 frame 内は in_use で分離)。
struct SizePool {
    format: wgpu::TextureFormat,
    targets: Vec<PoolTarget>,
}

/// feedback (history) チェーンの前フレーム出力を保持する永続 target (B9 feedback / r.md #8)。
/// pool と違い `end_frame` で解放せず frame を跨いで生き残る (= 残像の蓄積元)。`apply_chain`
/// が chain 末で今フレームの出力をここへ退避し、次フレームの `history(uv)` がこれを読む。
/// `idle` は連続未使用 frame 数 (使われなくなった chain の target を `end_frame` で破棄)。
struct HistoryTarget {
    handle: TextureHandle,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    idle: u32,
}

/// 効果実行基盤。pipeline cache + sampler + bind group layout + target pool を所有。
/// preview / export がそれぞれ 1 つ持つ (renderer に紐づくライフサイクル)。caller は frame ごとに
/// [`VideoFxEngine::end_frame`] を 1 回呼んで in_use を解放する (= gui_01 の `end_cycle` 相当)。
#[derive(Default)]
pub struct VideoFxEngine {
    /// 遅延初期化 (最初の `apply_chain` で device から作る)。
    common: Option<CommonGpu>,
    pipelines: HashMap<PipelineKey, wgpu::RenderPipeline>,
    /// key は target の **(width, height)**。device/slot の positional 参照ではないので
    /// 不変条件 1 (安定 id addressing) の対象外。寸法が同じ target を使い回すための pool。
    pool: HashMap<(u32, u32), SizePool>, // arch-lint: allow-positional-key
    /// chain_key (= track id / master) ごとの前フレーム出力 target (feedback history)。
    /// `apply_chain` が needs_history チェーンで維持・bind する (B9 feedback / r.md #8)。
    history_targets: HashMap<u64, HistoryTarget>,
    /// 効果シェーダの `P.time`（秒）。ノイズ/スキャンライン/時間系効果の
    /// アニメに使う。preview/export 一致のため wall-clock でなく song 時間（playhead_beat ×
    /// 60/bpm）を caller が毎 frame [`set_time`](Self::set_time) で渡す。
    current_time: f32,
    /// 前 frame からの Δtime（秒、song 時間）。[`set_time`] が差分から算出。
    /// feedback 効果 (Echo Trails) の減衰を frame-rate 非依存にするため
    /// `pow(decay, dt * 60)` で使う (r.md #8 M4)。seek/jump は clamp でガード。
    frame_dt: f32,
    /// 音に反応する抽象図形 (`docs/plan_vis_figures.md`)。
    pub figures: crate::visualizer::gpu::FigureGpu,
}

/// device に紐づく共有リソース (sampler + bind group layout)。
struct CommonGpu {
    sampler: wgpu::Sampler,
    /// binding 0=src texture, 1=sampler, 2=uniform。
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
}

impl VideoFxEngine {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 効果シェーダの `P.time`（秒）を設定する。caller が毎 frame、
    /// 合成（`apply_chain`）の前に song 時間（`playhead_beat * 60/bpm`）を渡す。
    /// preview/export で同じ song 時間を渡せば時間系効果も一致する。
    pub fn set_time(&mut self, secs: f32) {
        // Echo Trails 等 feedback 効果の減衰を frame-rate 非依存にするための Δtime
        // (r.md #8 M4)。seek/jump/逆再生を [0, 0.1s] に clamp (巨大 dt で trail が
        // 一気に飛ぶ / 負値で増幅するのを防ぐ)。
        self.frame_dt = (secs - self.current_time).clamp(0.0, 0.1);
        self.current_time = secs;
    }

    /// target (前フレームの残像も) だけを捨てる。pipeline は残すので、次に使うときに shader を組み直さない。
    pub fn release_targets<R: VideoFxRenderer>(&mut self, r: &mut R) {
        for (_, sp) in self.pool.drain() {
            for t in sp.targets {
                r.fx_destroy_texture(t.handle);
            }
        }
        self.release_history(r);
    }

    /// 前フレームの残像を捨てる。
    pub fn release_history<R: VideoFxRenderer>(&mut self, r: &mut R) {
        for (_, ht) in self.history_targets.drain() {
            r.fx_destroy_texture(ht.handle);
        }
    }

    /// pool / pipeline を全破棄 (renderer teardown / format 変更時)。target handle を
    /// renderer から destroy する。
    pub fn clear<R: VideoFxRenderer>(&mut self, r: &mut R) {
        self.release_targets(r);
        self.pipelines.clear();
        self.figures.clear(r);
    }

    fn ensure_common(&mut self, device: &wgpu::Device) -> &CommonGpu {
        self.common.get_or_insert_with(|| {
            let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("video_fx sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Nearest,
                ..Default::default()
            });
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("video_fx bind group layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    // binding 3 = 前フレーム出力 (feedback history)。`needs_history` 効果が
                    // `history(uv)` で読む (B9 feedback / r.md #8)。それ以外の効果は宣言
                    // しないので未使用 (wgpu はレイアウトの未使用 binding を許容)。bind group
                    // は常にこの binding を埋める (history 効果は前フレーム target、それ以外は
                    // 入力 texture を dummy として)。
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                ],
            });
            let pipeline_layout =
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("video_fx pipeline layout"),
                    bind_group_layouts: &[Some(&layout)],
                    immediate_size: 0,
                });
            CommonGpu { sampler, layout, pipeline_layout }
        })
    }

    fn pipeline_for(
        &mut self,
        device: &wgpu::Device,
        def: &'static VideoFxDef,
        pass: usize,
        format: wgpu::TextureFormat,
    ) -> wgpu::RenderPipeline {
        let key = PipelineKey { id: def.id, pass, format };
        if let Some(p) = self.pipelines.get(&key) {
            return p.clone();
        }
        let pipeline_layout = self.ensure_common(device).pipeline_layout.clone();
        let wgsl = assemble_module(def, pass);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(def.id),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(def.id),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.insert(key.clone(), pipeline.clone());
        pipeline
    }

    /// `(w, h, format)` の未使用 target を 1 枚払い出す (なければ作成、format 不一致なら作り直し)。
    /// 払い出した target は frame 内 `in_use` になり、[`end_frame`](Self::end_frame) まで他の
    /// `apply_chain` 呼び出しへ再払い出しされない (= 遅延描画でも各レイヤーの効果出力が衝突しない)。
    ///
    /// GPU 消失中 (r.md #42) は新規 target を作れないので `None`。
    fn acquire<R: VideoFxRenderer>(
        &mut self,
        r: &mut R,
        w: u32,
        h: u32,
        format: wgpu::TextureFormat,
    ) -> Option<(TextureHandle, wgpu::TextureView)> {
        let sp = self
            .pool
            .entry((w, h))
            .or_insert_with(|| SizePool { format, targets: Vec::new() });
        if sp.format != format {
            for t in sp.targets.drain(..) {
                r.fx_destroy_texture(t.handle);
            }
            sp.format = format;
        }
        if let Some(t) = sp.targets.iter_mut().find(|t| !t.in_use) {
            t.in_use = true;
            t.idle = 0;
            return Some((t.handle, t.view.clone()));
        }
        let (handle, view) = r.fx_create_render_target(w, h, format)?;
        sp.targets.push(PoolTarget { handle, view: view.clone(), in_use: true, idle: 0 });
        Some((handle, view))
    }

    /// frame ごとに 1 回呼ぶ (preview は `render` 前の冒頭、export は build_frame_scene 冒頭)。
    /// 全 target の `in_use` を解放し、一定 frame 連続未使用の target を破棄する
    /// (gui_01 `CompositePool::end_cycle` 相当: VRAM の無限増加を防ぐ)。
    pub fn end_frame<R: VideoFxRenderer>(&mut self, r: &mut R) {
        const MAX_IDLE: u32 = 120;
        self.figures.end_frame(r);
        for sp in self.pool.values_mut() {
            let mut i = 0;
            while i < sp.targets.len() {
                let t = &mut sp.targets[i];
                if t.in_use {
                    t.in_use = false;
                    t.idle = 0;
                    i += 1;
                } else {
                    t.idle += 1;
                    if t.idle > MAX_IDLE {
                        let h = t.handle;
                        sp.targets.remove(i);
                        r.fx_destroy_texture(h);
                    } else {
                        i += 1;
                    }
                }
            }
        }
        self.pool.retain(|_, sp| !sp.targets.is_empty());

        // feedback history targets: apply_chain が今 frame 使ったものは idle=0 に戻る。
        // 連続 MAX_IDLE frame 使われなかった chain (= もう存在しない track / feedback 効果が
        // 外された) の前フレーム target を破棄して VRAM を解放する。
        self.history_targets.retain(|_, ht| {
            ht.idle += 1;
            if ht.idle > MAX_IDLE {
                r.fx_destroy_texture(ht.handle);
                false
            } else {
                true
            }
        });
    }

    /// `src` (トラック合成画) に `chain` をチェーン順 (ping-pong) で適用し、結果の
    /// `TextureHandle` を返す。`chain` が空 / 実行可能パスが無いときは `src` をそのまま返す。
    ///
    /// 効果 chain は自前 encoder に積んで `queue.submit` してから return する
    /// (gui_01 #111 D2 契約)。返る handle は engine 所有の pool target (caller は
    /// destroy しない、次の `apply_chain` まで有効)。
    pub fn apply_chain<R: VideoFxRenderer>(
        &mut self,
        r: &mut R,
        src: TextureHandle,
        width: u32,
        height: u32,
        chain: &[ResolvedEffect],
        // 前フレーム target を引く安定キー (track id / [`MASTER_CHAIN_KEY`])。feedback
        // (history) チェーンのみ参照 (B9 feedback / r.md #8)。
        chain_key: u64,
    ) -> TextureHandle {
        // 実行可能パスを平坦化。Simple / SeparableBlur (H/V) / History は全て 1-in-1-out なので
        // 同じ ping-pong 経路で実行できる (assemble_module がパス種別ごとに WGSL を生成)。
        // History パスは binding 3 (前フレーム出力) を `history(uv)` で読む。
        let mut passes: Vec<(&'static VideoFxDef, usize, &[f32])> = Vec::new();
        for eff in chain {
            for (pi, pass) in eff.def.passes.iter().enumerate() {
                if matches!(
                    pass.kind,
                    PassKind::Simple | PassKind::SeparableBlur { .. } | PassKind::History
                ) {
                    passes.push((eff.def, pi, &eff.params));
                }
            }
        }
        if passes.is_empty() || width == 0 || height == 0 {
            return src;
        }

        let format = r.fx_format();
        // GPU 消失中 (r.md #42) は効果を適用せず入力をそのまま返す。通常は caller が
        // `is_live()` で手前を弾くので、ここは防御的な二重ガード。
        let (Some(device), Some(queue)) = (r.fx_device().cloned(), r.fx_queue().cloned()) else {
            return src;
        };
        // feedback (history) チェーンなら per-chain の前フレーム target を確保 (無ければ作成、
        // 寸法変化で作り直し)。History パスはこの target を `history(uv)` で読み、chain 末で
        // 今フレーム出力をここへ退避する。それ以外のチェーンでは binding 3 は入力 texture を
        // dummy として埋める (シェーダが binding 3 を宣言しないので無視される)。
        let needs_hist = chain.iter().any(|e| e.def.needs_history);
        let hist_view = if needs_hist {
            self.ensure_history_target(r, chain_key, width, height, format)
        } else {
            None
        };
        // この呼び出し専用の出力 target を確保 (frame 内 in_use で他レイヤーと分離)。単一パスは
        // 1 枚、複数パスは ping-pong 用に 2 枚。返した handle は end_frame まで上書きされないので、
        // 遅延描画 (frame 末に 1 回 render) でも同寸の他レイヤーと衝突しない。
        let Some(t0) = self.acquire(r, width, height, format) else {
            return src;
        };
        let t1 = if passes.len() > 1 {
            match self.acquire(r, width, height, format) {
                Some(t) => Some(t),
                None => return src,
            }
        } else {
            None
        };
        let sampler = self.ensure_common(&device).sampler.clone();

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("video_fx chain"),
        });

        let texel = [1.0 / width as f32, 1.0 / height as f32];
        let resolution = [width as f32, height as f32];

        let mut input = src;
        let mut use_t0 = true; // 次の出力先は t0?
        for (def, pass_idx, params) in passes {
            let pipeline = self.pipeline_for(&device, def, pass_idx, format);
            let (out_handle, out_view) = if use_t0 {
                (t0.0, &t0.1)
            } else {
                let t1 = t1.as_ref().expect("t1 は複数パス時に確保済み");
                (t1.0, &t1.1)
            };

            // 入力テクスチャ view (gui_01 #111 D3: handle→texture を clone して借用衝突回避)。
            let Some(in_tex) = r.fx_raw_texture(input).cloned() else {
                // 入力 texture が消えている (想定外)。silent に落とさず log してから元 src を返す
                // (feedback_verify_actual_content: 視覚回帰を観測可能にする)。
                tracing::warn!(
                    effect = def.id,
                    pass = pass_idx,
                    "video_fx: input texture missing mid-chain; effect dropped"
                );
                return src;
            };
            let in_view = in_tex.create_view(&wgpu::TextureViewDescriptor::default());
            // binding 3 = 前フレーム出力。feedback チェーンは前フレーム target、それ以外は
            // 入力 texture を dummy として埋める (シェーダ未宣言なので無視される)。
            let b3_view = hist_view.as_ref().unwrap_or(&in_view);

            let ubuf =
                make_uniform_buffer(&device, def, params, resolution, texel, self.current_time, self.frame_dt);
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(def.id),
                layout: &self.ensure_common(&device).layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&in_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: ubuf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(b3_view),
                    },
                ],
            });

            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some(def.id),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: out_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &bind, &[]);
                pass.draw(0..3, 0..1);
            }

            input = out_handle;
            use_t0 = !use_t0;
        }

        // feedback: 今フレームの最終出力を前フレーム target へ退避 (= 次フレームの
        // `history(uv)`)。History パスは上のループで OLD content を読み終えており、同一
        // encoder 内なので pass 間 barrier 後にここで安全に上書きできる。passthrough
        // pipeline で blit する (binding 3 は使わないので final 自身を dummy に埋める)。
        if let Some(hist_view) = &hist_view
            && let Some(final_tex) = r.fx_raw_texture(input).cloned()
        {
            let final_view = final_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let blit_pipeline = self.pipeline_for(&device, &HISTORY_BLIT_FX, 0, format);
            let blit_ubuf = make_uniform_buffer(
                &device,
                &HISTORY_BLIT_FX,
                &[],
                resolution,
                texel,
                self.current_time,
                self.frame_dt,
            );
            let blit_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video_fx history blit"),
                layout: &self.ensure_common(&device).layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&final_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: blit_ubuf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&final_view),
                    },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video_fx history blit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: hist_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&blit_pipeline);
            pass.set_bind_group(0, &blit_bind, &[]);
            pass.draw(0..3, 0..1);
        }

        queue.submit(std::iter::once(encoder.finish()));
        input
    }

    /// feedback chain の前フレーム target を取得 (無ければ作成、寸法変化で作り直し)。今 frame
    /// 使われたので `idle` を 0 に戻す。返り値はサンプル (history) / 描画 (blit 退避) 兼用 view。
    /// GPU 消失中 (r.md #42) は作成できないので `None` (= feedback 無しで描く)。
    fn ensure_history_target<R: VideoFxRenderer>(
        &mut self,
        r: &mut R,
        chain_key: u64,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Option<wgpu::TextureView> {
        let recreate = self
            .history_targets
            .get(&chain_key)
            .is_none_or(|ht| ht.width != width || ht.height != height);
        if recreate {
            if let Some(old) = self.history_targets.remove(&chain_key) {
                r.fx_destroy_texture(old.handle);
            }
            let (handle, view) = r.fx_create_render_target(width, height, format)?;
            self.history_targets
                .insert(chain_key, HistoryTarget { handle, view, width, height, idle: 0 });
        }
        let ht = self
            .history_targets
            .get_mut(&chain_key)
            .expect("history target just ensured");
        ht.idle = 0;
        Some(ht.view.clone())
    }
}

/// uniform buffer を `def` の param 表 + prelude (resolution/texel/time) から組む。
/// レイアウトは [`assemble_module`] が生成する `Params` 構造体と一致させる:
/// `[res.x, res.y, texel.x, texel.y, time, 0, 0, 0, p0, p1, ...]` を 4 float (16B) 境界へ pad。
fn make_uniform_buffer(
    device: &wgpu::Device,
    def: &VideoFxDef,
    params: &[f32],
    resolution: [f32; 2],
    texel: [f32; 2],
    time: f32,
    dt: f32,
) -> wgpu::Buffer {
    let mut data: Vec<f32> = Vec::with_capacity(8 + def.params.len() + 3);
    data.extend_from_slice(&[resolution[0], resolution[1], texel[0], texel[1]]);
    data.push(time); // P.time（秒）。ノイズ/スキャンライン等の時間系効果用。
    data.push(dt); // P.dt（秒）。feedback 減衰の frame-rate 正規化用 (r.md #8 M4)。
    data.extend_from_slice(&[0.0, 0.0]); // pad1..2 (prelude を 8 float = 32B に)
    for (i, _p) in def.params.iter().enumerate() {
        data.push(params.get(i).copied().unwrap_or(0.0));
    }
    while !data.len().is_multiple_of(4) {
        data.push(0.0);
    }
    let mut bytes: Vec<u8> = Vec::with_capacity(data.len() * 4);
    for f in &data {
        bytes.extend_from_slice(&f.to_ne_bytes());
    }
    device.create_buffer_init_compat(&bytes)
}

/// `def` の `pass` 番目を標準ハーネス (頂点シェーダ + bind group + `Params` uniform) で
/// 包んで完全な WGSL モジュールにする。uniform レイアウトは [`make_uniform_buffer`] と一致
/// (prelude 8 float → params)。trailer (`@fragment`) はパス種別で分岐:
/// - [`PassKind::Simple`] / [`PassKind::History`]: effect-body (`fn effect(uv, src)`) を呼ぶ。
/// - [`PassKind::SeparableBlur`]: 1 軸ガウシアンブラーを engine が生成 (body は使わない。
///   半径は def の第 1 param)。plan_video_fx §1.2 の共有プリミティブ。
#[must_use]
pub fn assemble_module(def: &VideoFxDef, pass: usize) -> String {
    let mut param_fields = String::new();
    for p in def.params {
        param_fields.push_str(&format!("    {}: f32,\n", p.key));
    }
    // params を 4 float 境界へ pad (uniform struct size を 16B 倍数に)。
    let mut tail = (8 + def.params.len()) % 4;
    if tail != 0 {
        tail = 4 - tail;
    }
    let mut tail_fields = String::new();
    for i in 0..tail {
        tail_fields.push_str(&format!("    _tail{i}: f32,\n"));
    }
    // 共有プレリュード: Params uniform + bind group + sample() + 全画面三角形頂点シェーダ。
    let prelude = format!(
        r#"struct Params {{
    resolution: vec2<f32>,
    texel: vec2<f32>,
    time: f32,
    dt: f32,
    _pad1: f32,
    _pad2: f32,
{param_fields}{tail_fields}}};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_samp: sampler;
@group(0) @binding(2) var<uniform> P: Params;

fn sample(uv: vec2<f32>) -> vec4<f32> {{
    return textureSampleLevel(src_tex, src_samp, uv, 0.0);
}}

struct VsOut {{
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {{
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let xy = corners[vi];
    var out: VsOut;
    out.pos = vec4<f32>(xy, 0.0, 1.0);
    out.uv = vec2<f32>((xy.x + 1.0) * 0.5, 1.0 - (xy.y + 1.0) * 0.5);
    return out;
}}
"#
    );
    // パス種別ごとの trailer。
    let trailer = match def.passes[pass].kind {
        PassKind::SeparableBlur { horizontal } => {
            // 1 軸の分離ガウシアン。半径 (px) は def の第 1 param。sigma = radius/3 (3σ rule)。
            let axis = if horizontal {
                "vec2<f32>(P.texel.x, 0.0)"
            } else {
                "vec2<f32>(0.0, P.texel.y)"
            };
            let radius_key = def.params.first().map_or("radius", |p| p.key);
            format!(
                r#"
@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {{
    let radius = max(P.{radius_key}, 0.0);
    if (radius < 0.5) {{
        return sample(in.uv);
    }}
    let sigma = max(radius / 3.0, 0.5);
    let two_s2 = 2.0 * sigma * sigma;
    let dir = {axis};
    let r = i32(min(ceil(radius), 96.0));
    var acc = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var i = -r; i <= r; i = i + 1) {{
        let fi = f32(i);
        let w = exp(-(fi * fi) / two_s2);
        acc = acc + sample(in.uv + dir * fi) * w;
        wsum = wsum + w;
    }}
    return acc / max(wsum, 1e-5);
}}
"#
            )
        }
        // Simple は effect-body をそのまま呼ぶ標準 trailer。
        PassKind::Simple => {
            let body = def.passes[pass].wgsl;
            format!(
                r#"
{body}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {{
    return effect(in.uv, sample(in.uv));
}}
"#
            )
        }
        // History は前フレーム出力 (binding 3) を `history(uv)` で読めるよう、binding 宣言と
        // ヘルパを effect-body の前に注入する (B9 feedback / r.md #8)。executor は apply_chain で
        // この binding に per-chain の前フレーム target を bind し、chain 末で出力を退避する。
        PassKind::History => {
            let body = def.passes[pass].wgsl;
            format!(
                r#"
@group(0) @binding(3) var hist_tex: texture_2d<f32>;

fn history(uv: vec2<f32>) -> vec4<f32> {{
    return textureSampleLevel(hist_tex, src_samp, uv, 0.0);
}}

{body}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {{
    return effect(in.uv, sample(in.uv));
}}
"#
            )
        }
    };
    format!("{prelude}{trailer}")
}

/// `wgpu::util::DeviceExt::create_buffer_init` 相当 (util feature 非依存の薄い helper)。
trait DeviceCreateBufferInit {
    fn create_buffer_init_compat(&self, contents: &[u8]) -> wgpu::Buffer;
}
impl DeviceCreateBufferInit for wgpu::Device {
    fn create_buffer_init_compat(&self, contents: &[u8]) -> wgpu::Buffer {
        // uniform buffer (COPY_DST 無しでも mapped_at_creation で初期値を書ける)。
        let buf = self.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video_fx uniform"),
            size: contents.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM,
            mapped_at_creation: true,
        });
        buf.slice(..).get_mapped_range_mut().copy_from_slice(contents);
        buf.unmap();
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::video_fx::builtin_video_fx;

    #[test]
    fn assemble_is_balanced_and_contains_entrypoints() {
        for def in builtin_video_fx() {
            for pass in 0..def.passes.len() {
                let src = assemble_module(def, pass);
                assert!(src.contains("fn vs_main"), "{} missing vs", def.id);
                assert!(src.contains("fn fs_main"), "{} missing fs", def.id);
                // SeparableBlur は engine 生成 fragment で effect-body を持たない。
                if matches!(def.passes[pass].kind, PassKind::Simple | PassKind::History) {
                    assert!(src.contains("fn effect"), "{} body missing effect()", def.id);
                }
                assert_eq!(
                    src.matches('{').count(),
                    src.matches('}').count(),
                    "{} brace imbalance",
                    def.id
                );
                // param key が Params 構造体に出る。
                for p in def.params {
                    assert!(
                        src.contains(&format!("{}: f32", p.key)),
                        "{}: param {} not in Params",
                        def.id,
                        p.key
                    );
                }
            }
        }
    }

    /// 変調やランチャーのセルが「動きの速さ」を動かしたときの絵のずれは、曲のどこでも同じ大きさ (曲の後ろほど跳ばない)。
    #[test]
    fn a_moved_speed_shifts_the_shape_by_the_same_amount_anywhere() {
        use common::model::{
            AutomationClip, AutomationContent, AutomationPoint, ClipContent, Device, LaunchSettings, PluginInstance, Polarity,
            RowPlayback, SessionAutomationClip,
        };
        use common::plugin_format::PluginFormat;
        const DEVICE: u64 = 9;
        const NORM: f64 = 0.6;
        let def = def_by_id("builtin.video.vis_orb").expect("Orb");
        let speed = def.params.iter().find(|p| p.key == vis_param::SPEED).expect("動きの速さ");
        let target = AutomationTarget::PluginParam { device_id: DEVICE, param_id: speed.id, legacy_device_index: None };
        let still = || {
            let mut device = PluginInstance::with_ports(def.id.into(), PluginFormat::Builtin, common::port_config::PortConfig::default());
            device.id = DEVICE;
            Song { tracks: vec![Track { id: 1, devices: vec![Device::Plugin(device)], ..Track::default() }], ..Song::default() }
        };
        let modulated = {
            let mut song = still();
            song.tracks[0].mod_routings = vec![ModRouting {
                id: 1,
                source_id: 5,
                target: target.clone(),
                depth: (NORM - speed.kind.default_norm()) as f32,
                polarity: Polarity::Unipolar,
                enabled: true,
            }];
            song
        };
        let launched = {
            let mut song = still();
            let point = AutomationPoint { id: 1, time_beat: 0.0, value: NORM, ..AutomationPoint::default() };
            let curve = AutomationContent { next_point_id: 2, points: vec![point] };
            let content_id = song.alloc_content(ClipContent::Automation(curve), String::new());
            let clip = AutomationClip { id: 1, length_beats: 4.0, content_id, ..AutomationClip::default() };
            let mut lane = AutomationLane::new(target.clone(), speed.kind.default_norm());
            lane.session_clips.push(SessionAutomationClip { scene_id: 1, clip, launch: LaunchSettings::default() });
            lane.launcher = RowPlayback::Launcher { clip_id: 1 };
            song.tracks[0].automation_lanes = vec![lane];
            song
        };
        let mut plane = common::mod_plane::ModPlane::with_capacity(1, 0);
        plane.push(5, 1.0);
        let position = |song: &Song, secs: f64| {
            let rows = RowTimeline::preview(secs * f64::from(song.bpm) / 60.0);
            let looks = resolve_track_visualizers(song, &song.tracks[0], &rows, plane.as_ref(), secs, None);
            let crate::visualizer::VisLook::Figure(st) = &looks[0].style else { panic!("図形") };
            st.travel(secs)
        };
        let want = f64::from(speed.kind.norm_to_real(NORM) - speed.kind.norm_to_real(speed.kind.default_norm()));
        assert!(want.abs() > 0.1, "前提: 速さが動く ({want})");
        for (name, moved) in [("変調", &modulated), ("セル", &launched)] {
            for secs in [2.0, 10.0, 180.0] {
                let shift = position(moved, secs) - position(&still(), secs);
                assert!((shift - want).abs() < 1e-3, "{name}: {secs} 秒でのずれ {shift} (どこでも {want})");
            }
        }
    }

    /// 速さのカーブの段差にちょうど乗ったコマでも、絵は前のコマから続く (150 BPM・30 fps では 192 コマ目が拍 16)。
    #[test]
    fn a_frame_on_a_speed_step_continues_from_the_previous_one() {
        use common::model::{AutomationClip, AutomationContent, AutomationPoint, ClipContent, Device, PluginInstance};
        let def = def_by_id("builtin.video.vis_orb").expect("Orb");
        let speed = def.params.iter().find(|p| p.key == vis_param::SPEED).expect("動きの速さ");
        let mut device =
            PluginInstance::with_ports(def.id.into(), common::plugin_format::PluginFormat::Builtin, common::port_config::PortConfig::default());
        device.id = 9;
        let target = AutomationTarget::PluginParam { device_id: 9, param_id: speed.id, legacy_device_index: None };
        let mut lane = AutomationLane::new(target, speed.kind.default_norm());
        let mut song = Song { bpm: 150.0, ..Song::default() };
        let points = vec![AutomationPoint { id: 1, value: 1.0, ..AutomationPoint::default() }];
        let content_id = song.alloc_content(ClipContent::Automation(AutomationContent { next_point_id: 2, points }), String::new());
        lane.clips.push(AutomationClip { id: 1, start_beat: 16.0, length_beats: 16.0, content_id, ..AutomationClip::default() });
        song.tracks = vec![Track { id: 1, devices: vec![Device::Plugin(device)], automation_lanes: vec![lane], ..Track::default() }];
        let map = TempoMap::from_song(&song);
        let plane = common::mod_plane::ModPlane::with_capacity(0, 0);
        let travel = |frame: u32| {
            let secs = f64::from(frame) / 30.0;
            let rows = RowTimeline::preview(map.seconds_to_beat(secs));
            let looks = resolve_track_visualizers(&song, &song.tracks[0], &rows, plane.as_ref(), secs, None);
            let crate::visualizer::VisLook::Figure(st) = &looks[0].style else { panic!("図形") };
            st.travel(secs)
        };
        for frame in 190..195 {
            let step = travel(frame + 1) - travel(frame);
            assert!((0.0..0.2).contains(&step), "{frame} → {} コマ目で {step} 進んだ", frame + 1);
        }
    }

    #[test]
    fn uniform_struct_is_16byte_aligned() {
        // prelude 8 float + params + tail が 4 の倍数 (= 16B 倍数)。
        for def in builtin_video_fx() {
            let total = 8 + def.params.len();
            let mut tail = total % 4;
            if tail != 0 {
                tail = 4 - tail;
            }
            assert_eq!((total + tail) % 4, 0, "{}", def.id);
        }
    }
}
