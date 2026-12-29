//! 止まっている間に音の口を増減するプラグインで、`process()` に渡す口と daw_gui への報告が、いまの口になることを確かめる。

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORTS_RESCAN_LIST, CLAP_AUDIO_PORTS_RESCAN_NAMES, CLAP_EXT_AUDIO_PORTS, clap_audio_port_info, clap_host_audio_ports,
    clap_plugin_audio_ports,
};
use clap_sys::plugin::clap_plugin;
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};
use common::plugin_format::PluginFormat;
use common::process_data::ProcessData;
use common::protocol::{PluginCommand, PluginEvent};
use vst3::Steinberg::Vst::{IComponentHandlerTrait, RestartFlags_};

use crate::param_rescan_tests::{Bench, PATH};
use crate::process_server::write_audio;
use crate::unprocessed_edits_tests::{PLUGIN, clap_host, clap_module};
use crate::vst3_plugin_tests::fake_vst3::Model;
use crate::vst3_plugin_tests::split_module;

/// 頼まれた動かし直しまで行い、daw_gui へ報告した (パラアウトの数, サイドチェインの数, 音の入力があるか) を返す。
fn told_after_restart(bench: &mut Bench) -> Vec<(u8, u8, bool)> {
    bench.turn();
    bench.host.run_due_restarts(Instant::now());
    let events = std::iter::from_fn(|| bench.events.try_recv().ok());
    let ports = events.filter_map(|e| if let PluginEvent::PluginPortsChanged { ports, .. } = e { Some(ports) } else { None });
    ports.map(|p| (p.aux_output_count, p.aux_input_count, p.config.unwrap().has_audio_input)).collect()
}

#[test]
fn a_vst3_that_changes_its_buses_is_processed_and_reported_with_the_new_ones() {
    let model = Model::with_params(1);
    *model.buses.borrow_mut() = [vec![], vec![2]];
    let module = split_module(&model);
    let mut bench = Bench::new(7_891);
    bench.host.modules.seed(Path::new(PATH), Some(&module), None);
    bench.load(PluginFormat::Vst3, "");
    bench.block(&[]);
    assert_eq!(*model.given_outputs.borrow(), [2]);

    let io_changed = |model: &Rc<Model>, buses| {
        *model.buses.borrow_mut() = buses;
        unsafe { model.handler().restartComponent(RestartFlags_::kIoChanged) };
    };
    io_changed(&model, [vec![2, 2], vec![2, 1, 2]]);
    assert_eq!(told_after_restart(&mut bench), [(3, 1, true)]);
    bench.block(&[]);
    assert_eq!(*model.given_outputs.borrow(), [2, 1, 2]);

    // 口が同じなら言わない。
    io_changed(&model, [vec![2, 2], vec![2, 1, 2]]);
    assert_eq!(told_after_restart(&mut bench), []);

    // main だけに減っても、曲に残る「1 番目の出力」の配線の先へは main が届く。
    io_changed(&model, [vec![], vec![2]]);
    assert_eq!(told_after_restart(&mut bench), [(0, 0, false)]);
    bench.block(&[]);
    let half = bench.host.instances[&bench.device].plugin.audio_half();
    let mut pd = Box::new(ProcessData::empty());
    // SAFETY: worker は居ない。
    write_audio(&mut pd, unsafe { half.get() }, 64);
    assert_eq!(pd.aux_out_active[..3], [1, 0, 0]);
    bench.host.shutdown();
}

/// 設定を読むと口が増えるなら、読み込みの報告も増えた後の数。
#[test]
fn a_vst3_whose_settings_add_outputs_is_loaded_with_them() {
    let model = Model::with_params(1);
    *model.buses.borrow_mut() = [vec![], vec![2]];
    model.outputs_from_state.set(true);
    let module = split_module(&model);
    let mut bench = Bench::new(7_892);
    bench.host.modules.seed(Path::new(PATH), Some(&module), None);
    bench.load_with(PluginFormat::Vst3, "", Some([0.0f64; 3].map(f64::to_le_bytes).concat()));
    assert_eq!(bench.host.instances[&bench.device].ports.aux_output_count, 3);
    bench.block(&[]);
    assert_eq!(*model.given_outputs.borrow(), [2, 2, 2]);
    bench.host.shutdown();
}

thread_local! {
    /// CLAP の出力 port の channel 数と、最後の `process()` が受けた物。
    static OUTPUTS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static GIVEN: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static ACTIVATIONS: Cell<usize> = const { Cell::new(0) };
    static REFUSES: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn count(_: *const clap_plugin, is_input: bool) -> u32 {
    if is_input { 0 } else { OUTPUTS.with_borrow(|o| o.len() as u32) }
}

unsafe extern "C" fn get(_: *const clap_plugin, i: u32, _: bool, info: *mut clap_audio_port_info) -> bool {
    unsafe { (*info).channel_count = OUTPUTS.with_borrow(|o| o[i as usize]) };
    true
}

unsafe extern "C" fn extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    static PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports { count: Some(count), get: Some(get) };
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_AUDIO_PORTS { (&raw const PORTS).cast() } else { std::ptr::null() }
}

