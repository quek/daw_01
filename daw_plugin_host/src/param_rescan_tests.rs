//! 動いている間に param の一覧を変えるプラグインで、daw_gui の一覧・値と、変調を畳む表が新しくなることを確かめる。

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END, CLAP_EVENT_PARAM_VALUE,
    clap_event_header, clap_event_note, clap_event_param_gesture, clap_event_param_value,
};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_RESCAN_ALL, clap_host_params, clap_param_info, clap_param_info_flags, clap_plugin_params,
};
use clap_sys::plugin::clap_plugin;
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};
use common::plugin_format::PluginFormat;
use common::protocol::{DeviceAddr, PluginCommand, PluginEvent, PluginParamInfo, ProjectKey, plugin_param_flags};
use tokio::sync::mpsc::UnboundedReceiver;
use vst3::Steinberg::Vst::{IComponentHandlerTrait, RestartFlags_};

use crate::PluginHost;
use crate::host_notify::HostNotify;
use crate::plugin_instance::{ParamEventKind, TimedParamEvent};
use crate::tests::test_host_with_notify;
use crate::unprocessed_edits_tests::{PLUGIN, clap_host, clap_module};
use crate::vst3_plugin_tests::fake_vst3::Model;
use crate::vst3_plugin_tests::{split_module, stopped};

/// 実在する file (読み込みは path を確かめる)。中身は読まない。
pub(crate) const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");

type Values = Vec<(u32, f64)>;

pub(crate) struct Bench {
    pub(crate) host: PluginHost,
    pub(crate) events: UnboundedReceiver<PluginEvent>,
    notes: UnboundedReceiver<HostNotify>,
    pub(crate) device: DeviceAddr,
}

impl Bench {
    pub(crate) fn new(device_id: u64) -> Self {
        let (host, events, notes) = test_host_with_notify();
        Self { host, events, notes, device: DeviceAddr::new(ProjectKey(1), device_id) }
    }

    pub(crate) fn load(&mut self, format: PluginFormat, plugin_id: &str) {
        self.load_with(format, plugin_id, None);
    }

    pub(crate) fn load_with(&mut self, format: PluginFormat, plugin_id: &str, initial_state: Option<Vec<u8>>) {
        self.request(format, plugin_id, initial_state);
        assert!(self.host.is_attached(self.device), "前提: 載った");
        self.told();
    }

    pub(crate) fn request(&mut self, format: PluginFormat, plugin_id: &str, initial_state: Option<Vec<u8>>) {
        self.host.handle_command(PluginCommand::SetSlotPlugin {
            device: self.device,
            format,
            path: PathBuf::from(PATH),
            plugin_id: plugin_id.to_string(),
            initial_state,
            controller_state: None,
            param_keys: vec![],
            preset: None,
            wired_inputs: 0,
            generation: 1,
        });
    }

    /// plugin-main の 1 周: 頼みを受けて、聞き直す。
    pub(crate) fn turn(&mut self) {
        while let Ok(n) = self.notes.try_recv() {
            self.host.handle_notify(n);
        }
        self.host.run_due_rescans(Instant::now());
    }

    /// daw_gui へ送った一覧と値。
    fn told(&mut self) -> (Vec<Vec<PluginParamInfo>>, Vec<Values>) {
        let mut told = (Vec::new(), Vec::new());
        while let Ok(event) = self.events.try_recv() {
            match event {
                PluginEvent::PluginParamList { params, .. } => told.0.push(params),
                PluginEvent::PluginParamValues { values, .. } => told.1.push(values),
                _ => {}
            }
        }
        told
    }

    pub(crate) fn block(&self, params: &[TimedParamEvent]) {
        let half = self.host.instances[&self.device].plugin.audio_half();
        // SAFETY: worker は居ない。
        crate::audio_thread::as_audio_thread(|| unsafe { half.get() }.process(64, &[], params, &[], &[], &stopped())).unwrap();
    }
}

fn wobble(id: u32, by: f64) -> TimedParamEvent {
    TimedParamEvent::global(0, id, by, ParamEventKind::Mod)
}

