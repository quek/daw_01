//! examples/text_input_ime — text_input の IME 実機確認用の最小サンプル。
//!
//! 1 つの text_input を auto-focus で表示するだけ。`ime_request()` に応じて app が IME を
//! 有効化し、候補窓の位置を伝える ([`App::sync_ime`])。
//!
//! 確認手順 (IME を有効化):
//! - ひらがなを入力 → 変換中の文字が field に下線付きで出る
//! - 変換して確定 → 確定した文字が field に入り、確定の Enter は「Enter :」の行に反映されない
//! - 候補窓が caret の直下に出る

use std::sync::Arc;

use daw_ui_core::{Edit, InputAccumulator, TextInputStyle, UiHost};
use daw_ui_platform::{AppEvent, AppHost, WindowBackend, winit_backend};
use daw_ui_renderer::{Color, Rect, Renderer, Scene};
use winit::window::WindowAttributes;

struct Model {
    /// text_input の現在値 (uncontrolled buffer の writeback 先)。
    text: String,
    /// Enter で確定した最終値。
    committed: String,
}

struct App {
    window: Arc<winit_backend::WinitWindow>,
    renderer: Renderer<winit_backend::WinitWindow>,
    ui: UiHost<Model>,
    model: Model,
    scene: Scene,
    input: InputAccumulator,
    /// IME 有効状態の差分管理 (mixer / piano_roll / daw_01 と同じ contract)。
    /// winit はデフォルト IME 無効なので、focus 中は `set_ime_allowed(true)` が必須。
    ime_enabled: bool,
}

impl App {
    fn new(window: Arc<winit_backend::WinitWindow>) -> Self {
        let renderer = Renderer::new(window.clone()).expect("Renderer::new");
        window.set_title("daw-ui text_input_ime");
        Self {
            ui: UiHost::with_window(window.clone()),
            window,
            renderer,
            model: Model { text: String::new(), committed: String::new() },
            scene: Scene::new(),
            input: InputAccumulator::new(),
            ime_enabled: false,
        }
    }

    /// `ime_request()` の Some/None に応じて OS の IME 有効化 + 候補窓位置を差分更新する。
    fn sync_ime(&mut self) {
        match (self.ime_enabled, self.ui.ime_request()) {
            (false, Some(area)) => {
                self.window.set_ime_allowed(true);
                self.window.set_ime_cursor_area(
                    f64::from(area.x), f64::from(area.y),
                    f64::from(area.w), f64::from(area.h),
                );
                self.ime_enabled = true;
            }
            (true, Some(area)) => {
                self.window.set_ime_cursor_area(
                    f64::from(area.x), f64::from(area.y),
                    f64::from(area.w), f64::from(area.h),
                );
            }
            (true, None) => {
                self.window.set_ime_allowed(false);
                self.ime_enabled = false;
            }
            (false, None) => {}
        }
    }

    fn build_ui(&mut self) {
        self.scene.clear();
        let screen = self.renderer.size();
        let input = self.input.take_input(&self.ui);

        self.ui.frame(&mut self.model, &mut self.scene, screen, input, |m, ui| {
            ui.label_at(
                "title",
                "IME test — 変換 / 確定 / 候補窓の位置を試す",
                20.0, 20.0, 18.0,
                Color::rgb(0.95, 0.95, 0.97),
            );

            let field = Rect { x: 20.0, y: 64.0, w: (screen.width as f32 - 40.0).max(120.0), h: 32.0 };
            let resp = ui.text_input_at_focused("field", field, &m.text, &TextInputStyle::default(), |new| {
                Edit::mutate(move |m: &mut Model| m.text = new)
            });
            if let Some(committed) = resp.committed_text {
                ui.push_edit(Edit::mutate(move |m: &mut Model| m.committed = committed));
            }

            ui.label_at(
                "echo",
                &format!("text  : {}", m.text),
                20.0, 116.0, 14.0,
                Color::rgb(0.75, 0.85, 0.95),
            );
            ui.label_at(
                "commit",
                &format!("Enter : {}", m.committed),
                20.0, 140.0, 14.0,
                Color::rgb(0.65, 0.78, 0.72),
            );
        });
    }
}

impl AppHost for App {
    fn on_event(&mut self, ev: AppEvent) {
        self.input.ingest(&ev);
        match ev {
            AppEvent::Resized(size) => {
                self.renderer.resize(size);
                self.window.request_redraw();
            }
            AppEvent::PointerMoved(_)
            | AppEvent::PointerInput { .. }
            | AppEvent::Keyboard(_)
            | AppEvent::ModifiersChanged(_) => {
                self.window.request_redraw();
            }
            _ => {}
        }
    }

    fn on_render(&mut self) -> bool {
        self.build_ui();
        // text_input が focus 中なら IME を有効化 (winit デフォルトは無効)。
        self.sync_ime();
        if let Err(e) = self.renderer.render(&self.scene) {
            eprintln!("render error: {e}");
        }
        // event-driven: 入力が来たら `on_event` / library が request_redraw するので continuous redraw は不要。
        false
    }
}

fn main() {
    let attrs = WindowAttributes::default()
        .with_title("daw-ui text_input_ime")
        .with_surface_size(winit::dpi::LogicalSize::new(900.0, 220.0));
    if let Err(e) = winit_backend::run_app(attrs, |window| App::new(Arc::new(window))) {
        eprintln!("event loop error: {e}");
    }
}
