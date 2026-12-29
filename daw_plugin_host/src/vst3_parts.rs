//! VST3 の class 1 つを、component と controller の組にして開き、畳む手順。読み込み (`crate::vst3_plugin`) と走査
//! (`--probe-vst3`) が同じものを使う — 別々に書くと、走査だけが違う答えを出す。
//!
//! 順番は SDK の `PlugProvider` (`public.sdk/source/vst/hosting/plugprovider.cpp`) と同じ: component を作って `initialize` →
//! controller を取って `initialize` → `setComponentHandler` → `IConnectionPoint` をつなぐ → component の state を渡す。
//! 畳むときは、外してから `terminate`。

use std::ffi::c_void;
use std::sync::Arc;

use anyhow::{Context, Result};
use vst3::Steinberg::Vst::{
    IComponent, IComponentHandler, IComponentTrait, IConnectionPoint, IConnectionPointTrait, IEditController, IEditControllerTrait,
};
use vst3::Steinberg::{
    FUnknown, IBStream, IPluginBaseTrait, IPluginFactory, IPluginFactory2, IPluginFactory2Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2,
    TUID, kNotImplemented, kResultOk,
};
use vst3::{ComPtr, ComWrapper, Interface};

use crate::process_watch::{Gate, ProcessWatch};
use crate::run_loop::{Owner, Registrations};
use crate::vst3_host::Vst3HostApp;
use crate::vst3_scan::{c_array_to_string, tuid_to_hex};
use crate::vst3_stream::{Vst3ReadStream, component_state};

/// `target_id` の Audio Module Class。`target_id` が 32 桁の 16 進 (class id) でなければ、最初の 1 つ。
pub fn select_audio_class(factory: &ComPtr<IPluginFactory>, target_id: &str) -> Result<PClassInfo> {
    let is_cid = target_id.len() == 32 && target_id.chars().all(|c| c.is_ascii_hexdigit());
    let count = unsafe { factory.countClasses() };
    tracing::info!(count, "VST3 classes in factory");
    let mut selected = None;
    for i in 0..count {
        let mut info = std::mem::MaybeUninit::<PClassInfo>::zeroed();
        if unsafe { factory.getClassInfo(i, info.as_mut_ptr()) } != kResultOk {
            continue;
        }
        let info = unsafe { info.assume_init() };
        let category = c_array_to_string(&info.category);
        let cid = tuid_to_hex(&info.cid);
        tracing::info!(index = i, name = %c_array_to_string(&info.name), %category, %cid, "VST3 class");
        if selected.is_none() && category == "Audio Module Class" && (!is_cid || cid.eq_ignore_ascii_case(target_id)) {
            selected = Some(info);
        }
    }
    selected.with_context(|| format!("no matching Audio Module Class (target_id = '{target_id}')"))
}

/// 実時間でしか動かないと名乗る class か (`ivstaudioprocessor.h` の `PlugType::kOnlyRealTime`)。
pub fn is_realtime_only(factory: &ComPtr<IPluginFactory>, class_cid: &TUID) -> bool {
    let Some(factory) = factory.cast::<IPluginFactory2>() else { return false };
    (0..unsafe { factory.countClasses() }).any(|i| {
        let mut info = std::mem::MaybeUninit::<PClassInfo2>::zeroed();
        if unsafe { factory.getClassInfo2(i, info.as_mut_ptr()) } != kResultOk {
            return false;
        }
        let info = unsafe { info.assume_init() };
        info.cid == *class_cid && c_array_to_string(&info.subCategories).split('|').any(|kind| kind == "OnlyRT")
    })
}

/// 開いた component と controller。落とすと、つないだ口を外して `terminate` する (ほかの参照が残っていてもよい)。
pub struct Vst3Parts {
    /// `host_app` から取った run loop への登録。どの ComPtr より先に落とす。
    _run_loop: Registrations,
    component: ComPtr<IComponent>,
    controller: Option<Controller>,
    host_app: ComWrapper<Vst3HostApp>,
    /// `initialize` に渡した context。参照を持たずに覚えるプラグインのため、畳むまで残す。
    context: ComPtr<FUnknown>,
    watch: Arc<ProcessWatch>,
}

struct Controller {
    ptr: ComPtr<IEditController>,
    /// component と別の物。自分で `initialize` したので、`terminate` も要る。
    separate: bool,
    /// つないだ口 (component の側、controller の側)。
    connection: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
}

impl Vst3Parts {
    /// component を作って `initialize` する。
    pub fn open(factory: &ComPtr<IPluginFactory>, class_cid: &TUID) -> Result<Self> {
        let component = create_instance::<IComponent>(factory, class_cid).context("factory.createInstance for IComponent failed")?;
        let watch = Arc::<ProcessWatch>::default();
        let host_app = ComWrapper::new(Vst3HostApp::new(Gate::of(&watch)));
        let context = Vst3HostApp::context(&host_app).context("host_app has no FUnknown")?;
        let run_loop = Registrations::of(host_app.run_loop_owner());
        let res = unsafe { component.initialize(context.as_ptr()) };
        if res != kResultOk {
            // 登録 → component の順に落ちるよう、組み立てる前に外す。
            drop(run_loop);
            anyhow::bail!("IComponent::initialize returned {res:#x}");
        }
        Ok(Self { _run_loop: run_loop, component, controller: None, host_app, context, watch })
    }

