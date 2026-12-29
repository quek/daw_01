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
use std::rc::Rc;

use fake_vst3::{FakeClass, FakeFactory, FakePlugin, as_factory, cid};
use vst3::Steinberg::Linux::{IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait};
use vst3::Steinberg::{
    FIDString, IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewTrait, IPluginFactory, TBool, ViewRect, char16, int16, kNotImplemented,
    kResultFalse, kResultTrue, tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, Window, WindowClass};
use x11rb::rust_connection::RustConnection;

/// `resizeView` で順に頼む大きさ。
const SIZES: [(i32, i32); 4] = [(400, 300), (500, 350), (300, 200), (450, 320)];

struct Ui {
    conn: RustConnection,
    window: Window,
}

struct State {
    /// 大きさを変え続けるか (`Resize`)、キーを受けるか (`Focus`)。
    resizes: bool,
    ui: RefCell<Option<Ui>>,
    frame: RefCell<Option<ComPtr<IPlugFrame>>>,
    /// エディタの中身の大きさ (`resizeView` の前に変わる)。
    size: Cell<(i32, i32)>,
    step: Cell<usize>,
}

impl State {
    fn poll_input(&self) {
        let Some(ui) = &*self.ui.borrow() else { return };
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

struct View {
    state: Rc<State>,
    timer: ComWrapper<Tick>,
}

/// `state` は plugin-main だけが触る (`IRunLoop` のコールバックも同じスレッド)。
struct Tick {
    state: Rc<State>,
    view: Cell<*mut IPlugView>,
}

impl Class for Tick {
    type Interfaces = (ITimerHandler,);
}

impl ITimerHandlerTrait for Tick {
    unsafe fn onTimer(&self) {
        let s = &self.state;
        if !s.resizes {
            s.poll_input();
            return;
        }
        let Some(&(w, h)) = SIZES.get(s.step.get()) else { return };
        s.step.set(s.step.get() + 1);
        s.size.set((w, h));
        let frame = s.frame.borrow().clone();
        if let Some(frame) = frame {
            println!("resizeView {w}x{h}");
            let mut rect = ViewRect { left: 0, top: 0, right: w, bottom: h };
            unsafe { frame.resizeView(self.view.get(), &mut rect) };
        }
    }
}

impl Class for View {
    type Interfaces = (IPlugView,);
}

impl View {
    fn create(resizes: bool) -> Option<ComPtr<IPlugView>> {
        let state = Rc::new(State {
            resizes,
            ui: RefCell::default(),
            frame: RefCell::default(),
            size: Cell::new((320, 240)),
            step: Cell::new(0),
        });
        let timer = ComWrapper::new(Tick { state: Rc::clone(&state), view: Cell::new(std::ptr::null_mut()) });
        let view = ComWrapper::new(Self { state, timer });
        let ptr = view.to_com_ptr::<IPlugView>()?;
        view.timer.view.set(ptr.as_ptr());
        Some(ptr)
    }

    fn run_loop(&self) -> Option<ComPtr<IRunLoop>> {
        self.state.frame.borrow().as_ref()?.cast::<IRunLoop>()
    }

    fn timer(&self) -> ComPtr<ITimerHandler> {
        self.timer.to_com_ptr::<ITimerHandler>().unwrap()
    }
}

impl IPlugViewTrait for View {
    unsafe fn isPlatformTypeSupported(&self, _type: FIDString) -> tresult {
        kResultTrue
    }

    unsafe fn attached(&self, parent: *mut c_void, _type: FIDString) -> tresult {
        let (conn, _) = RustConnection::connect(None).unwrap();
        let window = conn.generate_id().unwrap();
        let (w, h) = self.state.size.get();
        let mask = if self.state.resizes { EventMask::NO_EVENT } else { EventMask::KEY_PRESS | EventMask::BUTTON_PRESS | EventMask::FOCUS_CHANGE };
        let aux = CreateWindowAux::new().event_mask(mask);
        conn.create_window(0, window, parent as Window, 0, 0, w as u16, h as u16, 0, WindowClass::INPUT_OUTPUT, 0, &aux)
            .unwrap();
        conn.map_window(window).unwrap();
        conn.flush().unwrap();
        *self.state.ui.borrow_mut() = Some(Ui { conn, window });
        let run_loop = self.run_loop().expect("IPlugFrame から IRunLoop を取れる");
        unsafe { run_loop.registerTimer(self.timer().as_ptr(), if self.state.resizes { 200 } else { 20 }) }
    }

    unsafe fn removed(&self) -> tresult {
        if let Some(l) = self.run_loop() {
            unsafe { l.unregisterTimer(self.timer().as_ptr()) };
        }
        self.state.ui.borrow_mut().take();
        kResultTrue
    }

    unsafe fn onWheel(&self, _distance: f32) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyDown(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyUp(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }

    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        let (w, h) = self.state.size.get();
        unsafe { *size = ViewRect { left: 0, top: 0, right: w, bottom: h } };
        kResultTrue
    }

    unsafe fn onSize(&self, new_size: *mut ViewRect) -> tresult {
        let r = unsafe { *new_size };
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        println!("onSize {w}x{h}");
        if let Some(ui) = &*self.state.ui.borrow() {
            ui.conn.configure_window(ui.window, &ConfigureWindowAux::new().width(w as u32).height(h as u32)).unwrap();
            ui.conn.flush().unwrap();
        }
        self.state.size.set((w, h));
        kResultTrue
    }

    unsafe fn onFocus(&self, _state: TBool) -> tresult {
        kNotImplemented
    }

    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        *self.state.frame.borrow_mut() = unsafe { ComRef::from_raw(frame) }.map(|f| f.to_com_ptr());
        kResultTrue
    }

    unsafe fn canResize(&self) -> tresult {
        kResultTrue
    }

    unsafe fn checkSizeConstraint(&self, _rect: *mut ViewRect) -> tresult {
        kResultTrue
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
    let class = |id, name, resizes| FakeClass {
        cid: cid(id),
        category: "Audio Module Class",
        name,
        create: Box::new(move || FakePlugin::unknown(None, move |_| View::create(resizes))),
    };
    as_factory(&FakeFactory::new(vec![class(b'R', "Resize", true), class(b'F', "Focus", false)])).into_raw()
}
