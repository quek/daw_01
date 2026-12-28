//! M8 Integration Tests
//!
//! Phase 30-34 の機能を `UiHost::frame` 経由で end-to-end に検証する:
//! (Phase 29 の lib undo/history は S4a で撤去済 — undo SSoT はアプリ層)。
//! - Phase 30: shortcut が `take_shortcut(name)` で消費される
//! - Phase 30: focus traversal が Tab で次の focusable に移動する
//! - Phase 31: NoopClipboard で paste が None / set が握りつぶされる
//! - Phase 32: `AppEvent::FileDropped` → `InputAccumulator` → `take_file_drop_in_rect`
//! - Phase 33: `take_drag_rect_in_rect` が press → drag → release で finished=true を返す

#![allow(clippy::field_reassign_with_default)]

use std::path::PathBuf;

use daw_ui_core::{
    ClipboardProvider, DroppedFiles, FrameInput, InputAccumulator, NoopClipboard, PointerFrame, UiHost, WidgetId,
};
use daw_ui_platform::{
    AppEvent, ElementState, KeyEvent, Modifiers, PhysicalKey, PhysicalPosition, PhysicalSize,
};
use daw_ui_renderer::{Rect, Scene};

struct Model;

fn model() -> Model {
    Model
}

fn run<F>(host: &mut UiHost<Model>, model: &mut Model, input: FrameInput, f: F)
where
    F: for<'a> FnOnce(&'a Model, &mut daw_ui_core::Ui<'a, Model>),
{
    let mut scene = Scene::new();
    let screen = PhysicalSize { width: 800, height: 600 };
    host.frame(model, &mut scene, screen, input, f);
}

// ============================================================
// Phase 30: shortcut
// ============================================================

// S4a: lib undo/history (旧 Phase 29 の undoable_edit_round_trip) は撤去。undo はアプリ層の
// 責務になったため、Edit は forward の Mutate のみ (forward apply の検証は edit.rs の unit test)。
// Ctrl+Z / Ctrl+Y の shortcut 名マッチ自体は下の take_shortcut テストで引き続き検証する。

#[test]
fn shortcut_take_consumes_match() {
    let mut host: UiHost<Model> = UiHost::no_redraw();
    let mut m = model();

    let mut input = FrameInput::default();
    input.pointer.modifiers = Modifiers { ctrl: true, ..Modifiers::empty() };
    input.keyboard = vec![KeyEvent {
        state: ElementState::Pressed,
        text: None,
        physical_key: PhysicalKey::Char('Z'), repeat: false
    }];

    let mut got_undo = false;
    let mut got_redo = false;
    run(&mut host, &mut m, input, |_, ui| {
        got_undo = ui.take_shortcut("undo");
        got_redo = ui.take_shortcut("redo");
    });

    assert!(got_undo, "Ctrl+Z should match 'undo'");
    assert!(!got_redo, "Ctrl+Z should NOT match 'redo'");
}

#[test]
fn shortcut_redo_with_ctrl_y() {
    let mut host: UiHost<Model> = UiHost::no_redraw();
    let mut m = model();

    let mut input = FrameInput::default();
    input.pointer.modifiers = Modifiers { ctrl: true, ..Modifiers::empty() };
    input.keyboard = vec![KeyEvent {
        state: ElementState::Pressed,
        text: None,
        physical_key: PhysicalKey::Char('Y'), repeat: false
    }];

    let mut got_redo = false;
    run(&mut host, &mut m, input, |_, ui| {
        got_redo = ui.take_shortcut("redo");
    });

    assert!(got_redo, "Ctrl+Y should match 'redo' (alias)");
}

// ============================================================
// Phase 30: focus traversal
// ============================================================

#[test]
fn tab_traversal_moves_focus_in_order() {
    let mut host: UiHost<Model> = UiHost::no_redraw();
    let mut m = model();

    let wid_a = WidgetId::ROOT.child("a");
    let wid_b = WidgetId::ROOT.child("b");

    // フレーム 1: focusable に登録 + a に focus
    run(&mut host, &mut m, FrameInput::default(), |_, ui| {
        ui.focusable(wid_a, Rect { x: 0.0, y: 0.0, w: 100.0, h: 30.0 });
        ui.focusable(wid_b, Rect { x: 0.0, y: 30.0, w: 100.0, h: 30.0 });
        ui.set_focus(wid_a);
    });
    assert_eq!(host.focused_widget(), Some(wid_a));

    // フレーム 2: Tab で次に移動
    let mut input = FrameInput::default();
    input.keyboard = vec![KeyEvent {
        state: ElementState::Pressed,
        text: None,
        physical_key: PhysicalKey::Tab, repeat: false
    }];
    run(&mut host, &mut m, input, |_, ui| {
        ui.focusable(wid_a, Rect { x: 0.0, y: 0.0, w: 100.0, h: 30.0 });
        ui.focusable(wid_b, Rect { x: 0.0, y: 30.0, w: 100.0, h: 30.0 });
    });
    assert_eq!(host.focused_widget(), Some(wid_b), "Tab moved focus a → b");
}

