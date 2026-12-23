//! r.md #141: アレンジ widget が予約した OS のファイルドラッグ (`ui_ephemeral.pending_os_file_drag`)
//! をフレームの後に行い、その後始末をする。`Runner` の private field を触るので子モジュール。
//!
//! **Wayland** (docs/plan_wayland_native.md §8.2): ドラッグは動かし始めから compositor が握り、終わるまで pointer の
//! 入力は届かない。widget のクリップの移動はそのまま続けさせ、代わりに drag の event を写す ([`Runner::own_drag_event`]):
//! 自分の窓の上の位置 = pointer の移動、自分の窓への drop = ボタンを離した (移動の確定)、それ以外の終わり方
//! (他の窓へ落ちた / 取り消し) = 移動の取り消し (クリップは元の位置に残る)。
//!
//! **Windows**: `DoDragDrop` のループがマウスの WM_LBUTTONUP を食うので、winit からは release が届かない
//! → 戻った後に合成の release を流す (流さないと daw-ui はボタンを押したままだと思い続ける)。
//! ドラッグを daw_01 自身の窓へ戻して離すと、winit の drop target が受け取って file drag の event を
//! (ループ中は buffer して) 後から流す。自分が出したファイルのそれは捨てる。捨てる対象は次の本物の
//! マウスボタン入力まで — buffer された分は必ずそれより先に届く。

use super::*;

/// 自分が出している OS のファイルドラッグ。
#[derive(Default)]
pub(super) struct OwnDrag {
    #[cfg(target_os = "linux")]
    session: Option<OwnDragSession>,
    #[cfg(not(target_os = "linux"))]
    files: Vec<std::path::PathBuf>,
}

impl OwnDrag {
    /// 本物の pointer の入力が窓に戻った。Windows: 以後の file drag は他のアプリのもの。
    /// (Wayland は `OutgoingDrag*` が終わりを知らせる。)
    pub(super) fn pointer_is_back(&mut self) {
        #[cfg(not(target_os = "linux"))]
        self.files.clear();
    }

