//! 小さな VST3 (`tests/fixtures/fake_vst3.rs`) を DSO 無しで読み込ませて、ホストの側の手順を確かめる。

#[path = "../tests/fixtures/fake_vst3.rs"]
#[allow(dead_code)]
pub(crate) mod fake_vst3;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::plugin_format::PluginFormat;
use common::protocol::{DeviceAddr, PluginCommand, PluginEvent, ProjectKey, SlotState, TailLength};
use fake_vst3::{Editor, FakeClass, FakeComponent, FakeController, FakeFactory, FakePlugin, FakeView, Model, as_factory, cid};
use vst3::Steinberg::Linux::{IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait};
use vst3::Steinberg::Vst::{IComponentHandlerTrait, IHostApplication, RestartFlags_};
use vst3::Steinberg::{FUnknown, kResultTrue};
use vst3::{Class, ComPtr, ComWrapper};

use crate::module_cache::Vst3Module;
use crate::plugin_instance::{HostCallbacks, LoadedPlugin, ParamEventKind, TimedParamEvent, TransportContext};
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

impl Editor for Rc<SharedLoop> {
    fn attached(&self, _parent: *mut c_void, run_loop: &ComPtr<IRunLoop>) {
        if !self.registered.replace(true) {
            let handler = ComWrapper::new(self.timer.clone()).to_com_ptr::<ITimerHandler>().unwrap();
            assert_eq!(unsafe { run_loop.registerTimer(handler.as_ptr(), 10) }, kResultTrue);
        }
    }
}

fn class(id: u8, category: &'static str, create: impl Fn() -> ComPtr<FUnknown> + 'static) -> FakeClass {
    FakeClass { cid: cid(id), category, name: "Fake", create: Box::new(create) }
}

fn plugin_class(shared: &Rc<SharedLoop>) -> FakeClass {
    let shared = Rc::clone(shared);
    let create = move || {
        let shared = Rc::clone(&shared);
        FakePlugin::unknown(None, move |_| Some(FakeView::create(Rc::clone(&shared))))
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

/// `process()` から戻らない instance しか居ない間は、DSO の登録に配らない。戻るか、別の instance が載れば、また配る。手放した
/// instance は、いつ戻っても数えない。
#[test]
fn a_module_whose_instances_are_all_stuck_gets_no_events() {
    let _entered = crate::run_loop::enter();
    let shared = Rc::new(SharedLoop::default());
    let module = Vst3Module::from_factory(as_factory(&FakeFactory::new(vec![plugin_class(&shared)])));
    let (mut a, b) = (load(&module), load(&module));
    open_editor(&mut a);
    let half = a.audio_half();
    half.watch().enter();
    std::thread::sleep(Duration::from_millis(60));
    assert!(shared.timer.fires(), "もう 1 つが動いている");
    drop(b);
    assert!(!shared.timer.fires());
    assert!(crate::run_loop::next_deadline().is_some(), "戻ってきたかを見に起きる");
    half.watch().leave();
    assert!(shared.timer.fires(), "戻ってきた");

    half.watch().enter();
    half.watch().abandon();
    a.abandon();
    half.watch().leave();
    assert!(!shared.timer.fires());
    assert_eq!(crate::run_loop::next_deadline(), None, "もう見に行かない");
    let c = load(&module);
    assert!(shared.timer.fires(), "載せ直した instance のために配る");
    drop(c);
    std::mem::forget(a);
}

/// 1 byte 書いてある pipe の読む側。誰も読まない限り、読めるまま。
struct ReadyPipe([i32; 2]);

impl ReadyPipe {
    fn new() -> Self {
        let mut fds = [0; 2];
        unsafe {
            assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
            assert_eq!(libc::write(fds[1], [0u8].as_ptr().cast(), 1), 1);
        }
        Self(fds)
    }
}

impl Drop for ReadyPipe {
    fn drop(&mut self) {
        for fd in self.0 {
            unsafe { libc::close(fd) };
        }
    }
}

/// run loop を何周か回し、poll がすぐ返った回数を返す。
fn turn_run_loop() -> usize {
    (0..3)
        .filter(|_| {
            let mut fds = Vec::new();
            crate::run_loop::append_pollfds(&mut fds);
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 0) } > 0;
            crate::run_loop::dispatch(&fds, Instant::now());
            ready
        })
        .count()
}

/// JUCE 6.0 の作り: view 自身が handler で、`removed()` のときに frame から引いて外す。frame が無ければ何も読まない。
struct ViewHandler {
    pipe: Rc<ReadyPipe>,
    called: Rc<Cell<u32>>,
}

impl Editor for ViewHandler {
    fn fd(&self) -> Option<i32> {
        Some(self.pipe.0[0])
    }

