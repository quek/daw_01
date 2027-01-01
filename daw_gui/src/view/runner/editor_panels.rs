//! 本体の中のエディタの、窓の側の仕事 (`crate::editor_link`): 絵を UI に貼れる texture として `AppData` へ渡し、UI が決めた
//! 行き先へキー・ボタン・動きを送り、プラグインが頼むカーソル・固定・クリップボードを本体の窓で行う。

use std::sync::Arc;

use daw_ui_renderer::WindowTexture;
use editor_wire::{Ask, BTN_EXTRA, BTN_MIDDLE, BTN_SIDE, Cursor, ToShell};

use winit::cursor::{CursorIcon as WinitCursor, CustomCursorSource};
use winit::platform::scancode::PhysicalKeyExtScancode as _;

use super::*;
use crate::editor_link::{Request, send_input};
use crate::state::editor_panel::{EditorPanel, EditorPicture, EditorPopup};
use crate::view::device_windows;
use crate::view::wayland_seat::{GuestSeat, Locks, Motion};

/// 本体の中のエディタが使う、窓の側の状態。
#[derive(Default)]
pub(super) struct EditorSeat {
    /// 押されているキー (evdev の番号)。
    held: std::collections::BTreeSet<u32>,
    /// そのうち、押したことをエディタへ送ったもの (離したことを UI へは渡さない)。
    sent: std::collections::BTreeSet<u32>,
    /// 最後に知らせた、キーを受けるエディタ。
    focus: Option<u32>,
    /// プラグインがカーソルを固定している間 (つまみの無限ドラッグ)。
    locked: bool,
    /// まだ送っていない動き。
    motion: Motion,
    /// このフレームで送るボタンの変化がある (動きは、その後に送る)。
    button_queued: bool,
    guest: Option<GuestSeat>,
    /// 最後に送ったロックの状態 (`None` = 送り直す)。
    locks: Option<Locks>,
}

impl EditorSeat {
    pub(super) fn new(window: &WinitWindow) -> Self {
        Self { guest: GuestSeat::attach(window), ..Default::default() }
    }
}

/// renderer に載せた窓の絵 (X 窓ごと)。
#[derive(Default)]
pub(super) struct EditorTextures(std::collections::HashMap<u32, (Arc<WindowTexture>, daw_ui_renderer::TextureHandle)>);

/// UI を組む前に呼ぶ。
pub(super) fn sync(state: &mut RunnerState) {
    let windows = crate::editor_link::take_frame();
    let RunnerState { app, renderer, editor_textures: EditorTextures(shown), .. } = state;
    let mut pictures = std::collections::HashMap::new();
    for (xid, w) in &windows {
        let Some(picture) = &w.picture else { continue };
        let handle = match shown.remove(xid) {
            Some((p, h)) if Arc::ptr_eq(&p, picture) => Some(h),
            old => {
                // 大きさが変わって、別の texture になった。
                if let Some((_, h)) = old {
                    renderer.destroy_texture(h);
                }
                renderer.import_texture(picture.texture().clone())
            }
        };
        if let Some(h) = handle {
            pictures.insert(*xid, (picture.clone(), h));
        }
    }
    // 残りは、閉じた窓のもの。
    shown.drain().for_each(|(_, (_, h))| renderer.destroy_texture(h));
    let picture = |xid: &u32| pictures.get(xid).map(|(p, h)| EditorPicture { texture: *h, size: p.size() });

    let panels = &mut app.ui_ephemeral.editor_panels;
    panels.clear();
    for (xid, w) in windows.iter().filter(|(_, w)| w.parent.is_none()) {
        if let Some(picture) = picture(xid) {
            panels.insert(w.device, EditorPanel { xid: *xid, picture, popups: Vec::new() });
        }
    }
    let mut popups: Vec<_> = windows.iter().filter_map(|(xid, w)| Some((*xid, w.parent?, w))).collect();
    popups.sort_unstable_by_key(|(_, _, w)| w.order);
    for (xid, parent, w) in popups {
        if let (Some(picture), Some(panel)) = (picture(&xid), panels.get_mut(&w.device)) {
            panel.popups.push(EditorPopup { xid, parent, at: w.at, picture });
        }
    }
    *shown = pictures;
}

/// キーを、focus のあるエディタへ。`true` = 渡した (UI のショートカットにはしない。プラグインが使わなかったキーは
/// plugin_host が `EditorKey` で返してくる)。
pub(super) fn key(state: &mut RunnerState, event: &winit::event::KeyEvent) -> bool {
    let Some(code) = event.physical_key.to_scancode() else { return false };
    let seat = &mut state.editor_seat;
    if event.state.is_pressed() {
        seat.held.insert(code);
        if seat.focus.is_none() {
            return false;
        }
        // 押しっぱなしの繰り返しは、X の側が自分で作る。
        if !event.repeat && seat.sent.insert(code) {
            send_input(&ToShell::Key { code, down: true });
        }
        // ロックの状態は、それを変えたキーより先に届いていることがある (受け手では二重に切り替わる)。キーの後で揃え直す。
        seat.locks = None;
        true
    } else {
        // focus を渡したときに押されていた分 (`KeyFocus` の `held`) も、離したことを送る。どれを押されたことにしたかは、
        // 配列を知っている受け手が決めている。
        if seat.held.remove(&code) && seat.focus.is_some() {
            send_input(&ToShell::Key { code, down: false });
            seat.locks = None;
        }
        seat.sent.remove(&code)
    }
}