    /// controller を取り、component とつなぐ。別のクラスなら作って `initialize` する。
    pub fn open_controller(
        &mut self,
        factory: &ComPtr<IPluginFactory>,
        handler: &ComPtr<IComponentHandler>,
    ) -> Result<ComPtr<IEditController>> {
        let (ptr, separate) = match self.component.cast::<IEditController>() {
            Some(controller) => (controller, false),
            None => (self.create_controller(factory)?, true),
        };
        let res = unsafe { ptr.setComponentHandler(handler.as_ptr()) };
        if res != kResultOk {
            tracing::warn!(res = format!("{res:#x}"), "setComponentHandler non-OK (continuing)");
        }
        let connection = if separate { connect(&self.component, &ptr) } else { None };
        self.controller = Some(Controller { ptr: ptr.clone(), separate, connection });
        if separate {
            match component_state(&self.component) {
                Ok(Some(state)) => set_controller_state(&ptr, &state),
                Ok(None) => {}
                Err(e) => tracing::debug!(error = %e, "no component state yet; skipping setComponentState"),
            }
        }
        Ok(ptr)
    }

    fn create_controller(&self, factory: &ComPtr<IPluginFactory>) -> Result<ComPtr<IEditController>> {
        let mut cid: TUID = [0; 16];
        let res = unsafe { self.component.getControllerClassId(&mut cid) };
        anyhow::ensure!(res == kResultOk, "component has no IEditController and getControllerClassId -> {res:#x}");
        let controller = create_instance::<IEditController>(factory, &cid).context("failed to create IEditController")?;
        let res = unsafe { controller.initialize(self.context.as_ptr()) };
        if res != kResultOk {
            // `initialize` の中で登録した分を、controller が消える前に外す。
            crate::run_loop::purge(self.run_loop_owner());
            anyhow::bail!("IEditController::initialize -> {res:#x}");
        }
        Ok(controller)
    }

    pub fn component(&self) -> &ComPtr<IComponent> {
        &self.component
    }

    /// controller が component と別の物か。
    pub fn is_separate(&self) -> bool {
        self.controller.as_ref().is_some_and(|c| c.separate)
    }

    /// この instance の `process()` の出入り。
    pub fn watch(&self) -> &Arc<ProcessWatch> {
        &self.watch
    }

    /// `initialize` の context から取った run loop への登録の持ち主。
    pub fn run_loop_owner(&self) -> Owner {
        self.host_app.run_loop_owner()
    }
}

impl Drop for Vst3Parts {
    fn drop(&mut self) {
        if let Some(controller) = self.controller.take() {
            if let Some((component, other)) = controller.connection {
                unsafe {
                    let _ = component.disconnect(other.as_ptr());
                    let _ = other.disconnect(component.as_ptr());
                }
            }
            if controller.separate {
                let _ = unsafe { controller.ptr.terminate() };
            }
        }
        let _ = unsafe { self.component.terminate() };
    }
}

/// 両方の `IConnectionPoint` をつなぐ (best-effort)。
fn connect(
    component: &ComPtr<IComponent>,
    controller: &ComPtr<IEditController>,
) -> Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)> {
    let (Some(component), Some(controller)) = (component.cast::<IConnectionPoint>(), controller.cast::<IConnectionPoint>()) else {
        tracing::debug!("no IConnectionPoint on both sides; skipping connect");
        return None;
    };
    let to_controller = unsafe { component.connect(controller.as_ptr()) };
    let to_component = unsafe { controller.connect(component.as_ptr()) };
    if to_controller != kResultOk || to_component != kResultOk {
        tracing::warn!(
            comp_to_ctrl = format!("{to_controller:#x}"),
            ctrl_to_comp = format!("{to_component:#x}"),
            "IConnectionPoint::connect non-OK (continuing)"
        );
    }
    Some((component, controller))
}

/// component の state (`IComponent::getState` の byte 列) を controller へ渡す (best-effort)。
pub fn set_controller_state(controller: &ComPtr<IEditController>, bytes: &[u8]) {
    let Some(stream) = ComWrapper::new(Vst3ReadStream::new(bytes)).to_com_ptr::<IBStream>() else {
        tracing::warn!("Vst3ReadStream has no IBStream; cannot transfer component state");
        return;
    };
    let res = unsafe { controller.setComponentState(stream.as_ptr()) };
    if res != kResultOk && res != kNotImplemented {
        tracing::warn!(res = format!("{res:#x}"), "IEditController::setComponentState non-OK (continuing)");
    }
}

fn create_instance<I: Interface>(factory: &ComPtr<IPluginFactory>, cid: &TUID) -> Option<ComPtr<I>> {
    let mut obj: *mut c_void = std::ptr::null_mut();
    let iid = I::IID;
    let res = unsafe { factory.createInstance(cid.as_ptr().cast(), iid.as_ptr().cast(), &mut obj) };
    if res != kResultOk || obj.is_null() {
        return None;
    }
    unsafe { ComPtr::<I>::from_raw(obj.cast::<I>()) }
}
