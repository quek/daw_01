//! 検査のための小さな VST3 の部品 (音は出さない)。`examples` の cdylib (`editor_vst3.rs`) と、daw_plugin_host の
//! 単体テストの両方が読む。

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void};
use std::marker::PhantomData;
use std::rc::Rc;

use vst3::Steinberg::Vst::{
    BusDirection, BusDirections_, BusInfo, IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentHandler, IComponentHandlerTrait, IComponentTrait, IConnectionPoint,
    IConnectionPointTrait, IEditController, IEditControllerTrait, IMessage, IParamValueQueueTrait, IParameterChangesTrait, IoMode, MediaType, MediaTypes_, ParamID, ParamValue, ParameterInfo, ProcessData, ProcessSetup, RestartFlags_, RoutingInfo,
    SpeakerArrangement, String128, TChar,
};
use vst3::Steinberg::Linux::{IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait};
use vst3::Steinberg::{
    FIDString, FUnknown, IBStream, IBStreamTrait, IPlugFrame, IPlugView, IPlugViewTrait, IPluginBaseTrait, IPluginFactory, IPluginFactory2Trait, IPluginFactory3,
    IPluginFactory3Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2, PClassInfoW, PFactoryInfo, TBool, TUID, ViewRect, char16, int16, int32,
    kInvalidArgument, kNoInterface, kNotImplemented, kResultFalse, kResultOk, kResultTrue, tresult, uint32,
};
use vst3::com_scrape_types::{InterfaceList, MakeHeader};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

/// factory が出すクラス 1 つ。
pub struct FakeClass {
    pub cid: TUID,
    pub category: &'static str,
    pub name: &'static str,
    pub create: Box<dyn Fn() -> ComPtr<FUnknown>>,
}

/// 1 文字を並べた class id。
pub const fn cid(c: u8) -> TUID {
    [c as c_char; 16]
}

pub struct FakeFactory {
    classes: Vec<FakeClass>,
    /// 全 class の `subCategories`。
    pub kinds: Cell<&'static str>,
    /// `setHostContext` で受けた context (呼ばれた順)。
    pub contexts: RefCell<Vec<Option<ComPtr<FUnknown>>>>,
}

impl FakeFactory {
    pub fn new(classes: Vec<FakeClass>) -> ComWrapper<Self> {
        ComWrapper::new(Self { classes, kinds: Cell::new("Fx"), contexts: RefCell::default() })
    }
}

/// factory を `IPluginFactory` として渡す (参照を 1 つ増やす)。
pub fn as_factory(f: &ComWrapper<FakeFactory>) -> ComPtr<IPluginFactory> {
    f.to_com_ptr::<IPluginFactory>().unwrap()
}

impl Class for FakeFactory {
    type Interfaces = (IPluginFactory3,);
}

fn write_str(dst: &mut [c_char], s: &str) {
    for (d, b) in dst.iter_mut().zip(s.bytes().chain([0])) {
        *d = b as c_char;
    }
}

impl IPluginFactoryTrait for FakeFactory {
    unsafe fn getFactoryInfo(&self, _info: *mut PFactoryInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn countClasses(&self) -> int32 {
        self.classes.len() as int32
    }

    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        let Some(c) = usize::try_from(index).ok().and_then(|i| self.classes.get(i)) else { return kInvalidArgument };
        let info = unsafe { &mut *info };
        info.cid = c.cid;
        info.cardinality = i32::MAX;
        write_str(&mut info.category, c.category);
        write_str(&mut info.name, c.name);
        kResultOk
    }

    unsafe fn createInstance(&self, cid: FIDString, iid: FIDString, obj: *mut *mut c_void) -> tresult {
        let want = unsafe { *cid.cast::<TUID>() };
        let Some(c) = self.classes.iter().find(|c| c.cid == want) else { return kNoInterface };
        let unknown = (c.create)();
        let raw = unknown.as_ptr();
        unsafe { ((*(*raw).vtbl).queryInterface)(raw, iid.cast(), obj) }
    }
}

impl IPluginFactory2Trait for FakeFactory {
    unsafe fn getClassInfo2(&self, index: int32, info: *mut PClassInfo2) -> tresult {
        let Some(c) = usize::try_from(index).ok().and_then(|i| self.classes.get(i)) else { return kInvalidArgument };
        let info = unsafe { &mut *info };
        info.cid = c.cid;
        write_str(&mut info.category, c.category);
        write_str(&mut info.name, c.name);
        write_str(&mut info.subCategories, self.kinds.get());
        kResultOk
    }
}

