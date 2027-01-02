//! DAW の画面にかけるマスターの映像効果 (`docs/plan_daw_screen_mv.md` §6)。UI を組んだ `scene` を 1 枚に合成し、効果を通した
//! 1 枚で置き換える。重ねる映像トラックの絵はこの後に積むので、かからない。
//!
//! 窓 (手元の表示) と画面ごとの書き出しが、それぞれ 1 つ持つ (残像の前フレームを混ぜない)。popup は手元の操作のためのもの
//! なので、かけずに上へ出す。

use std::time::Instant;

use daw_ui_platform::{PhysicalSize, WinitWindow};
use daw_ui_renderer::{Color, Primitive, Rect, RectCommand, RenderError, Renderer, Scene, TexturedQuad};

use super::RenderErrorLog;
use crate::app::AppData;
use crate::video_fx::{MASTER_CHAIN_KEY, TimedChain, VideoFxEngine, resolve_master_effects};

#[derive(Default)]
pub(super) struct ScreenFx {
    engine: VideoFxEngine,
    /// 前のフレームの大きさ。
    size: Option<PhysicalSize>,
    errors: RenderErrorLog,
}

/// 面いっぱいの窓の背景色。合成先は透明で clear されるので、`Scene` を 1 枚にする前に一番下へ敷く。
#[allow(clippy::cast_precision_loss)]
pub(super) fn backdrop(size: PhysicalSize, window_bg: Color) -> Primitive {
    let full = Rect::new(0.0, 0.0, size.width as f32, size.height as f32);
    Primitive::Rect(RectCommand::uniform_radius(full, window_bg, 0.0))
}

impl ScreenFx {
    /// `size` の大きさで組んだ `scene` (先頭は [`backdrop`]) に `chain` をかける。空なら `scene` に触らず、持っている面を
    /// 捨てる。描くフレームごとに 1 回呼ぶ。`size` が前のフレームと変わりうるなら、ほかの合成より前に
    /// (変わると、合成した面を全部捨てる)。
    pub(super) fn apply(
        &mut self,
        renderer: &mut Renderer<WinitWindow>,
        scene: &mut Scene,
        size: PhysicalSize,
        chain: &TimedChain,
    ) -> Result<(), RenderError> {
        if chain.effects.is_empty() || size.width == 0 || size.height == 0 {
            self.release(renderer);
            return Ok(());
        }
        // 面は大きさごとに溜まる。窓の端を引いている間に途中の大きさの面を溜めない。
        if self.size.replace(size).is_some_and(|before| before != size) {
            self.engine.release_targets(renderer);
            renderer.clear_composite_cache();
        }
        self.engine.end_frame(renderer);
        // 残像の効果が外れている間に、古い残像を取っておかない。
        if !chain.effects.iter().any(|e| e.def.needs_history) {
            self.engine.release_history(renderer);
        }
        self.engine.set_time(chain.secs);
        let area = (size.width, size.height);
        let flat = renderer.composite_scene_to_texture(scene, area.0, area.1)?;
        let screen = self.engine.apply_chain(renderer, flat, area.0, area.1, &chain.effects, MASTER_CHAIN_KEY);
        // 背景は残す: 効果が透かした所 (キーイング) の下に見える。
        scene.primitives.truncate(1);
        #[allow(clippy::cast_precision_loss)]
        let full = Rect::new(0.0, 0.0, size.width as f32, size.height as f32);
        scene.push_textured_quad(TexturedQuad::new(full, screen));
        Ok(())
    }

    /// 持っている面を捨てる (shader は残す)。
    pub(super) fn release(&mut self, renderer: &mut Renderer<WinitWindow>) {
        self.engine.release_targets(renderer);
        self.size = None;
    }
}

/// 手元の画面にいまかける効果。表示が OFF なら空。
fn live_effects(app: &AppData) -> TimedChain {
    if !app.ui_ephemeral.screen_fx_view {
        return TimedChain::default();
    }
    let scope = app.live_param_scope();
    let rows = app.launcher_timeline(&scope);
    let mods = app.cur.transport.live.mod_plane.as_ref();
    let mut effects = resolve_master_effects(app.cur.song_doc.song(), &rows, mods);
    // 残像は曲の時間で減衰する。停止中とカウントイン中は減らず、操作した跡が画面に焼き付く。
    if !app.cur.transport.song_advances() {
        effects.retain(|e| !e.def.needs_history);
    }
    #[allow(clippy::cast_possible_truncation)]
    let secs = app.song_beat_to_seconds(rows.playhead_beat()) as f32;
    TimedChain { effects, secs }
}

/// 窓のフレームに、手元の画面の効果をかける。失敗したら (GPU 消失など) かけずに出す。
pub(super) fn draw_live(state: &mut super::RunnerState, ui_screen: PhysicalSize, now: Instant) {
    let chain = live_effects(&state.app);
    if !chain.effects.is_empty() {
        state.scene.primitives.insert(0, backdrop(ui_screen, state.app.theme.core.window_bg));
    }
    match state.screen_fx.apply(&mut state.renderer, &mut state.scene, ui_screen, &chain) {
        Ok(()) => state.screen_fx.errors.reset(),
        Err(e) => {
            state.screen_fx.errors.record(now, "画面の映像効果をかけられない", &e);
        }
    }
}