/// 本体の窓が focus を得た / 失った (`activity.main_focused` を書いた後に呼ぶ)。
pub(super) fn window_focused(state: &mut RunnerState, focused: bool) {
    let seat = &mut state.editor_seat;
    seat.held.clear();
    if focused && let Some(guest) = &mut seat.guest {
        // winit は、focus を得たときにもう押されていたキーを知らせない。
        guest.dispatch();
        seat.held.extend(guest.entered());
    }
    sync_key_focus(state);
}

/// このフレームに UI が決めた、エディタへの入力を送る。OS の compositor と同じく、
/// 押した窓の focus を、押したボタンより先に知らせる。
pub(super) fn send_frame_input(state: &mut RunnerState) {
    sync_key_focus(state);
    state.app.ui_ephemeral.editor_input.flush();
    state.editor_seat.button_queued = false;
    send_motion(state);
}

/// 自分のファイルのドラッグが落とされた。最後に描いたフレームでエディタの上にいたら、そこへ落として `true`。
pub(super) fn drop_carried_files(state: &mut RunnerState) -> bool {
    let over = state.app.ui_ephemeral.editor_input.files.take();
    if let Some((xid, _)) = over {
        tracing::info!(xid, "files dropped on an editor in the main window");
        send_input(&ToShell::FilesDropped);
    }
    over.is_some()
}

/// キーを受けるエディタを知らせる (変わったときだけ)。
fn sync_key_focus(state: &mut RunnerState) {
    let app = &state.app;
    let focused = device_windows::focused(app, state.ui.focused_floating_window());
    let want = focused.and_then(|id| device_windows::accepts_input(app, id)).map(|e| e.xid);
    let seat = &mut state.editor_seat;
    if std::mem::replace(&mut seat.focus, want) == want {
        return;
    }
    seat.sent.clear();
    if want.is_some() {
        // focus を持っていない間のコピーを、貼り付けられるように。
        crate::editor_link::offer_clipboard();
        // 相手 (plugin_host) が替わっていても効くよう、focus を渡すたびに送る。
        seat.locks = seat.guest.as_ref().and_then(GuestSeat::locks);
        send_locks(seat);
    }
    send_input(&ToShell::KeyFocus { xid: want, held: seat.held.iter().copied().collect() });
}

/// winit が渡さない入力を受けて送る (event loop が 1 周するたび。キーの event は、もう送ってある)。
pub(super) fn guest_input(state: &mut RunnerState) {
    let seat = &mut state.editor_seat;
    let motion = seat.guest.as_mut().map(|g| {
        g.dispatch();
        g.motion()
    });
    add_motion(state, motion);
    let seat = &mut state.editor_seat;
    let locks = seat.guest.as_ref().and_then(GuestSeat::locks);
    if seat.focus.is_some() && locks != seat.locks {
        seat.locks = locks;
        send_locks(seat);
    }
}

fn send_locks(seat: &EditorSeat) {
    if let Some((locked, group)) = seat.locks {
        send_input(&ToShell::KeyLocks { locked, group });
    }
}

/// マウスの動きを、カーソルを固定しているエディタへ送る。
fn add_motion(state: &mut RunnerState, moved: Option<Motion>) {
    let seat = &mut state.editor_seat;
    let Some(moved) = moved.filter(|_| seat.locked) else { return };
    seat.motion.add(moved);
    if !seat.button_queued {
        send_motion(state);
    }
}

fn send_motion(state: &mut RunnerState) {
    let motion = std::mem::take(&mut state.editor_seat.motion);
    if motion == Motion::default() {
        return;
    }
    // 窓の論理 px → 物理 px → 書き出しの大きさで見せているときの縮尺 → 絵の倍率、の順に戻す。
    let view = export_view::ExportView::for_frame(&state.app, state.renderer.size());
    let view = view.map_or(1.0, |v| v.window_rect(daw_ui_renderer::Rect::new(0.0, 0.0, 1.0, 1.0)).w);
    let scale = f64::from(state.app.ui_ephemeral.editor_input.origin.2 * view).max(0.01);
    let px = state.window.inner().scale_factor() / scale;
    let to_plugin = |(x, y): (f64, f64)| (x * px, y * px);
    send_input(&ToShell::Relative { delta: to_plugin(motion.delta), unaccel: to_plugin(motion.unaccel) });
}

