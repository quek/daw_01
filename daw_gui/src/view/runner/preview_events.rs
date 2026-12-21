//! Video Preview 窓 (`docs/plan_video.md` P4) に届いた `WindowEvent` の処理。
//! `Runner` の責務分けの一部として `runner.rs` から切り出した (キー入力は main 窓の
//! shortcut 経路へ、pointer は PiP / Transform box の drag 編集へ、lifecycle は
//! `preview_window_visible` へ)。`Runner` / `RunnerState` の private field を触るので
//! 子モジュール。

use super::*;

impl Runner {
    /// docs/plan_video.md P4: handle a WindowEvent dispatched against
    /// the preview window. Limited to lifecycle / display events —
    /// CloseRequested flips `AppData.preview_window_visible` to false
    /// so the next frame's lifecycle pass destroys the OS window;
    /// Resized synchronises the wgpu surface; RedrawRequested re-runs
    /// the placeholder (or, post P5/P7, the composited frame).
    pub(super) fn handle_preview_window_event(&mut self, event: WindowEvent) {
        // r.md #107: preview 窓にフォーカスがある間のキーは **main 窓と同じ shortcut
        // 経路** に流す (F12 で閉じる / Space で再生停止 / その他全部)。 preview には
        // text 入力欄が無いので、 main の `ShortcutMap` (`root.rs::dispatch_shortcuts`)
        // がそのまま唯一の判定になる。 旧実装は Space だけを proxy で特別扱いしていた。
        match &event {
            // 合成 press (フォーカス移動時に winit が作る) は流さない — runner.rs の
            // main 窓側と同じ理由 (F12 で開いた瞬間に閉じる)。
            WindowEvent::KeyboardInput {
                is_synthetic: true, ..
            } => return,
            WindowEvent::KeyboardInput { event: key, .. } => {
                self.dispatch_platform_event(PlatformEvent::Keyboard(map_key_event(key)));
                return;
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.dispatch_platform_event(PlatformEvent::ModifiersChanged(map_modifiers(mods)));
                return;
            }
            _ => {}
        }
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let Some(preview) = state.preview.as_mut() else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => {
                state.app.ui_prefs.preview_window_visible = false;
                // Lifecycle pass on the next render_frame drops the
                // preview state; nothing else to do here.
            }
            WindowEvent::SurfaceResized(size) => {
                preview.resize(daw_ui_platform::PhysicalSize {
                    width: size.width,
                    height: size.height,
                });
            }
            // r.md #49: preview 窓も daw_01 の窓なので、ここを触っている間は
            // アプリはアクティブ。これを拾わないと preview をクリックした瞬間に
            // main が `Focused(false)` を受けて「非アクティブ」と誤判定する
            // (preview 側の `Focused(true)` はどこにも届かない)。
            WindowEvent::Focused(focused) => {
                state.app.activity.preview_focused = focused;
                state.app.sync_app_active_with_audio();
                if focused {
                    state.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => render_preview(state),
            // `docs/plan_image_overlay.md` §4 P5: PiP rect の drag 編集。
            // CursorMoved / MouseInput を捕捉して、 hit-test → drag
            // state 開始 → MouseMoved delta から normalized rect 更新
            // → AppEvent::SetClipImage{X,Y,W,H} 発火。
            WindowEvent::PointerMoved {
                position,
                primary: true,
                ..
            } => {
                let project_box = preview_project_box(preview, &state.video_plan);
                state.preview_editor.pointer_moved(
                    &state.app,
                    &self.proxy,
                    (position.x as f32, position.y as f32),
                    project_box,
                    state.video_plan.selection.as_ref(),
                );
            }
            WindowEvent::PointerLeft { primary: true, .. } => state.preview_editor.pointer_left(),
            WindowEvent::PointerButton {
                state: winit::event::ElementState::Pressed,
                button: winit::event::ButtonSource::Mouse(winit::event::MouseButton::Left),
                primary: true,
                ..
            } => {
                // プレビュー窓は編集専用なので、絵のクリックでの選択も常に効かせる。
                let project_box = preview_project_box(preview, &state.video_plan);
                state.preview_editor.pointer_pressed(&state.app, &self.proxy, project_box, &state.video_plan, true);
            }
            WindowEvent::PointerButton {
                button: winit::event::ButtonSource::Mouse(winit::event::MouseButton::Left),
                primary: true,
                ..
            } => state.preview_editor.pointer_released(&state.app, &self.proxy),
            _ => {}
        }
    }
}

/// preview 窓でプロジェクトの縦横比に収めた箱 (描画と同じ計算)。
fn preview_project_box(
    preview: &crate::view::preview_window::PreviewWindowState,
    plan: &crate::video_compositor::FramePlan,
) -> (f32, f32, f32, f32) {
    let size = preview.renderer.size();
    let res = plan.project_resolution;
    crate::video_compositor::aspect_fit_rect((size.width as f32, size.height as f32), (res.0 as f32, res.1 as f32))
}

/// preview を描く唯一の場所 (main のフレームは `request_redraw` するだけ。`render_frame` のコメント参照)。
fn render_preview(state: &mut RunnerState) {
    let Some(preview) = state.preview.as_mut() else {
        return;
    };
    match preview.render(&state.app.theme, &state.video_plan) {
        Ok(()) => state.preview_error_log.reset(),
        // 復旧は main のフレームが `is_live` を見て始めるので、main を起こすだけ。
        // ここで preview の再描画は頼まない (消失中に preview がスピンする)。
        Err(e) if e.is_device_lost() => state.window.request_redraw(),
        // 一時障害 / validation は次の描画で再試行する。
        Err(e) => {
            state
                .preview_error_log
                .record(Instant::now(), "preview render error", &e);
            preview.window.request_redraw();
        }
    }
}
