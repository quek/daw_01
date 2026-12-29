//! `make test-wayland` のエディタの検査で開く VST3 (`cargo build -p daw_plugin_host --example editor_vst3`)。
//! 起きたことを stdout に 1 行ずつ出す。
//!
//! - class id `52…` ("Resize"): 開いている間、0.2 秒ごとに `resizeView` で大きさを変える。`getSize` は JUCE と同じく、`onSize` の前から
//!   新しい大きさを答える。自分の窓は `onSize` でしか直さない。`onSize WxH` を出す。
//! - class id `46…` ("Focus"): クリックされると自分の窓に X の入力 focus を取る。押されたキーを `key <X の keycode>` で、focus の
//!   出入りを `focus in` / `focus out` で出す。

#![allow(non_snake_case)]

#[allow(dead_code)]
mod fake_vst3;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;

use fake_vst3::{Editor, FakeClass, FakeFactory, FakePlugin, FakeView, as_factory, cid};
use vst3::ComPtr;
use vst3::Steinberg::Linux::IRunLoop;
use vst3::Steinberg::{IPlugFrame, IPlugFrameTrait, IPlugView, IPluginFactory, ViewRect};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, Window, WindowClass};
use x11rb::rust_connection::RustConnection;

/// `resizeView` で順に頼む大きさ。
const SIZES: [(i32, i32); 4] = [(400, 300), (500, 350), (300, 200), (450, 320)];

/// プラグインの子窓。
struct Ui {
    conn: RustConnection,
    window: Window,
}

impl Ui {
    fn open(parent: *mut c_void, (w, h): (i32, i32), events: EventMask) -> Self {
        let (conn, _) = RustConnection::connect(None).unwrap();
        let window = conn.generate_id().unwrap();
        let aux = CreateWindowAux::new().event_mask(events);
        conn.create_window(0, window, parent as Window, 0, 0, w as u16, h as u16, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
        conn.map_window(window).unwrap();
        conn.flush().unwrap();
        Self { conn, window }
    }
}

struct Resize {
    ui: RefCell<Option<Ui>>,
    /// エディタの中身の大きさ (`resizeView` の前に変わる)。
    size: Cell<(i32, i32)>,
    step: Cell<usize>,
}

impl Editor for Resize {
    const TICK_MS: u64 = 200;

    fn attached(&self, parent: *mut c_void, _run_loop: &ComPtr<IRunLoop>) {
        self.ui.replace(Some(Ui::open(parent, self.size.get(), EventMask::NO_EVENT)));
    }

    fn removed(&self, _frame: Option<&ComPtr<IRunLoop>>) {
        self.ui.take();
    }

    fn size(&self) -> (i32, i32) {
        self.size.get()
    }

    fn on_size(&self, (w, h): (i32, i32)) {
        println!("onSize {w}x{h}");
        if let Some(ui) = &*self.ui.borrow() {
            ui.conn.configure_window(ui.window, &ConfigureWindowAux::new().width(w as u32).height(h as u32)).unwrap();
            ui.conn.flush().unwrap();
        }
        self.size.set((w, h));
    }

    fn tick(&self, frame: &ComPtr<IPlugFrame>) {
        let Some(&(right, bottom)) = SIZES.get(self.step.get()) else { return };
        self.step.set(self.step.get() + 1);
        self.size.set((right, bottom));
        println!("resizeView {right}x{bottom}");
        let mut rect = ViewRect { left: 0, top: 0, right, bottom };
        unsafe { frame.resizeView(std::ptr::null_mut(), &mut rect) };
    }
}

#[derive(Default)]
struct Focus(RefCell<Option<Ui>>);

impl Editor for Focus {
    const TICK_MS: u64 = 20;

    fn attached(&self, parent: *mut c_void, _run_loop: &ComPtr<IRunLoop>) {
        let events = EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::FOCUS_CHANGE;
        self.0.replace(Some(Ui::open(parent, self.size(), events)));
    }

    fn removed(&self, _frame: Option<&ComPtr<IRunLoop>>) {
        self.0.take();
    }

    fn tick(&self, _frame: &ComPtr<IPlugFrame>) {
        let ui = self.0.borrow();
        let Some(ui) = &*ui else { return };
        while let Some(event) = ui.conn.poll_for_event().unwrap() {
            match event {
                Event::ButtonPress(e) => {
                    ui.conn.set_input_focus(InputFocus::PARENT, ui.window, e.time).unwrap();
                    ui.conn.flush().unwrap();
                }
                Event::KeyPress(e) => println!("key {}", e.detail),
                Event::FocusIn(_) => println!("focus in"),
                Event::FocusOut(_) => println!("focus out"),
                _ => {}
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn ModuleEntry(_library: *mut c_void) -> bool {
    true
}

#[unsafe(no_mangle)]
extern "C" fn ModuleExit() -> bool {
    true
}

#[unsafe(no_mangle)]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    let class = |id, name, view: fn() -> ComPtr<IPlugView>| FakeClass {
        cid: cid(id),
        category: "Audio Module Class",
        name,
        create: Box::new(move || FakePlugin::unknown(None, move |_| Some(view()))),
    };
    let resize = || FakeView::create(Resize { ui: RefCell::default(), size: Cell::new((320, 240)), step: Cell::new(0) });
    let focus = || FakeView::create(Focus::default());
    as_factory(&FakeFactory::new(vec![class(b'R', "Resize", resize), class(b'F', "Focus", focus)])).into_raw()
}