// ============================================================
// Phase 31: clipboard (NoopClipboard で paste = None)
// ============================================================

#[test]
fn noop_clipboard_paste_returns_none() {
    let mut host: UiHost<Model> = UiHost::no_redraw().with_clipboard(NoopClipboard);
    let mut m = model();

    // Ctrl+V (paste shortcut) を発射しても、NoopClipboard は None を返す。
    let mut input = FrameInput::default();
    input.pointer.modifiers = Modifiers { ctrl: true, ..Modifiers::empty() };
    input.keyboard = vec![KeyEvent {
        state: ElementState::Pressed,
        text: None,
        physical_key: PhysicalKey::Char('V'), repeat: false
    }];

    let mut paste_result: Option<String> = None;
    run(&mut host, &mut m, input, |_, ui| {
        paste_result = ui.take_clipboard_paste();
    });
    assert!(paste_result.is_none(), "NoopClipboard should return None on paste");
}

/// 書いた text が provider へ渡るのはフレームの末尾。同じフレームで読めば、いま書いたほうが返る。
#[test]
fn paste_reads_the_text_written_in_the_same_frame() {
    struct Before;
    impl ClipboardProvider for Before {
        fn get_text(&mut self) -> Option<String> {
            Some("before".into())
        }
        fn set_text(&mut self, _text: String) {}
    }
    let mut host: UiHost<Model> = UiHost::no_redraw().with_clipboard(Before);
    let mut input = FrameInput::default();
    input.pointer.modifiers = Modifiers { ctrl: true, ..Modifiers::empty() };
    input.keyboard = vec![KeyEvent {
        state: ElementState::Pressed,
        text: None,
        physical_key: PhysicalKey::Char('V'), repeat: false
    }];

    let mut read = Vec::new();
    run(&mut host, &mut model(), input, |_, ui| {
        read.push(ui.read_clipboard_text());
        ui.set_clipboard_text("written".into());
        read.push(ui.read_clipboard_text());
        read.push(ui.take_clipboard_paste());
        read.push(ui.take_clipboard_paste());
    });
    assert_eq!(read, [Some("before".into()), Some("written".into()), Some("written".into()), None]);
}

// ============================================================
// Phase 32: file drop
// ============================================================

#[test]
fn file_drop_consumed_by_take_in_rect() {
    let mut host: UiHost<Model> = UiHost::no_redraw();
    let mut m = model();

    // InputAccumulator 経由で file drop event を ingest
    let mut accum = InputAccumulator::new();
    accum.ingest(&AppEvent::PointerMoved(PhysicalPosition { x: 50.0, y: 50.0 }));
    accum.ingest(&AppEvent::FileDragEntered { pos: None });
    accum.ingest(&AppEvent::FileDragDropped { paths: vec![PathBuf::from("/tmp/x.wav")], pos: None });

    let input = accum.take_input(&host);
    assert!(input.file_drop.is_some(), "file_drop should be Some after drop");
    let drop = input.file_drop.as_ref().unwrap();
    assert_eq!(drop.paths.len(), 1);
    assert!((drop.position.0 - 50.0).abs() < 1e-5);

    let mut drop_received: Option<DroppedFiles> = None;
    run(&mut host, &mut m, input, |_, ui| {
        let rect = Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };
        drop_received = ui.take_file_drop_in_rect(rect);
    });
    let drop = drop_received.expect("file drop should be consumed");
    assert_eq!(drop.paths.len(), 1);
    assert_eq!(drop.paths[0], PathBuf::from("/tmp/x.wav"));
    // Phase 32 → daw_01 #023 拡張: caller が drop position を受け取れる。
    assert!((drop.position.0 - 50.0).abs() < 1e-5);
    assert!((drop.position.1 - 50.0).abs() < 1e-5);
}

#[test]
fn file_drop_outside_rect_returns_none() {
    let mut host: UiHost<Model> = UiHost::no_redraw();
    let mut m = model();

    let mut accum = InputAccumulator::new();
    accum.ingest(&AppEvent::PointerMoved(PhysicalPosition { x: 500.0, y: 500.0 }));
    accum.ingest(&AppEvent::FileDragDropped { paths: vec![PathBuf::from("/tmp/x.wav")], pos: None });
    let input = accum.take_input(&host);

    let mut drop_received: Option<DroppedFiles> = None;
    run(&mut host, &mut m, input, |_, ui| {
        // drop pos = (500, 500) は (0, 0, 100, 100) の外
        let rect = Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };
        drop_received = ui.take_file_drop_in_rect(rect);
    });
    assert!(drop_received.is_none());
}