    fn on_fd(&self) {
        self.called.set(self.called.get() + 1);
    }
}

#[derive(Default)]
struct FdCounter(Rc<Cell<u32>>);

impl Class for FdCounter {
    type Interfaces = (IEventHandler,);
}

impl IEventHandlerTrait for FdCounter {
    unsafe fn onFDIsSet(&self, _fd: i32) {
        self.0.set(self.0.get() + 1);
    }
}

/// JUCE 6.1 の作り: 同じ DSO の view が 1 つの handler を分け合い、どの view の frame にも載せる。外すのは `removed()` のときの
/// frame からだけ。本物は、最後の view と一緒に (ホストの参照に関係なく) handler を消す。
struct SharedHandler {
    pipe: Rc<ReadyPipe>,
    handler: ComPtr<IEventHandler>,
}

impl Editor for SharedHandler {
    fn attached(&self, _parent: *mut c_void, run_loop: &ComPtr<IRunLoop>) {
        assert_eq!(unsafe { run_loop.registerEventHandler(self.handler.as_ptr(), self.pipe.0[0]) }, kResultTrue);
    }

    fn removed(&self, frame: Option<&ComPtr<IRunLoop>>) {
        if let Some(run_loop) = frame {
            unsafe { run_loop.unregisterEventHandler(self.handler.as_ptr()) };
        }
    }
}

/// `removed()` のときに frame から run loop を引いて登録を外すプラグインでも、2 枚の片方を閉じると残りは動き続け、最後の
/// 1 枚を閉じると登録が残らない (残ると、消えた handler を呼ぶか、誰も読まない fd で run loop が空回りする)。
#[test]
fn closing_the_last_editor_leaves_no_registration() {
    let _entered = crate::run_loop::enter();
    let pipe = Rc::new(ReadyPipe::new());
    let called = Rc::new(Cell::new(0));
    let view_handler = {
        let (pipe, called) = (Rc::clone(&pipe), Rc::clone(&called));
        move |_: bool| Some(FakeView::create(ViewHandler { pipe: Rc::clone(&pipe), called: Rc::clone(&called) }))
    };
    let shared_handler = {
        let handler = ComWrapper::new(FdCounter(Rc::clone(&called))).to_com_ptr::<IEventHandler>().unwrap();
        let pipe = Rc::clone(&pipe);
        move |_: bool| Some(FakeView::create(SharedHandler { pipe: Rc::clone(&pipe), handler: handler.clone() }))
    };
    for create in [
        class(b'P', "Audio Module Class", move || FakePlugin::unknown(None, view_handler.clone())),
        class(b'P', "Audio Module Class", move || FakePlugin::unknown(None, shared_handler.clone())),
    ] {
        let module = Vst3Module::from_factory(as_factory(&FakeFactory::new(vec![create])));
        let (mut a, mut b) = (load(&module), load(&module));
        // どちらを先に閉じても、開き直しても同じ。
        for first in [true, false] {
            open_editor(&mut a);
            open_editor(&mut b);
            let (x, y) = if first { (&mut a, &mut b) } else { (&mut b, &mut a) };
            x.gui_destroy();
            called.set(0);
            turn_run_loop();
            assert!(called.get() >= 3, "残した 1 枚へ届く: {}", called.get());
            y.gui_destroy();
            assert_eq!(module.registrations(), 0);
            called.set(0);
            assert_eq!((turn_run_loop(), called.get()), (0, 0), "閉じた後に空回りしない");
        }
    }
}

/// 最後のエディタが外し忘れた登録は、閉じるときに外れる。`setHostContext` の run loop への登録は残る。
#[test]
fn closing_the_last_editor_keeps_the_registrations_of_the_factory_context() {
    let _entered = crate::run_loop::enter();
    let shared = Rc::new(SharedLoop::default());
    let factory = FakeFactory::new(vec![plugin_class(&shared)]);
    let module = Vst3Module::from_factory(as_factory(&factory));
    let run_loop = factory.contexts.borrow()[0].as_ref().unwrap().cast::<IRunLoop>().unwrap();
    let background = Timer::default();
    let handler = ComWrapper::new(background.clone()).to_com_ptr::<ITimerHandler>().unwrap();
    unsafe { run_loop.registerTimer(handler.as_ptr(), 10) };
    let mut plugin = load(&module);
    open_editor(&mut plugin);
    assert_eq!(module.registrations(), 2);
    plugin.gui_destroy();
    assert_eq!(module.registrations(), 1);
    assert!(background.fires());
    assert!(!shared.timer.fires());
}