/// ボタンが変わった (UI が次のフレームで、pointer の下のエディタへ送る)。前の動きを先に、後の動きは後に送る。
pub(super) fn button_changed(state: &mut RunnerState, button: daw_ui_platform::MouseButton, down: bool) {
    use daw_ui_platform::MouseButton as B;
    let motion = state.editor_seat.guest.as_mut().map(|g| {
        g.dispatch();
        g.motion_before_button()
    });
    add_motion(state, motion);
    state.editor_seat.button_queued = true;
    // 左右は UI の pointer から取る。
    let code = match button {
        B::Middle => BTN_MIDDLE,
        B::Back => BTN_SIDE,
        B::Forward => BTN_EXTRA,
        B::Left | B::Right | B::Other(_) => return,
    };
    state.app.ui_ephemeral.editor_input.others.push((code, down));
    state.window.request_redraw();
}

/// ホイールが目盛りの無いもの (タッチパッドなど) か。
pub(super) fn wheel_kind(state: &mut RunnerState, delta: &winit::event::MouseScrollDelta) {
    state.app.ui_ephemeral.editor_input.smooth_wheel = matches!(delta, winit::event::MouseScrollDelta::PixelDelta(_));
}

/// 固定を外す。プラグインが戻した位置へカーソルを置く (つまみは押した所へ戻すので、たいてい動かない)。
fn release_lock(state: &mut RunnerState, at: Option<(u32, (f64, f64))>) {
    if !std::mem::take(&mut state.editor_seat.locked) {
        return;
    }
    state.editor_seat.motion = Motion::default();
    let input = &state.app.ui_ephemeral.editor_input;
    let (x, y, scale) = input.origin;
    let at = at.zip(input.pointer).and_then(|((xid, to), (on, from))| {
        let moved = (to.0 - from.0).abs().max((to.1 - from.1).abs()) * f64::from(scale) > 1.0;
        (xid == on && moved).then(|| {
            let at = daw_ui_renderer::Rect::new(x + to.0 as f32 * scale, y + to.1 as f32 * scale, 0.0, 0.0);
            let view = export_view::ExportView::for_frame(&state.app, state.renderer.size());
            let at = view.map_or(at, |v| v.window_rect(at));
            (at.x, at.y)
        })
    });
    state.window.unlock_pointer(at);
}

/// wl-shell が頼んできたこと。
pub(super) fn serve_requests(state: &mut RunnerState, event_loop: &dyn ActiveEventLoop) {
    for request in crate::editor_link::take_requests() {
        let request = match request {
            Request::Shell(r) => r,
            Request::CannotShow(device) => {
                state.app.editor_cannot_show_in_main(device);
                continue;
            }
        };
        let input = &state.app.ui_ephemeral.editor_input;
        let window = state.window.inner();
        match request {
            Ask::Cursor(cursor) => {
                // pointer がもう外れていれば、UI のカーソルのまま。
                if input.pointer.is_some() {
                    set_cursor(window.as_ref(), event_loop, cursor);
                }
            }
            Ask::Lock => {
                state.editor_seat.locked = true;
                if !state.window.lock_pointer() {
                    tracing::warn!("カーソルを固定できない");
                }
            }
            Ask::Unlock { at } => release_lock(state, at),
            Ask::Clipboard(text) => {
                state.ui.set_clipboard_text(text);
            }
        }
    }
}

fn set_cursor(window: &dyn winit::window::Window, event_loop: &dyn ActiveEventLoop, cursor: Cursor) {
    window.set_cursor_visible(cursor != Cursor::Hidden);
    let cursor = match cursor {
        Cursor::Hidden => return,
        Cursor::Default => WinitCursor::Default.into(),
        Cursor::Image { width, height, hotspot, bgra } => {
            let image = custom_cursor(width, height, hotspot, bgra).and_then(|source| {
                event_loop.create_custom_cursor(source).map_err(|e| e.to_string())
            });
            match image {
                Ok(c) => c.into(),
                Err(e) => {
                    tracing::warn!(%e, "プラグインのカーソルの絵を使えない");
                    WinitCursor::Default.into()
                }
            }
        }
    };
    window.set_cursor(cursor);
}

/// B, G, R, A (乗算済み) → winit の RGBA (乗算していない)。
fn custom_cursor(w: u32, h: u32, hotspot: (i32, i32), mut px: Vec<u8>) -> Result<CustomCursorSource, String> {
    for p in px.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]).max(1);
        let straight = |c: u8| u8::try_from((u32::from(c) * 255 / a).min(255)).unwrap_or(255);
        *p = [straight(p[2]), straight(p[1]), straight(p[0]), p[3]];
    }
    let side = |v: u32| u16::try_from(v).map_err(|e| e.to_string());
    let spot = |v: i32, max: u32| side(v.clamp(0, i32::try_from(max.saturating_sub(1)).unwrap_or(0)).unsigned_abs());
    CustomCursorSource::from_rgba(px, side(w)?, side(h)?, spot(hotspot.0, w)?, spot(hotspot.1, h)?).map_err(|e| e.to_string())
}
