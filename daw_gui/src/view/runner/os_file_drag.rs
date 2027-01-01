//! r.md #141: アレンジ widget が予約した OS のファイルドラッグ (`ui_ephemeral.pending_os_file_drag`)
//! をフレームの後に行い、その後始末をする。`Runner` の private field を触るので子モジュール。
//!
//! ドラッグは動かし始めから compositor が握り、終わるまで pointer の入力は届かない (docs/plan_wayland_native.md §8.2)。
//! widget のクリップの移動はそのまま続けさせ、代わりに drag の event を写す ([`Runner::own_drag_event`]):
//! 自分の窓の上の位置 = pointer の移動、自分の窓への drop = ボタンを離した (移動の確定)、それ以外の終わり方
//! (他の窓へ落ちた / 取り消し) = 移動の取り消し (クリップは元の位置に残る)。本体の中のプラグインエディタに落としたら、
//! 他の窓と同じようにファイルを渡して、移動は取り消す。

use super::*;

/// 自分が出している OS のファイルドラッグ。
#[derive(Default)]
pub(super) struct OwnDrag {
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
        self.start_file_drag(event_loop, paths);
    }

    /// winit の `start_drag` (`text/uri-list`、Copy)。非同期に終わる ([`Self::own_drag_event`])。
    /// 始められなければ、窓の中の移動だけが続く。
    fn start_file_drag(&mut self, event_loop: &dyn ActiveEventLoop, paths: Vec<std::path::PathBuf>) {
        use winit::data_transfer::{DataTransferSendBuilder, SendData, TypeHint};
        use winit::event_loop::DndAction;
        let Some(state) = self.state.as_mut() else { return };
        let uris: Vec<String> = paths.iter().filter_map(|p| daw_ui_platform::winit_backend::path_to_file_uri(p)).collect();
        if uris.is_empty() {
            return;
        }
        tracing::info!(files = ?paths, "OS file drag start");
        let data = DataTransferSendBuilder::new(uris)
            .with_type(TypeHint::UriList, |uris, _| Some(SendData::Uris(uris.clone())))
            .build();
        if let Err(e) = event_loop.start_drag(state.window.inner().id(), data, &[DndAction::Copy], None) {
            tracing::warn!(error = ?e, "OS file drag failed");
            return;
        }
        state.app.ui_ephemeral.own_file_drag = paths;
        let now = state.input.latest_modifiers();
        self.own_drag = Some(OwnDrag { modifiers: [now; 2], ..OwnDrag::default() });
    }

    /// 自分のドラッグの間の窓の event。`true` = 消費した。
    pub(super) fn own_drag_event(&mut self, event: &WindowEvent) -> bool {
        let Some(drag) = self.own_drag.as_mut() else { return false };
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
                let on_editor = self.state.as_mut().is_some_and(editor_panels::drop_carried_files);
                self.end_own_drag(!on_editor);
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
                    let lost = self.take_own_drag().is_some_and(|d| d.focus_lost);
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

    fn take_own_drag(&mut self) -> Option<OwnDrag> {
        if let Some(state) = self.state.as_mut() {
            state.app.ui_ephemeral.own_file_drag.clear();
        }
        self.own_drag.take()
    }

    /// ドラッグが終わった。`commit` = 自分の窓に落ちた (移動を確定する)。
    fn end_own_drag(&mut self, commit: bool) {
        let Some(drag) = self.take_own_drag() else { return };
        tracing::info!(moved_inside = commit, "OS file drag end");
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
        // 出している間は、入る / 動く / 出るのどれも自分のもの (他のアプリからの drag は、自分が出し終えた後でないと
        // 窓に入れない)。
        if self.own_drag.is_some() {
            return;
        }
        for ev in events {
            if let PlatformEvent::FileDragDropped { paths, .. } = &ev {
                tracing::info!(?paths, "file dropped");
            }
            self.dispatch_platform_event(ev);
        }
    }
}