/// class を作る前に `setHostContext` で受けた context の run loop が、エディタを開かなくても回る。DSO を畳むと止まる。
#[test]
fn the_factory_gets_a_host_context_whose_run_loop_works_without_an_editor() {
    let _entered = crate::run_loop::enter();
    let factory = FakeFactory::new(Vec::new());
    let module = Vst3Module::from_factory(as_factory(&factory));
    let contexts = factory.contexts.borrow().clone();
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
    let contexts = factory.contexts.borrow().clone();
    let [Some(context)] = &contexts[..] else { panic!("setHostContext は 1 回: {}", contexts.len()) };
    assert!(context.cast::<IHostApplication>().is_some());
    assert!(context.cast::<IRunLoop>().is_none());
}

/// 走査は、controller が別のクラスで、component とつなぐまで `createView` が null を返すプラグイン (JUCE) の
/// エディタも見つける。port は、controller を作って落ちるプラグインでも残るよう、その前に知らせる。
#[test]
fn a_scan_finds_the_editor_of_a_separate_controller() {
    let view = |connected: bool| connected.then(|| FakeView::create(Rc::<SharedLoop>::default()));
    let reported = Rc::new(RefCell::new(Vec::new()));
    let before_controller = Rc::clone(&reported);
    let factory = FakeFactory::new(vec![
        class(b'P', "Audio Module Class", || FakeComponent::unknown(Some(cid(b'C')), |_| None)),
        class(b'C', "Component Controller Class", move || {
            assert_eq!(before_controller.borrow().len(), 1);
            FakeController::unknown(None, view)
        }),
    ]);
    probe_factory(&as_factory(&factory), "", |probe| reported.borrow_mut().push(probe)).unwrap();
    let reported = reported.borrow();
    assert!(reported.len() == 2 && reported[1].has_embedded_gui);
    assert_eq!(reported[0].ports, reported[1].ports);
}

/// 画面側と発音側が別の物で、値を別々に持つプラグイン。
pub(crate) fn split_module(model: &Rc<Model>) -> std::sync::Arc<Vst3Module> {
    let (dsp, ui) = (Rc::clone(model), Rc::clone(model));
    let factory = FakeFactory::new(vec![
        class(b'P', "Audio Module Class", move || FakeComponent::with_model(Some(cid(b'C')), &dsp, |_| None)),
        class(b'C', "Component Controller Class", move || FakeController::with_model(None, &ui, |_| None)),
    ]);
    Vst3Module::from_factory(as_factory(&factory))
}

fn split_plugin(model: &Rc<Model>) -> Vst3Plugin {
    let mut plugin = load(&split_module(model));
    plugin.activate(48_000.0, 1, 512).unwrap();
    plugin.start_processing().unwrap();
    plugin
}

pub(crate) fn stopped() -> TransportContext {
    TransportContext {
        bpm: 120.0,
        sample_rate: 48_000,
        song_pos_beats: 0.0,
        song_pos_samples: 0,
        tsig_num: 4,
        tsig_denom: 4,
        is_playing: false,
        is_looping: false,
        loop_start_beats: 0.0,
        loop_end_beats: 0.0,
        row: common::process_data::RowTransport::default(),
        pin_to_song: false,
    }
}

fn process(plugin: &Vst3Plugin, frames: u32) {
    let half = plugin.audio_half();
    // SAFETY: registry に出していない = 排他。
    unsafe { half.get() }.process(frames, &[], &[], &[], &[], &stopped()).unwrap();
}

/// 窓で `id` を `value` に動かす。
pub(crate) fn turn(model: &Model, id: u32, value: f64) {
    model.ui.borrow_mut()[id as usize] = value;
    unsafe { model.handler().performEdit(id, value) };
}

/// 1 回の `process()` に載らない数の param を一度に動かしても、続く短いブロックで全部届く。
#[test]
fn editing_many_parameters_at_once_reaches_the_processor() {
    let model = Model::with_params(150);
    let plugin = split_plugin(&model);
    (0..150).for_each(|id| turn(&model, id, 0.5));
    for frames in [1, 1, 512] {
        process(&plugin, frames);
    }
    assert_eq!(*model.dsp.borrow(), *model.ui.borrow());
}

/// 発音側へまだ渡していない編集は、その後のプリセットの切り替え・設定の読み込みを戻さない。
#[test]
fn a_preset_change_is_not_undone_by_an_edit_made_before_it() {
    let model = Model::with_params(2);
    let mut plugin = split_plugin(&model);
    turn(&model, 0, 0.9);
    model.ui.borrow_mut().fill(0.3);
    model.dsp.borrow_mut().fill(0.3);
    unsafe { model.handler().restartComponent(RestartFlags_::kParamValuesChanged) };
    process(&plugin, 64);
    assert_eq!(*model.dsp.borrow(), [0.3, 0.3]);

    let saved = plugin.state_save().unwrap().unwrap();
    turn(&model, 0, 0.9);
    plugin.state_load(&saved).unwrap();
    process(&plugin, 64);
    assert_eq!(*model.dsp.borrow(), [0.3, 0.3]);
}