/// VST3 が名前・段・param の数を変えると、一覧を 1 度だけ送り直す。増えた param の変調は今の値を中心に掛かり、前から
/// 掛かっていた変調は続き、外すと元の値に戻る。
#[test]
fn a_vst3_that_changes_its_parameters_is_listed_again() {
    let model = Model::with_params(1);
    model.title.set("Before");
    let module = split_module(&model);
    let mut bench = Bench::new(7_861);
    bench.host.modules.seed(Path::new(PATH), Some(&module), None);
    bench.load(PluginFormat::Vst3, "");
    model.ui.borrow_mut()[0] = 0.5;
    unsafe { model.handler().restartComponent(RestartFlags_::kParamValuesChanged) };
    bench.turn();
    bench.told();
    bench.block(&[wobble(0, 0.125)]);
    assert_eq!(*model.dsp.borrow(), [0.625]);

    let grow = |model: &Rc<Model>, title, value| {
        model.title.set(title);
        model.steps.set(3);
        model.ui.borrow_mut().push(value);
        model.dsp.borrow_mut().push(value);
        for _ in 0..3 {
            unsafe { model.handler().restartComponent(RestartFlags_::kParamTitlesChanged) };
        }
    };
    grow(&model, "After", 0.75);
    bench.turn();
    let (lists, values) = bench.told();
    assert_eq!(lists.len(), 1);
    let listed: Vec<_> = lists[0].iter().map(|p| (p.id, p.name.as_str(), p.flags & plugin_param_flags::STEPPED != 0)).collect();
    assert_eq!(listed, [(0, "After", true), (1, "After", true)]);
    assert_eq!(values, [[(0, 0.5), (1, 0.75)]]);
    bench.block(&[wobble(0, 0.125), wobble(1, 0.125)]);
    assert_eq!(*model.dsp.borrow(), [0.625, 0.875]);
    grow(&model, "Third", 0.25);
    bench.turn();
    bench.block(&[wobble(2, 0.125)]);
    assert_eq!(*model.dsp.borrow(), [0.5, 0.75, 0.375], "掛かっていた変調は外れて、元の値へ戻る");

    // 描いている間は plugin を外さない。描き終えてから合わせる。
    bench.host.rendering = true;
    grow(&model, "Fourth", 0.5);
    bench.told();
    bench.turn();
    assert_eq!(bench.told().0.len(), 1, "一覧はすぐ送る");
    assert!(bench.host.instances[&bench.device].refit_params);
    bench.host.rendering = false;
    bench.turn();
    assert_eq!(bench.told(), (vec![], vec![vec![(0, 0.5), (1, 0.75), (2, 0.25), (3, 0.5)]]));
    bench.host.shutdown();
}

/// 表を合わせようとした plugin が `process()` から抜けなければ、触らずに待ち、出てきてから合わせる。
#[test]
fn a_parameter_table_is_refitted_after_the_plugin_comes_out_of_process() {
    let model = Model::with_params(1);
    let module = split_module(&model);
    let mut bench = Bench::new(7_866);
    bench.host.modules.seed(Path::new(PATH), Some(&module), None);
    bench.load(PluginFormat::Vst3, "");
    model.ui.borrow_mut().push(0.5);
    model.dsp.borrow_mut().push(0.5);
    let token = bench.host.instances[&bench.device].token;
    bench.host.wedged.push(token);
    unsafe { model.handler().restartComponent(RestartFlags_::kParamTitlesChanged) };
    bench.turn();
    let (lists, values) = bench.told();
    assert_eq!((lists.len(), values), (1, vec![]), "固まった plugin に、値は聞かない");
    assert!(bench.host.is_attached(bench.device));
    bench.host.wedged.clear();
    bench.turn();
    assert_eq!(bench.told().1, [[(0, 0.0), (1, 0.5)]]);
    bench.block(&[wobble(1, 0.125)]);
    assert_eq!(model.dsp.borrow()[1], 0.625);
    bench.host.shutdown();
}