impl IPluginFactory3Trait for FakeFactory {
    unsafe fn getClassInfoUnicode(&self, _index: int32, _info: *mut PClassInfoW) -> tresult {
        kNotImplemented
    }

    unsafe fn setHostContext(&self, context: *mut FUnknown) -> tresult {
        let context = unsafe { vst3::ComRef::from_raw(context) }.map(|c| c.to_com_ptr());
        self.contexts.borrow_mut().push(context);
        kResultOk
    }
}

/// プラグインの中身。param の id は 0 から。
#[derive(Default)]
pub struct Model {
    /// 画面側 (controller) の値と、発音側 (processor) の値。
    pub ui: RefCell<Vec<f64>>,
    pub dsp: RefCell<Vec<f64>>,
    /// 開いているページ (画面側だけの設定)。0 = 最初のページで、設定には書かない。
    pub page: Cell<u8>,
    /// `process()` ごとの frame 数。
    pub blocks: RefCell<Vec<int32>>,
    /// `getTailSamples` の答え。
    pub tail: Cell<uint32>,
    /// `setupProcessing` に届いた `processMode` と、`process()` の `processMode` が食い違った回数。
    pub modes: RefCell<Vec<int32>>,
    pub mode_mismatches: Cell<usize>,
    /// `kOffline` の `setupProcessing` を断る。
    pub refuses_offline: Cell<bool>,
    /// `setProcessing` に届いた値。
    pub processing: RefCell<Vec<bool>>,
    /// `getLatencySamples` の答えと、次の `setActive(true)` でそうなる値。
    pub latency: Cell<uint32>,
    pub next_latency: Cell<uint32>,
    /// `setActive(true)` の回数。
    pub activations: Cell<usize>,
    /// `setActive(true)` のたびに `kLatencyChanged` を知らせる。
    pub nags: Cell<bool>,
    /// 次の `setActive(true)` の遅れを、発音側の param 0 の 1000 倍にする。
    pub latency_from_param: Cell<bool>,
    /// 全 param の名前と、段の数。
    pub title: Cell<&'static str>,
    pub steps: Cell<int32>,
    /// 全 param の単位。あれば、値を 0〜1000 の数字で読み書きする。
    pub units: Cell<&'static str>,
    /// 音の bus の channel 数 (入力・出力)。
    pub buses: RefCell<[Vec<int32>; 2]>,
    /// 設定を読むと、値と同じ数の 2ch の出力 bus を持つ。
    pub outputs_from_state: Cell<bool>,
    /// 2 つ目の入力 bus を動かされている。
    pub side_chain_on: Cell<bool>,
    /// 最後の `process()` が受けた、出力 bus ごとの channel 数。
    pub given_outputs: RefCell<Vec<int32>>,
    /// ホストから受けた `IComponentHandler`。
    pub handler: RefCell<Option<ComPtr<IComponentHandler>>>,
}

impl Model {
    pub fn with_params(n: usize) -> Rc<Self> {
        Rc::new(Self { ui: RefCell::new(vec![0.0; n]), dsp: RefCell::new(vec![0.0; n]), ..Self::default() })
    }

    pub fn handler(&self) -> ComPtr<IComponentHandler> {
        self.handler.borrow().clone().expect("setComponentHandler が呼ばれた")
    }

    pub fn say_latency_changed(&self) {
        unsafe { self.handler().restartComponent(RestartFlags_::kLatencyChanged as int32) };
    }
}

unsafe fn write_all(stream: *mut IBStream, bytes: &[u8]) -> tresult {
    let stream = unsafe { ComRef::from_raw(stream) }.unwrap();
    unsafe { stream.write(bytes.as_ptr().cast_mut().cast(), bytes.len() as int32, std::ptr::null_mut()) }
}

unsafe fn read_all(stream: *mut IBStream) -> Vec<u8> {
    let stream = unsafe { ComRef::from_raw(stream) }.unwrap();
    let mut bytes = vec![0u8; 4096];
    let mut got = 0;
    unsafe { stream.read(bytes.as_mut_ptr().cast(), bytes.len() as int32, &mut got) };
    bytes.truncate(got as usize);
    bytes
}

/// 設定の byte 列 = 発音側の値の並び。
unsafe fn read_values(stream: *mut IBStream, into: &RefCell<Vec<f64>>) -> tresult {
    let bytes = unsafe { read_all(stream) };
    let saved = bytes.as_chunks().0;
    let mut values = into.borrow_mut();
    // 設定の値の方が多ければ、param が増える。
    let len = values.len().max(saved.len());
    values.resize(len, 0.0);
    for (value, b) in values.iter_mut().zip(saved) {
        *value = f64::from_le_bytes(*b);
    }
    kResultOk
}

