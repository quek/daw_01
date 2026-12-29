//! 小さな VST3 (`tests/fixtures/fake_vst3.rs`) を DSO 無しで読み込ませて、ホストの側の手順を確かめる。

#[path = "../tests/fixtures/fake_vst3.rs"]
#[allow(dead_code)]
mod fake_vst3;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use fake_vst3::{FakeClass, FakeComponent, FakeController, FakeFactory, FakePlugin, as_factory, cid};
use vst3::Steinberg::Linux::{IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait};
use vst3::Steinberg::Vst::IHostApplication;
use vst3::Steinberg::{
    FIDString, FUnknown, IPlugFrame, IPlugView, IPlugViewTrait, TBool, ViewRect, char16, int16, kNotImplemented, kResultFalse, kResultTrue,
    tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use crate::module_cache::Vst3Module;
use crate::plugin_instance::{HostCallbacks, LoadedPlugin};
use crate::vst3_plugin::{Vst3Plugin, probe_factory};

/// 期限が来た回数だけ数えるタイマー。
#[derive(Clone, Default)]
struct Timer(Rc<Cell<u32>>);

impl Class for Timer {
    type Interfaces = (ITimerHandler,);
}

impl ITimerHandlerTrait for Timer {
    unsafe fn onTimer(&self) {
        self.0.set(self.0.get() + 1);
    }
}

impl Timer {
    /// 次の期限が来た後の時刻で run loop を 1 周し、呼ばれたかを返す。
    fn fires(&self) -> bool {
        thread_local!(static NOW: Cell<Instant> = Cell::new(Instant::now()));
        let before = self.0.get();
        NOW.set(NOW.get() + Duration::from_secs(60));
        crate::run_loop::dispatch(&[], NOW.get());
        self.0.get() > before
    }
}

/// 同じ DSO の全 instance の仕事を 1 つの run loop に載せる、JUCE 8.0.1 以前と VSTGUI 4.14 の登録の仕方。最初に開いた
/// エディタの run loop に 1 回だけ登録し、閉じるときは frame から引いて外す。
#[derive(Default)]
struct SharedLoop {
    timer: Timer,
    registered: Cell<bool>,
}

struct View {
    shared: Rc<SharedLoop>,
    frame: RefCell<Option<ComPtr<IPlugFrame>>>,
}

impl Class for View {
    type Interfaces = (IPlugView,);
}

impl View {
    fn run_loop(&self) -> Option<ComPtr<IRunLoop>> {
        self.frame.borrow().as_ref()?.cast::<IRunLoop>()
    }
}

impl IPlugViewTrait for View {
    unsafe fn isPlatformTypeSupported(&self, _type: FIDString) -> tresult {
        kResultTrue
    }

    unsafe fn attached(&self, _parent: *mut c_void, _type: FIDString) -> tresult {
        if !self.shared.registered.replace(true) {
            let handler = ComWrapper::new(self.shared.timer.clone()).to_com_ptr::<ITimerHandler>().unwrap();
            return unsafe { self.run_loop().unwrap().registerTimer(handler.as_ptr(), 10) };
        }
        kResultTrue
    }

    unsafe fn removed(&self) -> tresult {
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
        unsafe { *size = ViewRect { left: 0, top: 0, right: 320, bottom: 240 } };
        kResultTrue
    }

    unsafe fn onSize(&self, _new_size: *mut ViewRect) -> tresult {
        kResultTrue
    }

    unsafe fn onFocus(&self, _state: TBool) -> tresult {
        kNotImplemented
    }

    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        *self.frame.borrow_mut() = unsafe { ComRef::from_raw(frame) }.map(|f| f.to_com_ptr());
        kResultTrue
    }

    unsafe fn canResize(&self) -> tresult {
        kResultTrue
    }

    unsafe fn checkSizeConstraint(&self, _rect: *mut ViewRect) -> tresult {
        kResultTrue
    }
}

fn class(id: u8, category: &'static str, create: impl Fn() -> ComPtr<FUnknown> + 'static) -> FakeClass {
    FakeClass { cid: cid(id), category, name: "Fake", create: Box::new(create) }
}

