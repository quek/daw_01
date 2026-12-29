//! 検査のための小さな VST3 の部品 (音は出さない)。`examples` の cdylib (`editor_vst3.rs`) と、daw_plugin_host の
//! 単体テストの両方が読む。

use std::cell::Cell;
use std::ffi::{c_char, c_void};
use std::marker::PhantomData;
use std::sync::Mutex;

use vst3::Steinberg::Vst::{
    BusDirection, BusInfo, IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentHandler, IComponentTrait, IConnectionPoint,
    IConnectionPointTrait, IEditController, IEditControllerTrait, IMessage, IoMode, MediaType, ParamID, ParamValue, ParameterInfo, ProcessData, ProcessSetup, RoutingInfo,
    SpeakerArrangement, String128, TChar,
};
use vst3::Steinberg::{
    FIDString, FUnknown, IBStream, IPlugView, IPluginBaseTrait, IPluginFactory, IPluginFactory2Trait, IPluginFactory3,
    IPluginFactory3Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2, PClassInfoW, PFactoryInfo, TBool, TUID, int32,
    kInvalidArgument, kNoInterface, kNotImplemented, kResultFalse, kResultOk, tresult, uint32,
};
use vst3::com_scrape_types::{InterfaceList, MakeHeader};
use vst3::{Class, ComPtr, ComWrapper};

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
    /// `setHostContext` で受けた context (呼ばれた順)。
    pub contexts: Mutex<Vec<Option<ComPtr<FUnknown>>>>,
}

impl FakeFactory {
    pub fn new(classes: Vec<FakeClass>) -> ComWrapper<Self> {
        ComWrapper::new(Self { classes, contexts: Mutex::default() })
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
    unsafe fn getClassInfo2(&self, _index: int32, _info: *mut PClassInfo2) -> tresult {
        kNotImplemented
    }
}

impl IPluginFactory3Trait for FakeFactory {
    unsafe fn getClassInfoUnicode(&self, _index: int32, _info: *mut PClassInfoW) -> tresult {
        kNotImplemented
    }

    unsafe fn setHostContext(&self, context: *mut FUnknown) -> tresult {
        let context = unsafe { vst3::ComRef::from_raw(context) }.map(|c| c.to_com_ptr());
        self.contexts.lock().unwrap().push(context);
        kResultOk
    }
}

/// プラグインの物。`I` = 名乗る interface の組。
pub struct Fake<I> {
    /// `getControllerClassId` の答え (controller が別のクラスのとき)。
    pub controller: Option<TUID>,
    /// `createView` の答え。引数は `IConnectionPoint::connect` 済みか。
    pub view: Box<dyn Fn(bool) -> Option<ComPtr<IPlugView>>>,
    connected: Cell<bool>,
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
        let this = Self { controller, view: Box::new(view), connected: Cell::new(false), interfaces: PhantomData };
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

    unsafe fn getBusCount(&self, _type: MediaType, _dir: BusDirection) -> int32 {
        0
    }

    unsafe fn getBusInfo(&self, _type: MediaType, _dir: BusDirection, _index: int32, _bus: *mut BusInfo) -> tresult {
        kInvalidArgument
    }

    unsafe fn getRoutingInfo(&self, _in: *mut RoutingInfo, _out: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(&self, _type: MediaType, _dir: BusDirection, _index: int32, _state: TBool) -> tresult {
        kInvalidArgument
    }

    unsafe fn setActive(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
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
        0
    }

    unsafe fn setupProcessing(&self, _setup: *mut ProcessSetup) -> tresult {
        kResultOk
    }

    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn process(&self, _data: *mut ProcessData) -> tresult {
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> uint32 {
        0
    }
}

impl<I> IEditControllerTrait for Fake<I> {
    unsafe fn setComponentState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getParameterCount(&self) -> int32 {
        0
    }

    unsafe fn getParameterInfo(&self, _index: int32, _info: *mut ParameterInfo) -> tresult {
        kInvalidArgument
    }

    unsafe fn getParamStringByValue(&self, _id: ParamID, _value: ParamValue, _string: *mut String128) -> tresult {
        kNotImplemented
    }

    unsafe fn getParamValueByString(&self, _id: ParamID, _string: *mut TChar, _value: *mut ParamValue) -> tresult {
        kNotImplemented
    }

    unsafe fn normalizedParamToPlain(&self, _id: ParamID, value: ParamValue) -> ParamValue {
        value
    }

    unsafe fn plainParamToNormalized(&self, _id: ParamID, value: ParamValue) -> ParamValue {
        value
    }

    unsafe fn getParamNormalized(&self, _id: ParamID) -> ParamValue {
        0.0
    }

    unsafe fn setParamNormalized(&self, _id: ParamID, _value: ParamValue) -> tresult {
        kResultOk
    }

    unsafe fn setComponentHandler(&self, _handler: *mut IComponentHandler) -> tresult {
        kResultOk
    }

    unsafe fn createView(&self, _name: FIDString) -> *mut IPlugView {
        (self.view)(self.connected.get()).map_or(std::ptr::null_mut(), ComPtr::into_raw)
    }
}