/// 読み込みの後と、値がまとめて変わったと知らされた後に、全 param の今の値を 1 度だけ送る。変調の中心と、変調を外した後の
/// 値も新しい値になる。
#[test]
fn values_changed_by_the_plugin_reach_the_daw_and_the_modulation() {
    let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let device = DeviceAddr::new(ProjectKey(1), 7_851);
    let model = Model::with_params(1);
    let (mut host, mut events, mut notes) = crate::tests::test_host_with_notify();
    let module = split_module(&model);
    host.modules.seed(path, Some(&module), None);
    host.handle_command(PluginCommand::SetSlotPlugin {
        device,
        format: PluginFormat::Vst3,
        path: path.to_path_buf(),
        plugin_id: String::new(),
        initial_state: Some(0.5f64.to_le_bytes().to_vec()),
        controller_state: None,
        param_keys: vec![],
        preset: None,
        wired_inputs: 0,
        generation: 1,
    });
    let mut sent = || -> Vec<_> {
        let told = std::iter::from_fn(|| events.try_recv().ok());
        told.filter_map(|e| if let PluginEvent::PluginParamValues { values, .. } = e { Some(values) } else { None }).collect()
    };
    assert_eq!(sent(), [[(0, 0.5)]]);

    let wobble = [TimedParamEvent::global(0, 0, 0.125, ParamEventKind::Mod)];
    let block = |host: &crate::PluginHost, params: &[TimedParamEvent]| {
        let half = host.instances[&device].plugin.audio_half();
        // SAFETY: worker は居ない。
        unsafe { half.get() }.process(64, &[], params, &[], &[], &stopped()).unwrap();
        model.dsp.borrow()[0]
    };
    assert_eq!(block(&host, &wobble), 0.625);
    model.ui.borrow_mut()[0] = 0.75;
    for _ in 0..3 {
        unsafe { model.handler().restartComponent(RestartFlags_::kParamValuesChanged) };
    }
    std::iter::from_fn(|| notes.try_recv().ok()).for_each(|n| host.handle_notify(n));
    host.run_due_rescans(Instant::now());
    assert_eq!(sent(), [[(0, 0.75)]]);
    assert_eq!(block(&host, &wobble), 0.875);
    assert_eq!(block(&host, &[]), 0.75);
    host.shutdown();
}

/// 画面側だけが持つ設定 (開いているページ) は、発音側の設定と別に集まり、発音側の設定を戻した後に戻る。1 つの物が両方を
/// 兼ねる plugin からは集めない。
#[test]
fn the_controllers_own_state_is_saved_and_restored() {
    // 実在する file (VST3 の読み込みは path を確かめる)。中身は読まない。
    let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let open = |device_id, module: &std::sync::Arc<Vst3Module>, state: Option<SlotState>| {
        let (mut host, _events) = crate::tests::test_host();
        host.modules.seed(path, Some(module), None);
        let device = DeviceAddr::new(ProjectKey(1), device_id);
        let (initial_state, controller_state) = state.map_or((None, None), |s| (s.data, s.controller_state));
        host.handle_command(PluginCommand::SetSlotPlugin {
            device,
            format: PluginFormat::Vst3,
            path: path.to_path_buf(),
            plugin_id: String::new(),
            initial_state,
            controller_state,
            param_keys: vec![],
            preset: None,
            wired_inputs: 0,
            generation: 1,
        });
        host
    };
    let model = Model::with_params(2);
    let mut host = open(7_811, &split_module(&model), None);
    model.dsp.borrow_mut().fill(0.5);
    model.page.set(3);
    let saved = host.collect_all_states(ProjectKey(1)).remove(0);
    assert_eq!(saved.controller_state.as_deref(), Some(&[3u8][..]));

    model.page.set(0);
    let emptied = host.collect_all_states(ProjectKey(1)).remove(0);
    assert_eq!(emptied.controller_state.as_deref(), Some(&[][..]), "無くなった設定は、取れなかったのと区別する");

    let reopened = Model::with_params(2);
    let _host = open(7_812, &split_module(&reopened), Some(saved));
    assert_eq!((reopened.ui.borrow().clone(), reopened.page.get()), (vec![0.5, 0.5], 3));

    let single = Rc::new(Model { page: Cell::new(3), ..Model::default() });
    let factory = FakeFactory::new(vec![class(b'P', "Audio Module Class", move || FakePlugin::with_model(None, &single, |_| None))]);
    let mut host = open(7_813, &Vst3Module::from_factory(as_factory(&factory)), None);
    assert_eq!(host.collect_all_states(ProjectKey(1)).remove(0).controller_state, None);
}