fn plugin_class(shared: &Rc<SharedLoop>) -> FakeClass {
    let shared = Rc::clone(shared);
    let create = move || {
        let shared = Rc::clone(&shared);
        FakePlugin::unknown(None, move |_| {
            ComWrapper::new(View { shared: Rc::clone(&shared), frame: RefCell::default() }).to_com_ptr::<IPlugView>()
        })
    };
    class(b'P', "Audio Module Class", create)
}

fn load(module: &std::sync::Arc<Vst3Module>) -> Vst3Plugin {
    Vst3Plugin::load(std::sync::Arc::clone(module), Path::new("fake.vst3"), "", HostCallbacks::noop()).unwrap()
}

fn open_editor(plugin: &mut Vst3Plugin) {
    plugin.gui_create_embedded().unwrap();
    plugin.gui_set_parent(1).unwrap();
}

/// 同じ VST3 のエディタを 2 枚開いて、run loop に載っている方を閉じても (その instance を消しても)、残りは動き続ける。
/// DSO を畳むと、解除し忘れた登録も消える。
#[test]
fn closing_one_editor_keeps_the_run_loop_of_the_other() {
    let _entered = crate::run_loop::enter();
    let shared = Rc::new(SharedLoop::default());
    let module = Vst3Module::from_factory(as_factory(&FakeFactory::new(vec![plugin_class(&shared)])));
    let (mut a, mut b) = (load(&module), load(&module));
    open_editor(&mut a);
    open_editor(&mut b);
    assert!(shared.timer.fires());
    a.gui_destroy();
    assert!(shared.timer.fires(), "片方を閉じた後");
    drop(a);
    assert!(shared.timer.fires(), "閉じた方の instance を消した後");
    drop(b);
    drop(module);
    assert!(!shared.timer.fires(), "DSO を畳んだ後");
}

/// class を作る前に `setHostContext` で受けた context の run loop が、エディタを開かなくても回る。DSO を畳むと止まる。
#[test]
fn the_factory_gets_a_host_context_whose_run_loop_works_without_an_editor() {
    let _entered = crate::run_loop::enter();
    let factory = FakeFactory::new(Vec::new());
    let module = Vst3Module::from_factory(as_factory(&factory));
    let contexts = factory.contexts.lock().unwrap().clone();
    let [Some(context)] = &contexts[..] else { panic!("setHostContext は 1 回: {}", contexts.len()) };
    assert!(context.cast::<IHostApplication>().is_some());
    let run_loop = context.cast::<IRunLoop>().expect("IRunLoop を取れる");
    let timer = Timer::default();
    let handler = ComWrapper::new(timer.clone()).to_com_ptr::<ITimerHandler>().unwrap();
    assert_eq!(unsafe { run_loop.registerTimer(handler.as_ptr(), 10) }, kResultTrue);
    assert!(timer.fires());
    drop(module);
    assert!(!timer.fires(), "DSO を畳んだ後");
}

/// 登録を回す人がいない走査では、run loop を持たない context を渡す。
#[test]
fn a_scan_gets_a_host_context_without_a_run_loop() {
    let factory = FakeFactory::new(Vec::new());
    let _module = Vst3Module::from_factory(as_factory(&factory));
    let contexts = factory.contexts.lock().unwrap().clone();
    let [Some(context)] = &contexts[..] else { panic!("setHostContext は 1 回: {}", contexts.len()) };
    assert!(context.cast::<IHostApplication>().is_some());
    assert!(context.cast::<IRunLoop>().is_none());
}

/// 走査は、controller が別のクラスで、component とつなぐまで `createView` が null を返すプラグイン (JUCE) の
/// エディタも見つける。
#[test]
fn a_scan_finds_the_editor_of_a_separate_controller() {
    let view = |connected: bool| {
        let view = View { shared: Rc::default(), frame: RefCell::default() };
        connected.then(|| ComWrapper::new(view).to_com_ptr::<IPlugView>()).flatten()
    };
    let factory = FakeFactory::new(vec![
        class(b'P', "Audio Module Class", || FakeComponent::unknown(Some(cid(b'C')), |_| None)),
        class(b'C', "Component Controller Class", move || FakeController::unknown(None, view)),
    ]);
    assert!(probe_factory(&as_factory(&factory), "").unwrap().has_embedded_gui);
}
