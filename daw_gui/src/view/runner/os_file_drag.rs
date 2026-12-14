//! r.md #141: アレンジ widget が予約した OS のファイルドラッグ (`ui_ephemeral.pending_os_file_drag`)
//! をフレームの後に行い、その後始末をする。`Runner` の private field を触るので子モジュール。
//!
//! - `DoDragDrop` のループがマウスの WM_LBUTTONUP を食うので、winit からは release が届かない
//!   → 戻った後に合成の release を流す (流さないと daw-ui はボタンを押したままだと思い続ける)。
//! - ドラッグを daw_01 自身の窓へ戻して離すと、winit の drop target が受け取って
//!   file drag の event を (ループ中は buffer して) 後から流す。自分が出したファイルの
//!   それは捨てる (= 「窓に戻して離しても何も起きない」)。捨てる対象は次の本物のマウスボタン入力まで
//!   — buffer された分は必ずそれより先に届く。

use super::*;

impl Runner {
    /// `RedrawRequested` の `render_frame` の後に呼ぶ (`state` の借用を手放した位置)。
    pub(super) fn run_pending_os_file_drag(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(state) = self.state.as_mut() else { return };
        if state.app.ui_ephemeral.pending_os_file_drag.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut state.app.ui_ephemeral.pending_os_file_drag);
        #[cfg(target_os = "linux")]
        self.start_wayland_file_drag(event_loop, paths);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = event_loop;
            self.run_blocking_file_drag(paths);
        }
    }

    /// Windows: `SHDoDragDrop` はモーダルで、終わるまで戻らない。
    #[cfg(not(target_os = "linux"))]
    fn run_blocking_file_drag(&mut self, paths: Vec<std::path::PathBuf>) {
        let Some(state) = self.state.as_mut() else { return };
        let Some(window) = state.app.ui_ephemeral.main_window else { return };
        tracing::info!(files = ?paths, "OS file drag start");
        match crate::os_file_drag::run(window, &paths) {
            Ok(accepted) => tracing::info!(accepted, "OS file drag end"),
            Err(e) => tracing::warn!(error = %e, "OS file drag failed"),
        }
        self.own_dragged_files = paths;
        self.sync_pointer_from_os();
        self.dispatch_platform_event(PlatformEvent::PointerInput {
            button: map_button(winit::event::MouseButton::Left),
            state: map_state(winit::event::ElementState::Released),
        });
    }

    /// Wayland: winit の `start_drag` (`text/uri-list`、Copy)。drag は compositor が握って非同期に終わる
    /// (X11 / Windows のようにここで戻ってこない) ので、押しっぱなしの扱いを解く合成の release をすぐ流す。
    #[cfg(target_os = "linux")]
    fn start_wayland_file_drag(&mut self, event_loop: &dyn ActiveEventLoop, paths: Vec<std::path::PathBuf>) {
        use winit::data_transfer::{DataTransferSendBuilder, SendData, TypeHint};
        use winit::event_loop::DndAction;
        let Some(state) = self.state.as_ref() else { return };
        let uris: Vec<String> = paths.iter().filter_map(|p| daw_ui_platform::winit_backend::path_to_file_uri(p)).collect();
        if uris.is_empty() {
            return;
        }
        tracing::info!(files = ?paths, "OS file drag start (wayland)");
        let data = DataTransferSendBuilder::new(uris)
            .with_type(TypeHint::UriList, |uris, _| Some(SendData::Uris(uris.clone())))
            .build();
        if let Err(e) = event_loop.start_drag(state.window.inner().id(), data, &[DndAction::Copy], None) {
            tracing::warn!(error = ?e, "OS file drag failed");
            return;
        }
        self.own_dragged_files = paths;
        // drag は compositor が持っていき、本物の release は届かない: 押下の状態も戻す。
        crate::os_file_drag::set_main_pointer_down(false);
        crate::os_file_drag::set_main_pointer_outside(false);
        self.dispatch_platform_event(PlatformEvent::PointerInput {
            button: map_button(winit::event::MouseButton::Left),
            state: map_state(winit::event::ElementState::Released),
        });
    }

    /// `FileDragTracker` が作った中立の file drag event を、自分のドラッグの戻りを除いて UI へ流す。
    pub(super) fn dispatch_file_drag_events(&mut self, events: Vec<PlatformEvent>) {
        for ev in events {
            if self.is_own_dragged_file_event(&ev) {
                continue;
            }
            if let PlatformEvent::FileDragDropped { paths, .. } = &ev {
                tracing::info!(?paths, "file dropped");
            }
            self.dispatch_platform_event(ev);
        }
    }

    /// 自分が OS ドラッグで出したファイルが自分の窓に戻ってきた file drag の event か。
    /// 出している間は、入る / 動く / 出るのどれも自分のドラッグのものとして捨てる
    /// (他のアプリからの drag は、自分が出し終えた後でないと窓に入れない)。
    pub(super) fn is_own_dragged_file_event(&self, event: &PlatformEvent) -> bool {
        if self.own_dragged_files.is_empty() {
            return false;
        }
        match event {
            PlatformEvent::FileDragEntered { .. }
            | PlatformEvent::FileDragMoved { .. }
            | PlatformEvent::FileDragLeft => true,
            PlatformEvent::FileDragDropped { paths, .. } => {
                paths.iter().any(|p| self.own_dragged_files.contains(p))
            }
            _ => false,
        }
    }
}