unsafe extern "C" fn process(_: *const clap_plugin, process: *const clap_process) -> clap_process_status {
    let process = unsafe { &*process };
    let given = (0..process.audio_outputs_count as usize).map(|i| unsafe { (*process.audio_outputs.add(i)).channel_count });
    GIVEN.set(given.collect());
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    ACTIVATIONS.set(ACTIVATIONS.get() + 1);
    !REFUSES.get()
}

static PORTS_PLUGIN: clap_plugin =
    clap_plugin { process: Some(process), get_extension: Some(extension), activate: Some(activate), ..PLUGIN };

#[test]
fn a_clap_that_changes_its_ports_is_processed_and_reported_with_the_new_ones() {
    let rescan = |flags| {
        let host = clap_host();
        let ports = unsafe { ((*host).get_extension.unwrap())(host, CLAP_EXT_AUDIO_PORTS.as_ptr()) }.cast::<clap_host_audio_ports>();
        unsafe { ((*ports).rescan.unwrap())(host, flags) };
    };
    OUTPUTS.set(vec![2]);
    let module = clap_module(&PORTS_PLUGIN);
    let mut bench = Bench::new(7_893);
    bench.host.modules.seed(Path::new(PATH), None, Some(&module));
    bench.load(PluginFormat::Clap, "fake.clap");
    bench.block(&[]);
    assert_eq!(GIVEN.take(), [2]);

    OUTPUTS.set(vec![2, 2, 1]);
    rescan(CLAP_AUDIO_PORTS_RESCAN_LIST);
    assert_eq!(told_after_restart(&mut bench), [(3, 0, false)]);
    bench.block(&[]);
    assert_eq!(GIVEN.take(), [2, 2, 1]);

    // 名前だけなら止めない。
    let before = ACTIVATIONS.get();
    rescan(CLAP_AUDIO_PORTS_RESCAN_NAMES);
    assert_eq!((told_after_restart(&mut bench), ACTIVATIONS.get()), (vec![], before));
    bench.host.shutdown();
}

/// 初期化に失敗して外れた plugin を読み直したら、そのときの口を報告する。
#[test]
fn a_revived_plugin_reports_the_ports_it_has_now() {
    OUTPUTS.set(vec![2]);
    let module = clap_module(&PORTS_PLUGIN);
    let mut bench = Bench::new(7_896);
    bench.host.modules.seed(Path::new(PATH), None, Some(&module));
    bench.load(PluginFormat::Clap, "fake.clap");
    let host = clap_host();
    REFUSES.set(true);
    unsafe { ((*host).request_restart.unwrap())(host) };
    assert_eq!(told_after_restart(&mut bench), []);
    assert!(!bench.host.is_attached(bench.device), "前提: 外れた");
    REFUSES.set(false);
    OUTPUTS.set(vec![2, 2, 1]);
    bench.request(PluginFormat::Clap, "fake.clap", None);
    let mut told = std::iter::from_fn(|| bench.events.try_recv().ok());
    let loaded = told.find_map(|e| if let PluginEvent::SlotPluginLoaded { aux_output_count, .. } = e { Some(aux_output_count) } else { None });
    assert_eq!(loaded, Some(3));
    unsafe { ((*host).request_restart.unwrap())(host) };
    assert_eq!(told_after_restart(&mut bench), [], "同じ口を 2 度は言わない");
    bench.host.shutdown();
}

/// サイドチェインの入力は、つながっている間だけ動かす。つなぎ替えは何度でもすぐ効く。
#[test]
fn a_vst3_side_chain_is_active_only_while_it_is_wired() {
    let model = Model::with_params(1);
    *model.buses.borrow_mut() = [vec![2, 2], vec![2]];
    let module = split_module(&model);
    let mut bench = Bench::new(7_895);
    bench.host.modules.seed(Path::new(PATH), Some(&module), None);
    bench.load(PluginFormat::Vst3, "");
    assert!(!model.side_chain_on.get());

    let wire = |bench: &mut Bench, wired| bench.host.handle_command(PluginCommand::SetWiredInputs { device: bench.device, wired });
    for i in 0..6 {
        let on = i % 2 == 0;
        wire(&mut bench, u8::from(on));
        bench.host.run_due_restarts(Instant::now());
        assert_eq!(model.side_chain_on.get(), on, "{i} 回目");
    }

    // 固まっている間は触らず、つなぎ替えは出てきてから効く。
    let token = bench.host.instances[&bench.device].token;
    let before = model.activations.get();
    bench.host.wedged.push(token);
    wire(&mut bench, 1);
    bench.host.run_due_restarts(Instant::now());
    assert_eq!(model.activations.get(), before);
    bench.host.wedged.clear();
    let half = bench.host.instances[&bench.device].plugin.audio_half();
    half.count_block();
    half.count_block();
    bench.host.run_due_restarts(Instant::now());
    assert!(model.side_chain_on.get());
    wire(&mut bench, 0);
    bench.host.run_due_restarts(Instant::now());

    // 動かし直す前に戻した・無い口につないだだけなら、止めない。
    let before = model.activations.get();
    wire(&mut bench, 1);
    wire(&mut bench, 0);
    wire(&mut bench, 2);
    bench.host.run_due_restarts(Instant::now());
    assert_eq!((model.activations.get(), bench.host.next_restart()), (before, None));
    bench.host.shutdown();
}