/// プラグインの物。`I` = 名乗る interface の組。
pub struct Fake<I> {
    /// `getControllerClassId` の答え (controller が別のクラスのとき)。
    controller: Option<TUID>,
    /// `createView` の答え。引数は `IConnectionPoint::connect` 済みか。
    view: Box<dyn Fn(bool) -> Option<ComPtr<IPlugView>>>,
    connected: Cell<bool>,
    model: Rc<Model>,
    interfaces: PhantomData<I>,
}

/// 処理と画面が 1 つの物になったプラグイン。
pub type FakePlugin = Fake<(IComponent, IAudioProcessor, IEditController)>;
/// 処理だけの物と、画面だけの物。
pub type FakeComponent = Fake<(IComponent, IAudioProcessor, IConnectionPoint)>;
pub type FakeController = Fake<(IEditController, IConnectionPoint)>;

impl<I> Fake<I>
where
    I: InterfaceList + MakeHeader<Self, ComWrapper<Self>> + 'static,
{
    pub fn unknown(controller: Option<TUID>, view: impl Fn(bool) -> Option<ComPtr<IPlugView>> + 'static) -> ComPtr<FUnknown> {
        Self::with_model(controller, &Rc::default(), view)
    }

    pub fn with_model(
        controller: Option<TUID>,
        model: &Rc<Model>,
        view: impl Fn(bool) -> Option<ComPtr<IPlugView>> + 'static,
    ) -> ComPtr<FUnknown> {
        let connected = Cell::new(false);
        let this = Self { controller, view: Box::new(view), connected, model: Rc::clone(model), interfaces: PhantomData };
        ComWrapper::new(this).to_com_ptr::<FUnknown>().unwrap()
    }
}

impl<I: InterfaceList + 'static> Class for Fake<I> {
    type Interfaces = I;
}

impl<I> IConnectionPointTrait for Fake<I> {
    unsafe fn connect(&self, _other: *mut IConnectionPoint) -> tresult {
        self.connected.set(true);
        kResultOk
    }

    unsafe fn disconnect(&self, _other: *mut IConnectionPoint) -> tresult {
        self.connected.set(false);
        kResultOk
    }

    unsafe fn notify(&self, _message: *mut IMessage) -> tresult {
        kResultOk
    }
}

impl<I> IPluginBaseTrait for Fake<I> {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl<I> IComponentTrait for Fake<I> {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        let Some(cid) = self.controller else { return kNotImplemented };
        unsafe { *class_id = cid };
        kResultOk
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kNotImplemented
    }

    unsafe fn getBusCount(&self, media: MediaType, dir: BusDirection) -> int32 {
        if media == MediaTypes_::kAudio as MediaType { self.model.buses.borrow()[dir as usize].len() as int32 } else { 0 }
    }

    unsafe fn getBusInfo(&self, media: MediaType, dir: BusDirection, index: int32, bus: *mut BusInfo) -> tresult {
        let buses = self.model.buses.borrow();
        let channels = usize::try_from(index).ok().and_then(|i| buses[dir as usize].get(i));
        let Some(&channels) = channels.filter(|_| media == MediaTypes_::kAudio as MediaType) else { return kInvalidArgument };
        let bus = unsafe { &mut *bus };
        // 先頭が main、残りは aux。
        (bus.mediaType, bus.direction, bus.channelCount, bus.busType) = (media, dir, channels, int32::from(index > 0));
        kResultOk
    }

    unsafe fn getRoutingInfo(&self, _in: *mut RoutingInfo, _out: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(&self, media: MediaType, dir: BusDirection, index: int32, state: TBool) -> tresult {
        if (media, dir, index) == (MediaTypes_::kAudio as MediaType, BusDirections_::kInput as BusDirection, 1) {
            self.model.side_chain_on.set(state != 0);
        }
        kResultOk
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        if state != 0 {
            if self.model.latency_from_param.get() {
                self.model.next_latency.set((self.model.dsp.borrow()[0] * 1000.0) as uint32);
            }
            self.model.latency.set(self.model.next_latency.get());
            self.model.activations.update(|n| n + 1);
            if self.model.nags.get() {
                self.model.say_latency_changed();
            }
        }
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        let read = unsafe { read_values(state, &self.model.dsp) };
        if self.model.outputs_from_state.get() {
            self.model.buses.borrow_mut()[1] = vec![2; self.model.dsp.borrow().len()];
        }
        read
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        let bytes: Vec<u8> = self.model.dsp.borrow().iter().flat_map(|v| v.to_le_bytes()).collect();
        unsafe { write_all(state, &bytes) }
    }
}

impl<I> IAudioProcessorTrait for Fake<I> {
    unsafe fn setBusArrangements(
        &self,
        _inputs: *mut SpeakerArrangement,
        _num_ins: int32,
        _outputs: *mut SpeakerArrangement,
        _num_outs: int32,
    ) -> tresult {
        kResultFalse
    }