/// 書き出しの間は `setupProcessing` にも offline と伝え、終わったら実時間に戻す。`process()` の値はいつもそれと同じ。
#[test]
fn a_render_is_announced_through_setup_processing() {
    use crate::vst3_enums::{PROCESS_OFFLINE, PROCESS_REALTIME};
    use common::protocol::RenderMode;
    let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let model = Model::with_params(1);
    let (mut host, _events) = crate::tests::test_host();
    let module = split_module(&model);
    host.modules.seed(path, Some(&module), None);
    let project = ProjectKey(1);
    let device = DeviceAddr::new(project, 7_821);
    host.handle_command(PluginCommand::SetSlotPlugin {
        device,
        format: PluginFormat::Vst3,
        path: path.to_path_buf(),
        plugin_id: String::new(),
        initial_state: None,
        controller_state: None,
        param_keys: vec![],
        preset: None,
        wired_inputs: 0,
        generation: 1,
    });
    let play = |host: &crate::PluginHost| {
        let half = host.instances[&device].plugin.audio_half();
        // SAFETY: worker の居ない host。
        crate::audio_thread::as_audio_thread(|| unsafe { half.get() }.process(64, &[], &[], &[], &[], &stopped())).unwrap();
    };
    play(&host);
    host.handle_command(PluginCommand::SetRenderMode(RenderMode::Offline));
    host.handle_command(PluginCommand::ReinitAllPlugins { project: Some(project), request: 1 });
    play(&host);
    assert_eq!(*model.modes.borrow(), [PROCESS_REALTIME, PROCESS_OFFLINE]);
    host.handle_command(PluginCommand::SetRenderMode(RenderMode::Realtime));
    play(&host);
    assert_eq!(*model.modes.borrow(), [PROCESS_REALTIME, PROCESS_OFFLINE, PROCESS_REALTIME]);
    host.handle_command(PluginCommand::SetRenderMode(RenderMode::Realtime));
    assert_eq!(model.modes.borrow().len(), 3, "変わらなければ動かし直さない");
    assert_eq!(model.mode_mismatches.get(), 0);
}

/// 書き出しの処理を断るプラグインは、実時間の処理のまま描いて鳴り続ける。断られるのは 1 度だけ。
#[test]
fn a_plugin_that_refuses_offline_keeps_playing_in_realtime() {
    use crate::vst3_enums::{PROCESS_OFFLINE, PROCESS_REALTIME};
    use common::protocol::RenderMode;
    let model = Model::with_params(1);
    model.refuses_offline.set(true);
    let mut plugin = split_plugin(&model);
    let mut render = |mode| {
        plugin.stop_processing();
        plugin.set_render_mode(mode);
        plugin.deactivate();
        plugin.activate(48_000.0, 1, 512).unwrap();
        plugin.start_processing().unwrap();
        process(&plugin, 64);
        std::mem::take(&mut *model.modes.borrow_mut())
    };
    assert_eq!(render(RenderMode::Offline), [PROCESS_REALTIME, PROCESS_OFFLINE, PROCESS_REALTIME]);
    assert_eq!(render(RenderMode::Offline), [PROCESS_REALTIME]);
    assert_eq!(model.mode_mismatches.get(), 0);
}

/// 実時間でしか動かないと名乗るプラグインには、書き出しの処理を頼まない。
#[test]
fn a_realtime_only_plugin_is_never_asked_to_render_offline() {
    let model = Model::with_params(1);
    for (kinds, restarts) in [("Fx|Delay", true), ("Fx|OnlyRT", false)] {
        let (dsp, ui) = (Rc::clone(&model), Rc::clone(&model));
        let factory = FakeFactory::new(vec![
            class(b'P', "Audio Module Class", move || FakeComponent::with_model(Some(cid(b'C')), &dsp, |_| None)),
            class(b'C', "Component Controller Class", move || FakeController::with_model(None, &ui, |_| None)),
        ]);
        factory.kinds.set(kinds);
        let mut plugin = load(&Vst3Module::from_factory(as_factory(&factory)));
        plugin.activate(48_000.0, 1, 512).unwrap();
        assert_eq!(plugin.set_render_mode(common::protocol::RenderMode::Offline), restarts, "{kinds}");
    }
}