/// エディタを閉じている間にレーンが動かした値は、activate し直した後 (書き出しやパニックの後) も、変調の中心のまま。
#[test]
fn a_vst3_value_moved_with_the_editor_closed_survives_a_restart() {
    let model = Model::with_params(1);
    let module = split_module(&model);
    let mut bench = Bench::new(7_864);
    bench.host.modules.seed(Path::new(PATH), Some(&module), None);
    bench.load(PluginFormat::Vst3, "");
    bench.block(&[TimedParamEvent::global(0, 0, 0.75, ParamEventKind::Value)]);
    let devices = PluginCommand::ReinitDevices { project: ProjectKey(1), device_ids: vec![7_864], request: 1 };
    bench.host.handle_command(devices);
    assert_eq!(bench.told().1.last(), Some(&vec![(0, 0.75)]));
    bench.block(&[wobble(0, 0.125)]);
    assert_eq!(*model.dsp.borrow(), [0.875]);
    bench.host.shutdown();
}

/// 設定を読み込むと param が増える VST3 でも、増えた param に変調が掛かる。
#[test]
fn a_vst3_parameter_added_by_its_settings_is_modulated() {
    let model = Model::with_params(1);
    let module = split_module(&model);
    let mut bench = Bench::new(7_865);
    bench.host.modules.seed(Path::new(PATH), Some(&module), None);
    bench.load_with(PluginFormat::Vst3, "", Some([0.25f64, 0.5].map(f64::to_le_bytes).concat()));
    bench.block(&[wobble(1, 0.125)]);
    assert_eq!(*model.dsp.borrow(), [0.25, 0.625]);
    bench.host.shutdown();
}

/// 1 つの param: 範囲、扱い、値。渡した値を、そのまま持つ。
#[derive(Clone, Copy)]
struct Knob {
    max: f64,
    flags: clap_param_info_flags,
    value: f64,
}

thread_local! {
    static KNOBS: RefCell<Vec<Knob>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn count(_: *const clap_plugin) -> u32 {
    KNOBS.with_borrow(|k| k.len() as u32)
}

unsafe extern "C" fn info(_: *const clap_plugin, index: u32, info: *mut clap_param_info) -> bool {
    let knob = KNOBS.with_borrow(|k| k[index as usize]);
    let info = unsafe { &mut *info };
    (info.id, info.flags, info.max_value) = (index, knob.flags, knob.max);
    true
}

unsafe extern "C" fn value(_: *const clap_plugin, id: u32, out: *mut f64) -> bool {
    unsafe { *out = KNOBS.with_borrow(|k| k[id as usize].value) };
    true
}

unsafe extern "C" fn extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    static PARAMS: clap_plugin_params = clap_plugin_params {
        count: Some(count),
        get_info: Some(info),
        get_value: Some(value),
        value_to_text: None,
        text_to_value: None,
        flush: None,
    };
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_PARAMS { (&raw const PARAMS).cast() } else { std::ptr::null() }
}

unsafe extern "C" fn take_values(_: *const clap_plugin, process: *const clap_process) -> clap_process_status {
    let events = unsafe { &*(*process).in_events };
    for i in 0..unsafe { events.size.unwrap()(events) } {
        let event = unsafe { events.get.unwrap()(events, i) };
        if unsafe { (*event).type_ } == CLAP_EVENT_PARAM_VALUE {
            let event = unsafe { &*event.cast::<clap_event_param_value>() };
            KNOBS.with_borrow_mut(|k| k[event.param_id as usize].value = event.value);
        }
    }
    CLAP_PROCESS_CONTINUE
}

static KNOBS_PLUGIN: clap_plugin = clap_plugin { process: Some(take_values), get_extension: Some(extension), ..PLUGIN };

fn rescan_all() {
    let host = clap_host();
    let params = unsafe { ((*host).get_extension.unwrap())(host, CLAP_EXT_PARAMS.as_ptr()) }.cast::<clap_host_params>();
    unsafe { ((*params).rescan.unwrap())(host, CLAP_PARAM_RESCAN_ALL) };
}

fn values() -> Vec<f64> {
    KNOBS.with_borrow(|k| k.iter().map(|k| k.value).collect())
}