    unsafe fn getBusArrangement(&self, _dir: BusDirection, _index: int32, _arr: *mut SpeakerArrangement) -> tresult {
        kInvalidArgument
    }

    unsafe fn canProcessSampleSize(&self, _size: int32) -> tresult {
        kResultOk
    }

    unsafe fn getLatencySamples(&self) -> uint32 {
        self.model.latency.get()
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        let mode = unsafe { (*setup).processMode };
        self.model.modes.borrow_mut().push(mode);
        if self.model.refuses_offline.get() && mode != 0 { kResultFalse } else { kResultOk }
    }

    unsafe fn setProcessing(&self, state: TBool) -> tresult {
        self.model.processing.borrow_mut().push(state != 0);
        kResultOk
    }

    /// 届いた param ごとに、最後の点を発音側の値にする。
    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let data = unsafe { &*data };
        self.model.blocks.borrow_mut().push(data.numSamples);
        *self.model.given_outputs.borrow_mut() = (0..data.numOutputs as usize).map(|i| unsafe { (*data.outputs.add(i)).numChannels }).collect();
        if self.model.modes.borrow().last() != Some(&data.processMode) {
            self.model.mode_mismatches.update(|n| n + 1);
        }
        let Some(changes) = (unsafe { ComRef::from_raw(data.inputParameterChanges) }) else { return kResultOk };
        for i in 0..unsafe { changes.getParameterCount() } {
            let queue = unsafe { ComRef::from_raw(changes.getParameterData(i)) }.unwrap();
            let (mut at, mut value) = (0, 0.0);
            unsafe { queue.getPoint(queue.getPointCount() - 1, &mut at, &mut value) };
            self.model.dsp.borrow_mut()[unsafe { queue.getParameterId() } as usize] = value;
        }
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> uint32 {
        self.model.tail.get()
    }
}

impl<I> IEditControllerTrait for Fake<I> {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        self.model.page.set(0);
        unsafe { read_values(state, &self.model.ui) }
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        self.model.page.set(unsafe { read_all(state) }.first().copied().unwrap_or(0));
        kResultOk
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        match self.model.page.get() {
            0 => kResultOk,
            page => unsafe { write_all(state, &[page]) },
        }
    }

    unsafe fn getParameterCount(&self) -> int32 {
        self.model.ui.borrow().len() as int32
    }

    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        let info = unsafe { &mut *info };
        info.id = index as ParamID;
        info.stepCount = self.model.steps.get();
        for (to, from) in info.title.iter_mut().zip(self.model.title.get().encode_utf16().chain([0])) {
            *to = from;
        }
        for (to, from) in info.units.iter_mut().zip(self.model.units.get().encode_utf16().chain([0])) {
            *to = from;
        }
        kResultOk
    }

    unsafe fn getParamStringByValue(&self, _id: ParamID, value: ParamValue, string: *mut String128) -> tresult {
        if self.model.units.get().is_empty() {
            return kNotImplemented;
        }
        for (to, from) in unsafe { &mut *string }.iter_mut().zip(format!("{:.0}", value * 1000.0).encode_utf16().chain([0])) {
            *to = from;
        }
        kResultOk
    }

    unsafe fn getParamValueByString(&self, _id: ParamID, string: *mut TChar, value: *mut ParamValue) -> tresult {
        let text = unsafe { std::slice::from_raw_parts(string, (0..).position(|i| *string.add(i) == 0).unwrap()) };
        let Ok(number) = String::from_utf16_lossy(text).parse::<f64>() else { return kInvalidArgument };
        unsafe { *value = number / 1000.0 };
        kResultOk
    }

    unsafe fn normalizedParamToPlain(&self, _id: ParamID, value: ParamValue) -> ParamValue {
        value
    }

    unsafe fn plainParamToNormalized(&self, _id: ParamID, value: ParamValue) -> ParamValue {
        value
    }

    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        self.model.ui.borrow()[id as usize]
    }

    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        self.model.ui.borrow_mut()[id as usize] = value;
        kResultOk
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        *self.model.handler.borrow_mut() = unsafe { ComRef::from_raw(handler) }.map(|h| h.to_com_ptr());
        kResultOk
    }

    unsafe fn createView(&self, _name: FIDString) -> *mut IPlugView {
        (self.view)(self.connected.get()).map_or(std::ptr::null_mut(), ComPtr::into_raw)
    }
}