// ============================================================
// Phase 33: drag_rect
// ============================================================

#[test]
fn drag_rect_press_drag_release_lifecycle() {
    let mut host: UiHost<Model> = UiHost::no_redraw();
    let mut m = model();
    let bounds = Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 };
    let wid = WidgetId::ROOT.child("drag_test");

    // フレーム 1: press at (50, 50)
    let mut input = FrameInput::default();
    input.pointer = PointerFrame {
        pos: Some((50.0, 50.0)),
        primary_just_pressed: true,
        primary_pressed: true,
        ..PointerFrame::default()
    };
    let mut got_drag: Option<bool> = None;
    let mut finished: Option<bool> = None;
    run(&mut host, &mut m, input, |_, ui| {
        let r = ui.take_drag_rect_in_rect(wid, bounds);
        got_drag = Some(r.is_some());
        finished = r.map(|d| d.finished);
    });
    assert_eq!(got_drag, Some(true), "press should start drag");
    assert_eq!(finished, Some(false), "press frame: not finished");

    // フレーム 2: hold-move to (100, 100)
    let mut input = FrameInput::default();
    input.pointer = PointerFrame {
        pos: Some((100.0, 100.0)),
        primary_pressed: true,
        ..PointerFrame::default()
    };
    let mut finished_2: Option<bool> = None;
    run(&mut host, &mut m, input, |_, ui| {
        let r = ui.take_drag_rect_in_rect(wid, bounds);
        finished_2 = r.map(|d| d.finished);
    });
    assert_eq!(finished_2, Some(false), "hold-move frame: not finished");

    // フレーム 3: release at (100, 100)
    let mut input = FrameInput::default();
    input.pointer = PointerFrame {
        pos: Some((100.0, 100.0)),
        primary_just_released: true,
        ..PointerFrame::default()
    };
    let mut finished_3: Option<bool> = None;
    let mut start_3: Option<(f32, f32)> = None;
    let mut end_3: Option<(f32, f32)> = None;
    run(&mut host, &mut m, input, |_, ui| {
        let r = ui.take_drag_rect_in_rect(wid, bounds);
        finished_3 = r.map(|d| d.finished);
        start_3 = r.map(|d| d.start);
        end_3 = r.map(|d| d.end);
    });
    assert_eq!(finished_3, Some(true), "release frame: finished=true");
    assert_eq!(start_3, Some((50.0, 50.0)));
    assert_eq!(end_3, Some((100.0, 100.0)));

    // フレーム 4: state クリア → drag = None
    let mut got_4: Option<bool> = None;
    run(&mut host, &mut m, FrameInput::default(), |_, ui| {
        got_4 = Some(ui.take_drag_rect_in_rect(wid, bounds).is_some());
    });
    assert_eq!(got_4, Some(false), "after release: drag cleared");
}

// ============================================================
// 自動 redraw の抑止 (`set_redraw_suppressed`)
// ============================================================

/// 抑止が止めるのは widget の継続アニメ要求 (`Ui::request_redraw`) だけで、edits による redraw は止めない。
/// edit は model を変えた (= 今の絵が古い) ので、見えているかに関係なく結果を描く 1 フレームが要る —
/// 止めると、非アクティブな窓へ外からファイルを落とした結果が、マウスを動かすまで描かれなかった。
#[test]
fn redraw_suppression_stops_widget_animation_but_not_edits() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Count(u32);
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let mut host: UiHost<Count> = UiHost::new(move || {
        c.fetch_add(1, Ordering::SeqCst);
    });
    host.set_redraw_suppressed(true);
    let mut m = Count(0);
    let frame = |host: &mut UiHost<Count>, m: &mut Count, f: &dyn Fn(&mut daw_ui_core::Ui<'_, Count>)| {
        let mut scene = Scene::new();
        host.frame(m, &mut scene, PhysicalSize { width: 800, height: 600 }, FrameInput::default(), |_, ui| f(ui));
    };

    frame(&mut host, &mut m, &|ui| ui.request_redraw());
    assert_eq!(calls.load(Ordering::SeqCst), 0, "抑止中は widget の継続アニメ要求で描かない");

    frame(&mut host, &mut m, &|ui| {
        ui.push_edit(daw_ui_core::Edit::mutate(|m: &mut Count| m.0 += 1));
    });
    assert_eq!(m.0, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "抑止中でも edit の結果は描く");
}
