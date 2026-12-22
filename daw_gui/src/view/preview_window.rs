//! Video preview window (`docs/plan_video.md` P4).
//!
//! Second top-level winit window dedicated to displaying the project's
//! video output at the current playhead. P4 ships the window
//! infrastructure only — a dark background plus a "Video Preview"
//! placeholder text. P5 (lookahead decode + sync) and P7 (multi-track
//! composite) fill in the actual frame content via wgpu textured
//! quads.
//!
//! Lifecycle is driven by `AppData.preview_window_visible`:
//!
//! - `false` → no preview window exists (= the field starts false so
//!   daw_gui boots without one)
//! - `true` → the runner creates a `PreviewWindowState` on the next
//!   frame, including a fresh `winit::Window`, a `Renderer` over a
//!   `WinitWindow` wrapper, and a `Scene`
//! - User clicks the window's close button → the runner notices the
//!   `WindowEvent::CloseRequested` and flips the field back to false,
//!   which destroys the state on the next frame

use std::sync::Arc;

use daw_ui_platform::WindowBackend;
use daw_ui_renderer::{
    Color, GlyphArea, HAlign, RenderError, Renderer, Scene, VAlign,
};
use winit::dpi::LogicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::{WindowAttributes, WindowId};

use daw_ui_platform::WinitWindow;

use crate::video_compositor::aspect_fit_rect;

/// Per-window state owned by the runner while the preview is visible.
/// Dropped (= destroys the OS window) when `AppData.preview_window_visible`
/// transitions back to `false`.
pub struct PreviewWindowState {
    pub window: Arc<WinitWindow>,
    pub renderer: Renderer<WinitWindow>,
    pub scene: Scene,
    /// 合成の資源 (この窓の Device 上の texture と効果エンジン)。描く中身は runner が持つ
    /// [`FramePlan`](crate::video_compositor::FramePlan) (本体の窓と共有)。
    pub compositor: crate::video_compositor::VideoCompositor,
}

// (r.md #8 F) 旧 `CompositeLayer` struct はここで定義のみで crate 内で一度も構築
// されないデッドコードだった (実際の preview 合成は `group_compose.rs` が担い、
// rotation_radians + rotation_pivot を `TexturedQuad` に正しく渡して回転も動作する)。
// 「wgpu pipeline は rotation 未対応」 のコメントは誤りだったので struct ごと削除。