/// 響きの長さは、描く前の初期化のたびに聞き直す (つまみで変わる)。
#[test]
fn the_tail_length_is_asked_again_before_a_render() {
    let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let model = Model::with_params(1);
    let (mut host, mut events) = crate::tests::test_host();
    let module = split_module(&model);
    host.modules.seed(path, Some(&module), None);
    let device = DeviceAddr::new(ProjectKey(1), 7_822);
    let mut tails = |host: &mut crate::PluginHost, command| {
        host.handle_command(command);
        let said = std::iter::from_fn(|| events.try_recv().ok());
        said.filter_map(|e| if let PluginEvent::PluginTailChanged { tail, .. } = e { Some(tail) } else { None }).collect::<Vec<_>>()
    };
    let load = PluginCommand::SetSlotPlugin {
        device,
        format: PluginFormat::Vst3,
        path: path.to_path_buf(),
        plugin_id: String::new(),
        initial_state: None,
        controller_state: None,
        param_keys: vec![],
        preset: None,
        wired_inputs: 0,
        generation: 1,
    };
    model.tail.set(48_000);
    assert_eq!(tails(&mut host, load), [TailLength::Frames(48_000)]);
    model.tail.set(u32::MAX);
    let reinit = PluginCommand::ReinitAllPlugins { project: Some(ProjectKey(1)), request: 1 };
    assert_eq!(tails(&mut host, reinit.clone()), [TailLength::Endless]);
    model.tail.set(0);
    assert_eq!(tails(&mut host, reinit), [TailLength::Unknown], "答えないプラグインも 0 を返す");
}

/// 休ませるときに 1 度だけ処理の終わりを知らせ、次の `process()` で始める。休んだまま止めても、2 度は知らせない。
#[test]
fn a_resting_plugin_starts_again_with_the_next_block() {
    let model = Model::with_params(1);
    let mut plugin = split_plugin(&model);
    let said = |model: &Model| std::mem::take(&mut *model.processing.borrow_mut());
    said(&model);
    let half = plugin.audio_half();
    // SAFETY: このスレッドしか触らない。
    let rest = || (0..2).for_each(|_| unsafe { half.get() }.rest());
    rest();
    assert_eq!(said(&model), [false]);
    process(&plugin, 64);
    process(&plugin, 64);
    assert_eq!(said(&model), [true]);
    rest();
    plugin.stop_processing();
    assert_eq!(said(&model), [false]);
    plugin.start_processing().unwrap();
    process(&plugin, 64);
    assert_eq!(said(&model), [true]);
}

/// 1 周回す: (最後に届いた遅れ, 動かし直した回数)。
type Turn = Box<dyn FnMut(&mut crate::PluginHost, Instant) -> (Option<u32>, usize)>;

/// `model` を載せた host と、届いた知らせが尽きるまで周回を回す関数 (module は、載せている間は手放さない)。
fn host_of_a_latent_plugin(model: &Rc<Model>, device_id: u64) -> (crate::PluginHost, std::sync::Arc<Vst3Module>, Turn) {
    let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let (mut host, mut events, mut notes) = crate::tests::test_host_with_notify();
    let module = split_module(model);
    host.modules.seed(path, Some(&module), None);
    host.handle_command(PluginCommand::SetSlotPlugin {
        device: DeviceAddr::new(ProjectKey(1), device_id),
        format: PluginFormat::Vst3,
        path: path.to_path_buf(),
        plugin_id: String::new(),
        initial_state: None,
        controller_state: None,
        param_keys: vec![],
        preset: None,
        wired_inputs: 0,
        generation: 1,
    });
    let model = Rc::clone(model);
    let turn = move |host: &mut crate::PluginHost, now: Instant| {
        let before = model.activations.get();
        for _ in 0..20 {
            let asked: Vec<_> = std::iter::from_fn(|| notes.try_recv().ok()).collect();
            let quiet = asked.is_empty();
            for note in asked {
                let crate::host_notify::HostNotify::Restart(device, kind, at) = note else { continue };
                host.note_restart(device, kind, at, now);
            }
            host.run_due_restarts(now);
            if quiet {
                break;
            }
        }
        let told = std::iter::from_fn(|| events.try_recv().ok());
        let latency = told.filter_map(|e| if let PluginEvent::PluginLatencyChanged { samples, .. } = e { Some(samples) } else { None }).last();
        (latency, model.activations.get() - before)
    };
    (host, module, Box::new(turn))
}

/// worker が 1 block 処理させたのと同じ。
fn play_block(host: &mut crate::PluginHost, device_id: u64) {
    let half = host.instances[&DeviceAddr::new(ProjectKey(1), device_id)].plugin.audio_half();
    half.count_block();
    // SAFETY: worker は居ない。
    unsafe { half.get() }.process(64, &[], &[], &[], &[], &stopped()).unwrap();
    half.count_block();
}