/// CLAP が範囲と param の数を変えると、変調の量も新しい範囲で決まり、増えた param にも掛かる。渡した値を答える plugin
/// なので、前から掛かっている変調を中心の値と取り違えない。
#[test]
fn a_clap_that_changes_its_parameters_is_modulated_in_the_new_range() {
    let knob = |max, value| Knob { max, flags: 0, value };
    KNOBS.set(vec![knob(1.0, 0.5), knob(1.0, 0.5)]);
    let module = clap_module(&KNOBS_PLUGIN);
    let mut bench = Bench::new(7_862);
    bench.host.modules.seed(Path::new(PATH), None, Some(&module));
    bench.load(PluginFormat::Clap, "fake.clap");
    bench.block(&[wobble(0, 0.125), wobble(1, 0.125)]);
    assert_eq!(values(), [0.625, 0.625]);

    KNOBS.set(vec![knob(1.0, 0.625), knob(100.0, 50.0), knob(10.0, 5.0)]);
    rescan_all();
    bench.turn();
    let (lists, told) = bench.told();
    assert_eq!(lists.iter().map(Vec::len).collect::<Vec<_>>(), [3]);
    assert_eq!(told, [[(0, 0.5), (1, 50.0), (2, 5.0)]]);
    bench.block(&[wobble(0, 0.125), wobble(1, 0.125), wobble(2, 0.125)]);
    assert_eq!(values(), [0.625, 62.5, 6.25]);
    bench.block(&[]);
    assert_eq!(values(), [0.5, 50.0, 5.0]);
    bench.host.shutdown();
}

/// 変調の掛かった CLAP のつまみの範囲だけが変わっても、変調込みの値を元の値と取り違えない。
#[test]
fn a_modulated_clap_parameter_keeps_its_own_value_when_only_the_range_changes() {
    KNOBS.set(vec![Knob { max: 1.0, flags: 0, value: 0.5 }]);
    let module = clap_module(&KNOBS_PLUGIN);
    let mut bench = Bench::new(7_874);
    bench.host.modules.seed(Path::new(PATH), None, Some(&module));
    bench.load(PluginFormat::Clap, "fake.clap");
    bench.block(&[wobble(0, 0.125)]);
    assert_eq!(values(), [0.625]);

    KNOBS.set(vec![Knob { max: 2.0, flags: 0, value: 0.625 }]);
    rescan_all();
    bench.turn();
    assert_eq!(bench.told().1, [[(0, 0.5)]]);
    bench.block(&[wobble(0, 0.125)]);
    assert_eq!(values(), [0.75]);
    bench.block(&[]);
    assert_eq!(values(), [0.5]);
    bench.host.shutdown();
}

fn header<T>(type_: u16) -> clap_event_header {
    clap_event_header { size: size_of::<T>() as u32, time: 0, space_id: CLAP_CORE_EVENT_SPACE_ID, type_, flags: 0 }
}

fn gesture(type_: u16, param_id: u32) -> clap_event_param_gesture {
    clap_event_param_gesture { header: header::<clap_event_param_gesture>(type_), param_id }
}

fn new_value(param_id: u32, value: f64) -> clap_event_param_value {
    let header = header::<clap_event_param_value>(CLAP_EVENT_PARAM_VALUE);
    clap_event_param_value { header, param_id, cookie: std::ptr::null_mut(), note_id: -1, port_index: -1, channel: -1, key: -1, value }
}

thread_local! {
    /// 受け取ったと答えられた、param の event とノートの数。
    static TAKEN: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    /// 値だけを出す (掴む・離すは出さない)。
    static VALUES_ONLY: Cell<bool> = const { Cell::new(false) };
}

const KNOWN: u32 = 3_000;
const UNKNOWN: u32 = 1_000;