impl PreviewWindowState {
    /// Create the OS window + wgpu Renderer. `initial_size` is taken
    /// from `Song.video_resolution` scaled to fit on common 1080p
    /// monitors (the project may be 4K but the preview window
    /// shouldn't bigger than ~half the screen by default; user resize
    /// is allowed and the wgpu surface tracks it).
    /// `saved` (r.md #107) は前回閉じたとき / 前回終了時の geometry。 あればそこへ
    /// 復元し (画面外なら主モニタへ寄せる、 r.md #106 と同じ判定)、 無ければ映像解像度
    /// から既定サイズで OS 任せの位置に出す。
    pub fn create(
        event_loop: &dyn ActiveEventLoop,
        initial_size: (u32, u32),
        owner: Option<crate::os_window::OsWindow>,
        main_window: &dyn winit::window::Window,
        saved: Option<crate::window_state::PreviewGeometry>,
    ) -> Result<Self, String> {
        let (w, h) = scale_to_fit_on_screen(initial_size);
        let mut attrs = WindowAttributes::default()
            .with_title("daw_01 — Video Preview")
            .with_surface_size(LogicalSize::new(w, h));
        if let Some(g) = saved {
            attrs = attrs.with_surface_size(LogicalSize::new(g.width, g.height));
            if let (Some(x), Some(y)) = (g.x, g.y) {
                attrs = attrs.with_position(winit::dpi::PhysicalPosition::new(x, y));
            }
            super::window_placement::place_attrs_on_screen(&mut attrs, event_loop);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = main_window; // 親にするのは Linux (Wayland の `set_parent`) だけ。
        #[cfg(not(windows))]
        let _ = owner; // Linux は本体窓の `set_parent` (下)、owner は Windows の `with_owner_window` だけが使う。
        let backend = crate::display_backend::DisplayBackend::selected();
        let attrs = crate::display_backend::with_app_id(attrs, backend);
        // Wayland: 本体窓の子 (`xdg_toplevel.set_parent`)。本体が前面にあるとき preview も上にあり、
        // 本体を最小化すると一緒に隠れる。親は本体窓で、preview より後に壊れる (RunnerState の drop 順)。
        #[cfg(target_os = "linux")]
        let attrs = {
            use raw_window_handle::HasWindowHandle as _;
            // SAFETY: `main_window` は生きている本体窓 (呼び出し側の RunnerState が持つ)。
            unsafe { attrs.with_parent_window(main_window.window_handle().ok().map(|h| h.as_raw())) }
        };
        // Windows: owner window を設定すると preview は main より常に前面、
        // main 最小化で preview も最小化、 タスクバーには出ない (= MV
        // プレビューを別ウィンドウで常時見えるようにする UX)。 winit の
        // `with_owner_window` は `isize` (= HWND alias) を直接受ける。
        #[cfg(windows)]
        let attrs = {
            use winit::platform::windows::WindowAttributesWindows;
            match owner {
                Some(o) => attrs.with_platform_attributes(Box::new(
                    WindowAttributesWindows::default().with_owner_window(o.hwnd() as *mut std::ffi::c_void),
                )),
                None => attrs,
            }
        };
        let window = event_loop
            .create_window(attrs)
            .map_err(|e| format!("create preview window: {e}"))?;
        let window: Arc<dyn winit::window::Window> = Arc::from(window);
        let dwin = Arc::new(WinitWindow::new(Arc::clone(&window)));
        let renderer = Renderer::new(dwin.clone())
            .map_err(|e| format!("preview Renderer::new: {e}"))?;
        Ok(Self {
            window: dwin,
            renderer,
            scene: Scene::new(),
            compositor: crate::video_compositor::VideoCompositor::new(),
        })
    }

    /// `winit::WindowId` for routing `WindowEvent`s in the runner.
    pub fn window_id(&self) -> WindowId {
        self.window.inner().id()
    }

    /// Resize handler — keep the wgpu surface and the cached size in
    /// sync. `daw_ui_platform::PhysicalSize` mirrors the winit one,
    /// just decoupled from the platform crate.
    pub fn resize(&mut self, size: daw_ui_platform::PhysicalSize) {
        self.renderer.resize(size);
        self.window.request_redraw();
    }

    /// GPU device が失われた preview の資産を丸ごと作り直す (r.md #42)。
    ///
    /// **OS ウィンドウは破棄しない**。`state.preview = None` で窓ごと作り直すと位置と
    /// サイズがリセットされ一瞬消えて再表示されるので、中身 (wgpu device / 各テクスチャ /
    /// 効果エンジン) だけを差し替える。
    ///
    /// - `frame_textures` / `image_textures`: 旧 device の handle なので `destroy` せずに
    ///   捨てる (死んだ store に触るだけで無意味。実体は旧 device と一緒に解放される)。
    ///   動画フレームは次の decode で、画像は `pending_image_uploads` の再投入で戻る。
    /// - 効果エンジン: pool / pipeline / feedback history がすべて旧 device のものなので
    ///   丸ごと差し替える ([`VideoCompositor::forget_gpu`](crate::video_compositor::VideoCompositor::forget_gpu))。
    ///
    /// # Errors
    /// wgpu 再初期化に失敗 (= まだ GPU が戻っていない)。caller は backoff して再試行する。
    pub fn recreate_gpu(&mut self) -> Result<(), String> {
        self.renderer
            .recreate()
            .map_err(|e| format!("preview Renderer::recreate: {e}"))?;
        self.compositor.forget_gpu();
        Ok(())
    }

    /// Build the scene + render. docs/plan_video.md P7: walks
    /// `composite_layers` bottom→top and pushes one aspect-fit
    /// textured quad per layer on top of the dark backdrop. gui_01's
    /// call-order interleave gives standard "src over dst" blending
    /// so the topmost track wins at `alpha=1.0` and crossfades mix
    /// at intermediate alphas. Empty layer list falls back to the
    /// P4 placeholder text.
    ///
    /// この窓は自前の [`Renderer`] / [`Scene`] を持ち `Ui` を通らないので、色は
    /// `ui.palette()` ではなく引数の `theme` から取る (r.md #48)。使うのは
    /// `theme.daw.video_*` = **極性固定トークン**で、両テーマ同値。映像の外側
    /// (レターボックス) が暗いままなのは書き出し動画の黒背景と対だからで、
    /// `--smoke-test` の near-black 判定もこれを前提にしている。
    ///
    /// # Errors
    /// 描画できなかった理由 ([`RenderError`])。`DeviceLost` なら caller (runner) が
    /// [`Self::recreate_gpu`] を含む復旧シーケンスを駆動する。
    pub fn render(
        &mut self,
        theme: &crate::theme::Theme,
        plan: &crate::video_compositor::FramePlan,
    ) -> Result<(), RenderError> {
        // GPU 消失中は合成も効果適用も全部無駄 (かつ死んだ device を触る) なので、
        // scene を組む前に抜ける。復旧は runner が駆動する。
        if !self.renderer.is_live() {
            return Err(RenderError::DeviceLost);
        }
        self.scene.clear();
        let daw = &theme.daw;
        let screen = self.renderer.size();
        // Dark backdrop spanning the entire window so any unfilled
        // area outside the project canvas reads as "letterbox" rather
        // than the platform default. ライトテーマでも暗いままなのが仕様
        // (`video_canvas_bg` は両テーマ同値の極性固定トークン)。
        self.scene.push_rect(daw_ui_renderer::RectCommand {
            rect: daw_ui_renderer::Rect::new(
                0.0,
                0.0,
                screen.width as f32,
                screen.height as f32,
            ),
            fill: daw.video_canvas_bg,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [0.0; 4],
            clip_rect: None,
        });

        // PiP rect / text rect の normalized 0..=1 は「project_resolution
        // が preview window 内で letterbox 配置された区域」 内の座標として
        // 扱う。 これで window resize しても画像 aspect ratio は project
        // 比 (= 動画 letterbox と同じ) に固定される。
        let res = plan.project_resolution;
        let project_box = aspect_fit_rect(
            (screen.width as f32, screen.height as f32),
            (res.0 as f32, res.1 as f32),
        );

        self.compositor.sync_visualizers(&mut self.renderer, plan);
        let composites = self.compositor.resolve(plan);
        self.compositor.draw(&mut self.renderer, &mut self.scene, &composites, plan, project_box);
        if composites.is_empty() {
            // No content — show the P4 placeholder text so the user knows the
            // window is alive but waiting on a clip / playhead.
            // 「1 文字 9px」 の概算幅で中央を出すと実 advance (16 * 0.527 = 8.44px)
            // とずれて左に寄る。 GlyphArea の box + align に任せて renderer 側の
            // 実測センタリングを使う (Ui を持たない窓なので measure_text は呼べない)。
            self.scene.push_text(GlyphArea {
                box_width: Some(screen.width as f32),
                box_height: Some(screen.height as f32),
                align_h: HAlign::Center,
                align_v: VAlign::Center,
                ..GlyphArea::new(
                    "Video Preview".into(),
                    0.0,
                    0.0,
                    16.0,
                    20.0,
                    daw.video_placeholder_text,
                )
            });
        }
        // 選択の枠とハンドル (本体の配置編集モードと同じ描画)。
        crate::placement_edit::draw_selection(&mut self.scene, plan, project_box, daw);

        self.renderer.render(&self.scene)
    }
}

/// Cap a project resolution so the preview window comfortably fits on
/// a typical laptop screen at boot. The user can resize the window
/// after creation; we just want a reasonable default.
///
/// Heuristic: scale (preserving aspect) so the longest dimension is
/// at most 640 logical pixels. 4K project → 640x360, 1080p → 640x360,
/// 720p → 640x360, VGA (640x480) → 640x480 (長辺がちょうど上限なので等倍)。
/// r.md #25: 既定サイズを小さめにして、 preview を常時表示しても main
/// window の作業を邪魔しないようにする (user は自由にリサイズできる)。
fn scale_to_fit_on_screen(size: (u32, u32)) -> (u32, u32) {
    let (w, h) = size;
    let (w, h) = (w.max(1), h.max(1));
    let max_dim = 640u32;
    let long = w.max(h);
    if long <= max_dim {
        return (w, h);
    }
    let scale = max_dim as f64 / long as f64;
    (
        ((w as f64) * scale).round().max(1.0) as u32,
        ((h as f64) * scale).round().max(1.0) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_to_fit_caps_long_dimension() {
        assert_eq!(scale_to_fit_on_screen((3840, 2160)), (640, 360));
        assert_eq!(scale_to_fit_on_screen((1920, 1080)), (640, 360));
        // 720p も長辺 1280 > 640 上限なので縮小される。
        assert_eq!(scale_to_fit_on_screen((1280, 720)), (640, 360));
        // 長辺がちょうど上限 (VGA 640x480) は等倍のまま。
        assert_eq!(scale_to_fit_on_screen((640, 480)), (640, 480));
        // Pathological zeros clamp to >=1.
        let (w, h) = scale_to_fit_on_screen((0, 0));
        assert!(w >= 1 && h >= 1);
    }
}