/// 窓で動かした値が発音側へ渡る前に、遅れが変わったと知らせてくる (controller が `performEdit` に続けて自分で
/// `restartComponent` を呼ぶ): 渡ってから聞く。鳴っていれば次の block を待ち、鳴っていなければ周期の仕事が渡すのを待つ。
#[test]
fn a_latency_that_follows_an_edit_is_asked_after_the_edit_arrives() {
    let model = Model::with_params(1);
    model.latency_from_param.set(true);
    let (mut host, _module, mut run) = host_of_a_latent_plugin(&model, 7_842);
    let start = Instant::now();
    run(&mut host, start);
    let edit = |value: f64| {
        turn(&model, 0, value);
        model.say_latency_changed();
    };

    edit(0.2);
    assert_eq!(run(&mut host, start), (None, 0), "まだ渡っていない");
    assert!(host.next_restart().is_some(), "渡ったかを見に来る");
    play_block(&mut host, 7_842);
    assert_eq!(run(&mut host, start), (Some(200), 1));

    // 編集を受け取った block が、まだ処理の途中。
    edit(0.4);
    let half = host.instances[&DeviceAddr::new(ProjectKey(1), 7_842)].plugin.audio_half();
    half.count_block();
    // SAFETY: worker は居ない。
    unsafe { half.get() }.process(64, &[], &[], &[], &[], &stopped()).unwrap();
    assert_eq!(run(&mut host, start), (None, 0), "処理し終えていない");
    assert!(host.next_restart().is_some());
    half.count_block();
    assert_eq!(run(&mut host, start), (Some(400), 1));

    // 鳴っていない。
    edit(0.3);
    assert_eq!(run(&mut host, start), (None, 0));
    host.flush_stalled_edits();
    std::thread::sleep(Duration::from_millis(120));
    host.flush_stalled_edits();
    assert_eq!(run(&mut host, start), (Some(300), 1));
    host.shutdown();
}

/// つまみを掴んでいる間は、遅れのためには作り直さない (activate すると、掴んでいる印が消える)。
#[test]
fn a_restart_for_the_latency_waits_until_the_knob_is_released() {
    let model = Model::with_params(1);
    let (mut host, _module, mut run) = host_of_a_latent_plugin(&model, 7_843);
    let start = Instant::now();
    run(&mut host, start);
    unsafe { model.handler().beginEdit(0) };
    model.next_latency.set(200);
    model.say_latency_changed();
    assert_eq!(run(&mut host, start), (Some(0), 0));
    assert_eq!(host.next_restart(), None, "離した知らせで起きる");
    unsafe { model.handler().endEdit(0) };
    assert_eq!(run(&mut host, start), (Some(200), 1));

    // 離した知らせの来ないまま、窓が閉じた。
    unsafe { model.handler().beginEdit(0) };
    model.next_latency.set(300);
    model.say_latency_changed();
    assert_eq!(run(&mut host, start).1, 0);
    host.close_slot_gui(DeviceAddr::new(ProjectKey(1), 7_843));
    assert_eq!(run(&mut host, start), (Some(300), 1));
    host.shutdown();
}

/// 作り直しの枠が空くのを待っていても、いまの値を答える plugin の遅れは、すぐ届く。
#[test]
fn a_latency_is_asked_while_a_restart_waits_for_its_turn() {
    let model = Model::with_params(1);
    let (mut host, _module, mut run) = host_of_a_latent_plugin(&model, 7_844);
    let start = Instant::now();
    run(&mut host, start);
    let mut restarts = 0;
    for _ in 0..4 {
        unsafe { model.handler().restartComponent(RestartFlags_::kIoChanged) };
        restarts += run(&mut host, start).1;
    }
    assert_eq!(restarts, 3, "4 回目は待つ");
    model.latency.set(300);
    model.next_latency.set(300);
    model.say_latency_changed();
    assert_eq!(run(&mut host, start), (Some(300), 0));
    assert_eq!(run(&mut host, start + Duration::from_secs(11)).1, 1, "待っていた作り直しも行う");
    host.shutdown();
}

/// 焼き込みの間に頼まれた作り直しは、焼き終えた返事 (engine が再生を戻す) より先に済ませる。
#[test]
fn a_restart_asked_while_baking_is_done_before_playback_resumes() {
    use common::protocol::RenderMode;
    let model = Model::with_params(1);
    model.latency_from_param.set(true);
    let (mut host, _module, mut run) = host_of_a_latent_plugin(&model, 7_845);
    run(&mut host, Instant::now());
    host.handle_command(PluginCommand::SetRenderMode(RenderMode::Offline));
    let before = model.activations.get();
    turn(&model, 0, 0.2);
    model.say_latency_changed();
    assert_eq!(run(&mut host, Instant::now()), (None, 0), "描いている間は触らない");
    host.handle_command(PluginCommand::ReleaseFromBake { request: 5 });
    host.finish_bake_release();
    assert_eq!((model.activations.get() - before, model.latency.get()), (1, 200));
    assert_eq!(host.next_restart(), None);
    host.shutdown();
}