/// [`FakeView`] の中身。
pub trait Editor {
    /// 開いている間 [`Self::tick`] を呼ぶ間隔 (ミリ秒)。0 = 呼ばない。
    const TICK_MS: u64 = 0;

    fn attached(&self, _parent: *mut c_void, _run_loop: &ComPtr<IRunLoop>) {}

    /// `frame` = まだ設定されている frame の run loop。
    fn removed(&self, _frame: Option<&ComPtr<IRunLoop>>) {}

    /// view 自身が `IEventHandler` になって見る fd (JUCE 6.0 の作り)。
    fn fd(&self) -> Option<i32> {
        None
    }

    fn on_fd(&self) {}

    fn size(&self) -> (i32, i32) {
        (320, 240)
    }

    fn on_size(&self, _size: (i32, i32)) {}

    fn tick(&self, _frame: &ComPtr<IPlugFrame>) {}
}

/// `E` の `IPlugView`。plugin-main だけが触る (`IRunLoop` のコールバックも同じスレッド)。
pub struct FakeView<E> {
    editor: E,
    frame: RefCell<Option<ComPtr<IPlugFrame>>>,
    /// `attached` で frame から取った run loop (`removed` のときには、frame はもう外れている)。
    run_loop: RefCell<Option<ComPtr<IRunLoop>>>,
    /// 自分 (`registerTimer` に渡す)。
    timer: Cell<*mut ITimerHandler>,
    event: Cell<*mut IEventHandler>,
}

impl<E: Editor + 'static> FakeView<E> {
    pub fn create(editor: E) -> ComPtr<IPlugView> {
        let this = Self { editor, frame: RefCell::default(), run_loop: RefCell::default(), timer: Cell::new(std::ptr::null_mut()), event: Cell::new(std::ptr::null_mut()) };
        let this = ComWrapper::new(this);
        this.event.set(this.as_com_ref::<IEventHandler>().unwrap().as_ptr());
        this.timer.set(this.as_com_ref::<ITimerHandler>().unwrap().as_ptr());
        this.to_com_ptr::<IPlugView>().unwrap()
    }

    fn frame_run_loop(&self) -> Option<ComPtr<IRunLoop>> {
        self.frame.borrow().as_ref().and_then(ComPtr::cast::<IRunLoop>)
    }
}

impl<E: Editor + 'static> Class for FakeView<E> {
    type Interfaces = (IPlugView, ITimerHandler, IEventHandler);
}

impl<E: Editor + 'static> IEventHandlerTrait for FakeView<E> {
    unsafe fn onFDIsSet(&self, _fd: int32) {
        self.editor.on_fd();
    }
}

impl<E: Editor + 'static> ITimerHandlerTrait for FakeView<E> {
    unsafe fn onTimer(&self) {
        let frame = self.frame.borrow().clone();
        if let Some(frame) = frame {
            self.editor.tick(&frame);
        }
    }
}

impl<E: Editor + 'static> IPlugViewTrait for FakeView<E> {
    unsafe fn isPlatformTypeSupported(&self, _type: FIDString) -> tresult {
        kResultTrue
    }

    unsafe fn attached(&self, parent: *mut c_void, _type: FIDString) -> tresult {
        let run_loop = self.frame_run_loop().expect("IPlugFrame から IRunLoop を取れる");
        self.editor.attached(parent, &run_loop);
        if let Some(fd) = self.editor.fd() {
            unsafe { run_loop.registerEventHandler(self.event.get(), fd) };
        }
        if E::TICK_MS > 0 {
            unsafe { run_loop.registerTimer(self.timer.get(), E::TICK_MS) };
        }
        *self.run_loop.borrow_mut() = Some(run_loop);
        kResultTrue
    }

    unsafe fn removed(&self) -> tresult {
        let run_loop = self.run_loop.take();
        if let Some(l) = run_loop.filter(|_| E::TICK_MS > 0) {
            unsafe { l.unregisterTimer(self.timer.get()) };
        }
        let frame = self.frame_run_loop();
        if let Some(l) = frame.as_ref().filter(|_| self.editor.fd().is_some()) {
            unsafe { l.unregisterEventHandler(self.event.get()) };
        }
        self.editor.removed(frame.as_ref());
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
        let (right, bottom) = self.editor.size();
        unsafe { *size = ViewRect { left: 0, top: 0, right, bottom } };
        kResultTrue
    }

    unsafe fn onSize(&self, new_size: *mut ViewRect) -> tresult {
        let r = unsafe { *new_size };
        self.editor.on_size((r.right - r.left, r.bottom - r.top));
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
