//! 書き出しサイズで表示 (`docs/plan_daw_screen_mv.md` P3)。画面ごとの書き出しは UI をプロジェクト解像度で
//! 組み直すので、窓の大きさが違うとパネルの幅の配分が書き出しと変わる。このモードでは窓の UI も
//! プロジェクト解像度で組み、合成した 1 枚を窓に収まるよう拡大縮小して出す (= 書き出される画と同じ配置)。
//!
//! pointer は窓の座標から UI の座標へ写して渡す (クリックはふだんどおり UI に届く)。IME の位置は逆に写す。

use daw_ui_core::FrameInput;
use daw_ui_platform::{PhysicalSize, WinitWindow};
use daw_ui_renderer::{Color, Primitive, Rect, RectCommand, Renderer, Scene, TexturedQuad};

use crate::app::AppData;

/// このフレームの写し方: UI の大きさ (プロジェクト解像度) と、それを置く窓の中の矩形。
#[derive(Debug, Clone, Copy)]
pub(super) struct ExportView {
    res: (u32, u32),
    /// 窓の中の置き場所 `(x, y, w, h)` (縦横比を保って収める)。
    area: (f32, f32, f32, f32),
}

impl ExportView {
    /// モードが ON ならこのフレームの写し方。OFF / 解像度が 0 なら `None` (ふだんどおり窓の大きさで組む)。
    pub(super) fn for_frame(app: &AppData, window: PhysicalSize) -> Option<Self> {
        if !app.ui_ephemeral.export_size_view {
            return None;
        }
        let res = app.cur.song_doc.song().video_resolution;
        if res.0 == 0 || res.1 == 0 || window.width == 0 || window.height == 0 {
            return None;
        }
        let area = crate::video_compositor::aspect_fit_rect(
            (window.width as f32, window.height as f32),
            (res.0 as f32, res.1 as f32),
        );
        Some(Self { res, area })
    }

    /// UI を組む大きさ。
    pub(super) fn ui_size(&self) -> PhysicalSize {
        PhysicalSize { width: self.res.0, height: self.res.1 }
    }

    fn scale(&self) -> f32 {
        self.area.2 / self.res.0 as f32
    }

    fn ui_point(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let s = self.scale();
        ((x - self.area.0) / s, (y - self.area.1) / s)
    }

    /// 窓の座標の入力を UI の座標へ写す。
    pub(super) fn map_input(&self, input: &mut FrameInput) {
        input.pointer.pos = input.pointer.pos.map(|p| self.ui_point(p));
        input.file_hover = input.file_hover.map(|p| self.ui_point(p));
        if let Some(drop) = input.file_drop.as_mut() {
            drop.position = self.ui_point(drop.position);
        }
    }

    /// UI の座標の矩形を窓の座標へ (IME の候補窓の位置)。
    pub(super) fn window_rect(&self, r: Rect) -> Rect {
        let s = self.scale();
        Rect::new(self.area.0 + r.x * s, self.area.1 + r.y * s, r.w * s, r.h * s)
    }

    /// プロジェクト解像度で積んだ `scene` (UI + 重ねた映像) を 1 枚に合成し、窓に収めて置き換える。
    /// popup (dropdown の一覧など) も別の 1 枚にして上に重ねる。合成に失敗したら (GPU 消失など)
    /// そのまま残す (次のフレームで復旧の経路が拾う)。
    pub(super) fn present(&self, renderer: &mut Renderer<WinitWindow>, scene: &mut Scene, window_bg: Color) {
        let (w, h) = self.res;
        let full = Rect::new(0.0, 0.0, w as f32, h as f32);
        scene.primitives.insert(0, Primitive::Rect(RectCommand::uniform_radius(full, window_bg, 0.0)));
        let Ok(base) = renderer.composite_scene_to_texture(scene, w, h) else { return };
        let popup = if scene.popup_primitives.is_empty() {
            None
        } else {
            let mut layer = Scene::new();
            layer.primitives = std::mem::take(&mut scene.popup_primitives);
            renderer.composite_scene_to_texture(&layer, w, h).ok()
        };
        scene.clear();
        let window = renderer.size();
        // 余白 (書き出されない所) は黒で、範囲が分かるようにする。
        let backdrop = Rect::new(0.0, 0.0, window.width as f32, window.height as f32);
        scene.push_rect(RectCommand::uniform_radius(backdrop, Color::rgb(0.0, 0.0, 0.0), 0.0));
        let (x, y, aw, ah) = self.area;
        for texture in std::iter::once(base).chain(popup) {
            scene.push_textured_quad(TexturedQuad {
                rect: Rect::new(x, y, aw, ah),
                texture,
                alpha: 1.0,
                uv_min: (0.0, 0.0),
                uv_max: (1.0, 1.0),
                clip_rect: None,
                rotation_radians: 0.0,
                rotation_pivot: None,
            });
        }
    }
}

/// 映像トラックを本体の画面の UI の上に重ねる (`docs/plan_daw_screen_mv.md` P1)。`canvas` は UI を組んだ
/// 大きさ (書き出しサイズで表示なら プロジェクト解像度)。配置編集モード中は、書き出される範囲の外周と
/// 選択の枠とハンドルも描く。
pub(super) fn draw_screen_overlay(state: &mut super::RunnerState, canvas: PhysicalSize) {
    let Some(compositor) = state.screen_compositor.as_mut() else { return };
    compositor.sync_visualizers(&mut state.renderer, &state.video_plan);
    let composites = compositor.resolve(&state.video_plan);
    let res = state.video_plan.project_resolution;
    let project_box = crate::video_compositor::aspect_fit_rect(
        (canvas.width as f32, canvas.height as f32),
        (res.0 as f32, res.1 as f32),
    );
    compositor.draw(&mut state.renderer, &mut state.scene, &composites, &state.video_plan, project_box);
    if state.app.ui_ephemeral.placement_edit {
        let daw = &state.app.theme.daw;
        crate::placement_edit::draw_canvas_frame(&mut state.scene, project_box, daw);
        crate::placement_edit::draw_selection(&mut state.scene, &state.video_plan, project_box, daw);
    }
}

/// 本体の窓でプロジェクトの縦横比に収めた箱 (重ね表示の描画と同じ計算)。
pub(super) fn screen_project_box(state: &super::RunnerState) -> (f32, f32, f32, f32) {
    let size = state.renderer.size();
    let res = state.video_plan.project_resolution;
    crate::video_compositor::aspect_fit_rect((size.width as f32, size.height as f32), (res.0 as f32, res.1 as f32))
}