    /// file drag の event が自分のドラッグのものか。出している間は、入る / 動く / 出るのどれも自分のもの
    /// (他のアプリからの drag は、自分が出し終えた後でないと窓に入れない)。
    fn owns(&self, event: &PlatformEvent) -> bool {
        #[cfg(target_os = "linux")]
        {
            let _ = event;
            self.session.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        match event {
            PlatformEvent::FileDragEntered { .. }
            | PlatformEvent::FileDragMoved { .. }
            | PlatformEvent::FileDragLeft => !self.files.is_empty(),
            PlatformEvent::FileDragDropped { paths, .. } => paths.iter().any(|p| self.files.contains(p)),
            _ => false,
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct OwnDragSession {
    /// drag が本体窓の上にいる。
    inside: bool,
    /// どこかへ落とされた (`OutgoingDragDropped`)。本体窓の上なら `DragDropped` が続く。
    dropped: bool,
    /// ドラッグの間に focus を失った。daw-ui は focus の喪失でボタンを離したことにする (= 移動が確定する) ので、
    /// 終わってから流す。
    focus_lost: bool,
    /// 押されている修飾キーと、その 1 つ前。winit は focus の喪失の直前に「全部離した」を流すので、喪失を保留する間は
    /// 1 つ前へ戻す (戻さないと Ctrl+ドラッグのコピーが移動に変わる)。
    modifiers: [daw_ui_platform::Modifiers; 2],
}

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
        self.own_drag.files = paths;
        self.sync_pointer_from_os();
        self.dispatch_platform_event(PlatformEvent::PointerInput {
            button: map_button(winit::event::MouseButton::Left),
            state: map_state(winit::event::ElementState::Released),
        });
    }

    /// Wayland: winit の `start_drag` (`text/uri-list`、Copy)。非同期に終わる ([`Self::own_drag_event`])。
    /// 始められなければ、窓の中の移動だけが続く。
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
        let now = state.input.latest_modifiers();
        self.own_drag.session = Some(OwnDragSession { modifiers: [now; 2], ..OwnDragSession::default() });
    }

    /// 自分のドラッグの間の窓の event。`true` = 消費した。
    #[cfg(target_os = "linux")]
    pub(super) fn own_drag_event(&mut self, event: &WindowEvent) -> bool {
        let Some(drag) = self.own_drag.session.as_mut() else { return false };
        match event {
            WindowEvent::DragEntered { position, .. } => {
                drag.inside = true;
                if let Some(p) = position {
                    self.dispatch_platform_event(PlatformEvent::PointerMoved(PhysicalPosition { x: p.x, y: p.y }));
                }
                false // 受け入れの宣言は `FileDragTracker` がする。
            }
            WindowEvent::DragPosition { position, .. } => {
                self.dispatch_platform_event(PlatformEvent::PointerMoved(PhysicalPosition { x: position.x, y: position.y }));
                true
            }
            WindowEvent::DragLeft { .. } => {
                drag.inside = false;
                if drag.dropped {
                    self.end_own_drag(false);
                } else {
                    // 最後の位置を残すと、窓の端の自動スクロールやタブの切り替えが外にいる間も続く。
                    self.dispatch_platform_event(PlatformEvent::PointerLeft);
                }
                true
            }
            WindowEvent::DragDropped { .. } => {
                self.end_own_drag(true);
                true
            }
            WindowEvent::OutgoingDragDropped { .. } => {
                drag.dropped = true;
                if !drag.inside {
                    self.end_own_drag(false);
                }
                true
            }
            WindowEvent::OutgoingDragCanceled { .. } => {
                self.end_own_drag(false);
                true
            }
            // pointer は compositor が持っていった。widget には最後の位置のまま見せる。
            WindowEvent::PointerLeft { .. } => true,
            WindowEvent::ModifiersChanged(mods) => {
                drag.modifiers = [map_modifiers(mods), drag.modifiers[0]];
                false
            }
            WindowEvent::Focused(false) => {
                drag.focus_lost = true;
                let before = drag.modifiers[1];
                self.dispatch_platform_event(PlatformEvent::ModifiersChanged(before));
                true
            }
            WindowEvent::Focused(true) => std::mem::take(&mut drag.focus_lost),
            // ドラッグの間に本物のボタンは来ない: compositor が `start_drag` を受けなかった。離したのなら
            // ふだんの移動の確定、押したのなら終わりを取りこぼしている。
            WindowEvent::PointerButton { state, button, .. }
                if map_button_source(button) == Some(daw_ui_platform::MouseButton::Left) =>
            {
                if *state == winit::event::ElementState::Released {
                    let lost = self.own_drag.session.take().is_some_and(|d| d.focus_lost);
                    if lost {
                        self.dispatch_platform_event(PlatformEvent::Focus(false));
                    }
                } else {
                    self.end_own_drag(false);
                }
                false
            }
            _ => false,
        }
    }

    /// ドラッグが終わった。`commit` = 自分の窓に落ちた (移動を確定する)。
    #[cfg(target_os = "linux")]
    fn end_own_drag(&mut self, commit: bool) {
        let Some(drag) = self.own_drag.session.take() else { return };
        tracing::info!(moved_inside = commit, "OS file drag end (wayland)");
        crate::os_file_drag::set_main_pointer_down(false);
        crate::os_file_drag::set_main_pointer_outside(false);
        if !commit && let Some(state) = self.state.as_mut() {
            state.ui.cancel_drag();
        }
        self.dispatch_platform_event(PlatformEvent::PointerInput {
            button: map_button(winit::event::MouseButton::Left),
            state: map_state(winit::event::ElementState::Released),
        });
        if !commit {
            self.dispatch_platform_event(PlatformEvent::PointerLeft);
        }
        if drag.focus_lost {
            self.dispatch_platform_event(PlatformEvent::Focus(false));
        }
    }

    /// `FileDragTracker` が作った中立の file drag event を、自分のドラッグの戻りを除いて UI へ流す。
    pub(super) fn dispatch_file_drag_events(&mut self, events: Vec<PlatformEvent>) {
        for ev in events {
            if self.own_drag.owns(&ev) {
                continue;
            }
            if let PlatformEvent::FileDragDropped { paths, .. } = &ev {
                tracing::info!(?paths, "file dropped");
            }
            self.dispatch_platform_event(ev);
        }
    }
}