/// 描いている間に渡らなかった編集は、描き終わりの作り直しより先に渡る (編集の後の遅れを聞く)。
#[test]
fn an_edit_left_over_from_a_render_arrives_before_the_latency_is_asked() {
    use common::protocol::RenderMode;
    let model = Model::with_params(1);
    model.latency_from_param.set(true);
    let (mut host, _module, mut run) = host_of_a_latent_plugin(&model, 7_848);
    let device = DeviceAddr::new(ProjectKey(1), 7_848);
    run(&mut host, Instant::now());
    host.handle_command(PluginCommand::SetRenderMode(RenderMode::Offline));
    host.handle_command(PluginCommand::ReinitDevices { project: ProjectKey(1), device_ids: vec![7_848], request: 1 });
    turn(&model, 0, 0.2);
    model.say_latency_changed();
    run(&mut host, Instant::now());
    host.handle_command(PluginCommand::SetRenderMode(RenderMode::Realtime));
    run(&mut host, Instant::now());
    assert_eq!(host.instances[&device].latency, 200);
    host.shutdown();
}

/// `process()` から抜けない plugin への頼みは、消えずに残り、処理が進んでから行う。前の頼みは、その activate で済んでいる。
#[test]
fn a_restart_is_kept_while_the_plugin_is_stuck_in_process() {
    let model = Model::with_params(1);
    let device = DeviceAddr::new(ProjectKey(1), 7_846);
    let (mut host, _module, mut run) = host_of_a_latent_plugin(&model, 7_846);
    let start = Instant::now();
    run(&mut host, start);
    let token = host.instances[&device].token;
    host.wedged.push(token);
    let asked = Instant::now();
    unsafe { model.handler().restartComponent(RestartFlags_::kIoChanged) };
    assert_eq!(run(&mut host, start).1, 0);
    assert!(host.next_restart().is_some());
    host.wedged.clear();
    assert_eq!(run(&mut host, start).1, 0, "処理が進んでいない");
    play_block(&mut host, 7_846);
    assert_eq!(run(&mut host, start).1, 1);

    host.note_restart(device, crate::host_notify::RestartKind::Full, asked, start);
    assert_eq!(run(&mut host, start).1, 0, "作り直しの前に出た頼み");
    host.shutdown();
}

/// 初期化に失敗して外したままの plugin は鳴らないので、窓から遅れを知らせてきても、0 のまま。
#[test]
fn a_plugin_that_is_out_of_the_chain_reports_no_latency() {
    let model = Model::with_params(1);
    let device = DeviceAddr::new(ProjectKey(1), 7_847);
    let (mut host, _module, mut run) = host_of_a_latent_plugin(&model, 7_847);
    let start = Instant::now();
    run(&mut host, start);
    let _entry = host.detach_and_quiesce(device).unwrap().unwrap();
    model.latency.set(500);
    model.say_latency_changed();
    assert_eq!(run(&mut host, start), (None, 0));
    host.handle_notify(crate::host_notify::HostNotify::LatencyChanged(device));
    host.run_owed(start, true);
    assert_eq!(run(&mut host, start), (None, 0), "CLAP の知らせ");
    host.shutdown();
}

/// 遅れが変わったと知らされたら聞き直し、答えが前と同じときだけ、1 回動かし直してから聞く (新しい値を `setActive(true)` で
/// 決める作り)。作り直しても変わらなければ、しばらくは聞き直すだけ。動かし直すたびに知らせてくる物でも、作り直し続けない。
#[test]
fn a_latency_fixed_on_activation_is_asked_after_a_restart() {
    let model = Model::with_params(1);
    let (mut host, _module, mut turn) = host_of_a_latent_plugin(&model, 7_841);
    let start = Instant::now();
    turn(&mut host, start);

    model.next_latency.set(200);
    model.say_latency_changed();
    assert_eq!(turn(&mut host, start), (Some(200), 1), "動かし直してから聞く");
    model.latency.set(300);
    model.next_latency.set(300);
    model.say_latency_changed();
    assert_eq!(turn(&mut host, start), (Some(300), 0), "いまの値を答えるなら、止めない");

    model.nags.set(true);
    model.say_latency_changed();
    assert_eq!(turn(&mut host, start), (Some(300), 1), "変わらなかった");
    model.say_latency_changed();
    assert_eq!(turn(&mut host, start), (Some(300), 0), "すぐ後の同じ知らせでは、止めない");
    model.next_latency.set(400);
    model.say_latency_changed();
    let later = start + Duration::from_secs(11);
    assert_eq!(turn(&mut host, later), (Some(400), 1));
    host.shutdown();
}