/// 全 param を掴み、値を 2 度ずつ出し、離す。一覧に無い param の値と、ノートも大量に出す。
unsafe extern "C" fn flood(_: *const clap_plugin, process: *const clap_process) -> clap_process_status {
    let out = unsafe { &*(*process).out_events };
    let push = |event: &clap_event_header| usize::from(unsafe { out.try_push.unwrap()(out, event) });
    let mut params = 0;
    for id in 0..KNOWN {
        params += push(&new_value(id, 0.0).header) + push(&new_value(id, 1.0).header);
        if !VALUES_ONLY.get() {
            params += push(&gesture(CLAP_EVENT_PARAM_GESTURE_BEGIN, id).header);
            params += push(&gesture(CLAP_EVENT_PARAM_GESTURE_END, id).header);
        }
    }
    params += (0..UNKNOWN).map(|i| push(&new_value(KNOWN + i, 1.0).header)).sum::<usize>();
    let note = |i: i32| clap_event_note {
        header: header::<clap_event_note>(CLAP_EVENT_NOTE_ON),
        note_id: i,
        port_index: 0,
        channel: 0,
        key: 60,
        velocity: 1.0,
    };
    TAKEN.set((params, (0..1_000).map(|i| push(&note(i).header)).sum()));
    KNOBS.with_borrow_mut(|k| k.iter_mut().for_each(|k| k.value = 1.0));
    CLAP_PROCESS_CONTINUE
}

/// 1 回にどれだけ出しても、受け取ったと答えた分は全部受け取っている。daw_gui へ送り切れなかった値は、聞き直して届く。
#[test]
fn a_clap_that_floods_its_output_loses_nothing_it_was_told_was_taken() {
    static FLOOD: clap_plugin = clap_plugin { process: Some(flood), get_extension: Some(extension), ..PLUGIN };
    KNOBS.set(vec![Knob { max: 1.0, flags: 0, value: 0.0 }; KNOWN as usize]);
    let module = clap_module(&FLOOD);
    let mut bench = Bench::new(7_863);
    bench.host.modules.seed(Path::new(PATH), None, Some(&module));
    bench.load(PluginFormat::Clap, "fake.clap");
    let audio = bench.host.instances[&bench.device].plugin.audio_half();
    // SAFETY: worker は居ない。
    let half = unsafe { audio.get() };

    bench.block(&[]);
    let mut notes = Vec::new();
    half.drain_out_notes_into(&mut notes);
    let sent = crate::process_server::take_param_events(half, bench.device);
    let (mut touched, mut released, mut known, mut unknown) = (0, 0, 0, 0);
    for event in sent {
        match event {
            PluginEvent::PluginParamTouched { .. } => touched += 1,
            PluginEvent::PluginParamGestureEnd { .. } => released += 1,
            PluginEvent::PluginParamValueChanged { param_id, value, .. } => {
                assert_eq!(value, 1.0, "最後の値");
                *if param_id < KNOWN { &mut known } else { &mut unknown } += 1;
            }
            _ => {}
        }
    }
    assert_eq!((touched, released, known), (KNOWN, KNOWN, KNOWN));
    assert!((1..UNKNOWN).contains(&unknown), "前提: 一覧に無い分はあふれる");
    // 値は 2 つずつを 1 つにまとめる。
    assert_eq!(TAKEN.get(), ((4 * KNOWN + unknown) as usize, notes.len()));
    assert!((1..1_000).contains(&notes.len()), "前提: ノートもあふれる");

    // worker の道は、全部は載らない。
    VALUES_ONLY.set(true);
    let all: Values = (0..KNOWN).map(|id| (id, 1.0)).collect();
    let flood = |bench: &Bench| {
        bench.block(&[]);
        let (evt_tx, notify_tx) = (bench.host.evt_tx.clone(), bench.host.notify_tx.clone());
        crate::process_server::send_param_events_like_a_worker(&audio, bench.device, evt_tx, notify_tx);
    };
    bench.told();
    flood(&bench);
    flood(&bench);
    assert_eq!(bench.notes.len(), 1, "聞き直すまで、頼むのは 1 度");
    bench.turn();
    assert!(bench.told().1 == [all.clone()]);
    // 続けてあふれても、間を空けて聞き直す。
    flood(&bench);
    bench.turn();
    assert!(bench.told().1.is_empty());
    let due = bench.host.next_rescan().expect("そのときに起きる");
    assert!(due > Instant::now() && due < Instant::now() + Duration::from_secs(1));
    bench.host.run_due_rescans(due);
    assert!(bench.told().1 == [all]);
    assert_eq!(bench.host.next_rescan(), None);
    bench.host.shutdown();
}
