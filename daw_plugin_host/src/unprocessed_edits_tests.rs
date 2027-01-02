//! 処理の並びに居ない plugin (worker が 1 度も `process()` を呼ばない) を窓で編集して、保存と daw_gui への通知を確かめる。

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_value};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_plugin_state};
use clap_sys::factory::plugin_factory::clap_plugin_factory;
use clap_sys::host::clap_host;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;
use common::plugin_format::PluginFormat;
use common::protocol::{DeviceAddr, PluginCommand, PluginEvent, ProjectKey, RenderMode, WindowEdits};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::PluginHost;
use crate::module_cache::ClapModule;
use crate::tests::test_host;
use crate::vst3_plugin_tests::fake_vst3::Model;
use crate::vst3_plugin_tests::{split_module, stopped, turn};

/// 実在する file (VST3 の読み込みは path を確かめる)。中身は読まない。
const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");

/// 共有メモリの名前は pid と device id と連番。並んで走る他のテストの host と重ねない。
const fn device(id: u64) -> DeviceAddr {
    DeviceAddr::new(ProjectKey(1), id)
}

fn load((host, events): &mut (PluginHost, UnboundedReceiver<PluginEvent>), device: DeviceAddr, format: PluginFormat, plugin_id: &str) {
    host.handle_command(PluginCommand::SetSlotPlugin {
        device,
        format,
        path: PathBuf::from(PATH),
        plugin_id: plugin_id.to_string(),
        initial_state: None,
        controller_state: None,
        param_keys: vec![],
        preset: None,
        wired_inputs: 0,
        generation: 1,
    });
    let said: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(host.is_attached(device), "前提: 載った: {said:?}");
}

fn saved(host: &mut PluginHost) -> Vec<u8> {
    host.collect_all_states(ProjectKey(1)).remove(0).data.expect("設定").to_vec()
}

// 窓の値 (`pending`) を、`process()` の中でだけ本体へ移す CLAP (LSP の作り)。param は 1 つ (id 0)、設定は本体の値。
thread_local! {
    /// [`clap_module`] が作らせる plugin。
    static CREATED: Cell<*const clap_plugin> = const { Cell::new(std::ptr::null()) };
    pub(crate) static HOST: Cell<*const clap_host> = const { Cell::new(std::ptr::null()) };
    static PENDING: Cell<Option<f64>> = const { Cell::new(None) };
    static VALUE: Cell<f64> = const { Cell::new(0.0) };
    static BLOCKS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn clap_process_block(_: *const clap_plugin, process: *const clap_process) -> clap_process_status {
    let process = unsafe { &*process };
    BLOCKS.with_borrow_mut(|b| b.push(process.frames_count));
    if let Some(value) = PENDING.take() {
        VALUE.set(value);
        let event = clap_event_param_value {
            header: clap_event_header {
                size: size_of::<clap_event_param_value>() as u32,
                time: 0,
                space_id: CLAP_CORE_EVENT_SPACE_ID,
                type_: CLAP_EVENT_PARAM_VALUE,
                flags: 0,
            },
            param_id: 0,
            cookie: std::ptr::null_mut(),
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
            value,
        };
        unsafe { ((*process.out_events).try_push.unwrap())(process.out_events, &event.header) };
    }
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn clap_save(_: *const clap_plugin, stream: *const clap_ostream) -> bool {
    let bytes = VALUE.get().to_le_bytes();
    unsafe { ((*stream).write.unwrap())(stream, bytes.as_ptr().cast(), bytes.len() as u64) == bytes.len() as i64 }
}

unsafe extern "C" fn clap_load(_: *const clap_plugin, _: *const clap_istream) -> bool {
    true
}

unsafe extern "C" fn clap_extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    static STATE: clap_plugin_state = clap_plugin_state { save: Some(clap_save), load: Some(clap_load) };
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_STATE { (&raw const STATE).cast() } else { std::ptr::null() }
}

unsafe extern "C" fn yes(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn nothing(_: *const clap_plugin) {}

unsafe extern "C" fn clap_activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    true
}

static DESCRIPTOR: clap_plugin_descriptor = clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: c"fake.clap".as_ptr(),
    name: c"Fake".as_ptr(),
    vendor: c"".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"".as_ptr(),
    description: c"".as_ptr(),
    features: std::ptr::null(),
};

/// 何もしない CLAP。要る所だけ差し替えて使う。
pub(crate) const PLUGIN: clap_plugin = clap_plugin {
    desc: &raw const DESCRIPTOR,
    plugin_data: std::ptr::null_mut(),
    init: Some(yes),
    destroy: Some(nothing),
    activate: Some(clap_activate),
    deactivate: Some(nothing),
    start_processing: Some(yes),
    stop_processing: Some(nothing),
    reset: Some(nothing),
    process: None,
    get_extension: None,
    on_main_thread: Some(nothing),
};

unsafe extern "C" fn plugin_count(_: *const clap_plugin_factory) -> u32 {
    1
}

unsafe extern "C" fn plugin_descriptor(_: *const clap_plugin_factory, _: u32) -> *const clap_plugin_descriptor {
    &raw const DESCRIPTOR
}

unsafe extern "C" fn create_plugin(_: *const clap_plugin_factory, host: *const clap_host, _: *const c_char) -> *const clap_plugin {
    HOST.set(host);
    CREATED.get()
}

/// 最後に作った plugin に渡した host。
pub(crate) fn clap_host() -> *const clap_host {
    HOST.get()
}

/// `plugin` を返す CLAP (id は `fake.clap`)。このスレッドで 1 つだけ。
pub(crate) fn clap_module(plugin: &'static clap_plugin) -> Arc<ClapModule> {
    CREATED.set(plugin);
    static FACTORY: clap_plugin_factory = clap_plugin_factory {
        get_plugin_count: Some(plugin_count),
        get_plugin_descriptor: Some(plugin_descriptor),
        create_plugin: Some(create_plugin),
    };
    static ENTRY: clap_plugin_entry = clap_plugin_entry { clap_version: CLAP_VERSION, init: None, deinit: None, get_factory: None };
    ClapModule::from_factory(&raw const ENTRY, &raw const FACTORY)
}

static LSP_LIKE: clap_plugin = clap_plugin { process: Some(clap_process_block), get_extension: Some(clap_extension), ..PLUGIN };

/// 窓の値を動かして、処理を頼む。
fn turn_clap(value: f64) {
    PENDING.set(Some(value));
    let host = HOST.get();
    unsafe { ((*host).request_process.unwrap())(host) };
}

/// 処理に失敗したと答えた回は、出力を使わせない (`process.h`: 「The output buffer must be discarded」)。
#[test]
fn a_clap_process_error_is_not_a_processed_block() {
    thread_local!(static STATUS: Cell<clap_process_status> = const { Cell::new(CLAP_PROCESS_CONTINUE) });
    unsafe extern "C" fn answer(_: *const clap_plugin, _: *const clap_process) -> clap_process_status {
        STATUS.get()
    }
    static ANSWERS: clap_plugin = clap_plugin { process: Some(answer), get_extension: Some(clap_extension), ..PLUGIN };
    let mut test = test_host();
    let module = clap_module(&ANSWERS);
    test.0.modules.seed(Path::new(PATH), None, Some(&module));
    const DEVICE: DeviceAddr = device(7_807);
    load(&mut test, DEVICE, PluginFormat::Clap, "fake.clap");
    let half = test.0.instances[&DEVICE].plugin.audio_half();
    let run = || {
        // SAFETY: worker は居ない = 排他。
        let half = unsafe { half.get() };
        crate::audio_thread::as_audio_thread(|| half.process(64, &[], &[], &[], &[], &stopped())).unwrap()
    };
    assert!(run());
    STATUS.set(clap_sys::process::CLAP_PROCESS_ERROR);
    assert!(!run());
}

/// 保存する設定は、処理の来ていない plugin でも、直前の編集を含む。
#[test]
fn saving_includes_an_unprocessed_vst3_edit() {
    let mut test = test_host();
    let model = Model::with_params(2);
    let module = split_module(&model);
    test.0.modules.seed(Path::new(PATH), Some(&module), None);
    load(&mut test, device(7_801), PluginFormat::Vst3, "");
    let mut host = test.0;
    turn(&model, 1, 0.75);
    assert_eq!(saved(&mut host), [0.0f64, 0.75].map(f64::to_le_bytes).concat());
    assert_eq!(*model.blocks.borrow(), [0], "音の無い 1 回だけ");
    assert!(host.is_attached(device(7_801)), "並びに戻す");
    saved(&mut host);
    assert_eq!(model.blocks.borrow().len(), 1, "編集が無ければ処理させない");
}

/// 1 block に載り切らない数を一度に動かしても、保存する設定に全部入る (プリセットを切り替えた直後など)。
#[test]
fn saving_includes_more_vst3_edits_than_the_host_can_pass_in_a_few_blocks() {
    const PARAMS: usize = 3_000;
    let mut test = test_host();
    let model = Model::with_params(PARAMS);
    let module = split_module(&model);
    test.0.modules.seed(Path::new(PATH), Some(&module), None);
    load(&mut test, device(7_804), PluginFormat::Vst3, "");
    let mut host = test.0;
    (0..PARAMS as u32).for_each(|id| turn(&model, id, 0.75));
    assert!(saved(&mut host) == 0.75f64.to_le_bytes().repeat(PARAMS));
}

/// 鳴っている plugin では、続く block が全部の編集を受け取るまで待ってから取り出す。
#[test]
fn saving_waits_until_a_playing_vst3_has_taken_every_edit() {
    const PARAMS: usize = 100;
    let mut test = test_host();
    let model = Model::with_params(PARAMS);
    let module = split_module(&model);
    test.0.modules.seed(Path::new(PATH), Some(&module), None);
    const DEVICE: DeviceAddr = device(7_805);
    load(&mut test, DEVICE, PluginFormat::Vst3, "");
    let mut host = test.0;
    (0..PARAMS as u32).for_each(|id| turn(&model, id, 0.75));
    let half = host.instances[&DEVICE].plugin.audio_half();
    let worker = std::thread::spawn(move || {
        // 100 個は 2 block で渡る。
        for _ in 0..2 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            // SAFETY: この間 plugin-main は `settle_edits` で待っていて、plugin にも `model` にも触らない。
            let audio = unsafe { half.get() };
            half.count_block();
            crate::audio_thread::as_audio_thread(|| audio.process(64, &[], &[], &[], &[], &stopped())).unwrap();
            half.count_block();
        }
    });
    let saved = saved(&mut host);
    worker.join().unwrap();
    assert!(saved == 0.75f64.to_le_bytes().repeat(PARAMS));
    assert_eq!(*model.blocks.borrow(), [64, 64], "並びから外して処理させない");
}

/// 編集を受け取った block の処理が終わるまで、取り出さない。
#[test]
fn saving_waits_for_the_end_of_the_block_that_took_the_edit() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut test = test_host();
    let model = Model::with_params(1);
    let module = split_module(&model);
    test.0.modules.seed(Path::new(PATH), Some(&module), None);
    const DEVICE: DeviceAddr = device(7_808);
    load(&mut test, DEVICE, PluginFormat::Vst3, "");
    let mut host = test.0;
    turn(&model, 0, 0.75);
    let half = host.instances[&DEVICE].plugin.audio_half();
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let finished = std::sync::Arc::clone(&done);
    let worker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        half.count_block();
        // SAFETY: この間 plugin-main は `settle_edits` で待っていて、plugin にも `model` にも触らない。
        let audio = unsafe { half.get() };
        crate::audio_thread::as_audio_thread(|| audio.process(64, &[], &[], &[], &[], &stopped())).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        finished.store(true, Ordering::Release);
        half.count_block();
    });
    let saved = saved(&mut host);
    let waited = done.load(Ordering::Acquire);
    worker.join().unwrap();
    assert!(waited, "処理の途中で取り出した");
    assert_eq!(saved, 0.75f64.to_le_bytes());
}

/// [`saving_includes_an_unprocessed_vst3_edit`] の CLAP の側。
#[test]
fn saving_includes_an_unprocessed_clap_edit() {
    let mut test = test_host();
    let module = clap_module(&LSP_LIKE);
    test.0.modules.seed(Path::new(PATH), None, Some(&module));
    load(&mut test, device(7_802), PluginFormat::Clap, "fake.clap");
    let mut host = test.0;
    turn_clap(0.75);
    assert_eq!(saved(&mut host), 0.75f64.to_le_bytes());
    assert_eq!(BLOCKS.take(), [1]);
}

/// 保存しなくても、周期の仕事が編集を届け、値の変化を daw_gui に知らせる。鳴っている間は worker に任せる。
#[test]
fn an_edit_reaches_the_plugin_and_the_gui_without_processing() {
    let mut test = test_host();
    let module = clap_module(&LSP_LIKE);
    test.0.modules.seed(Path::new(PATH), None, Some(&module));
    const DEVICE: DeviceAddr = device(7_803);
    load(&mut test, DEVICE, PluginFormat::Clap, "fake.clap");
    let (mut host, mut events) = test;
    let half = host.instances[&DEVICE].plugin.audio_half();
    turn_clap(0.5);
    let tick = |host: &mut PluginHost| {
        std::thread::sleep(std::time::Duration::from_millis(120));
        host.idle_plugins();
    };
    for _ in 0..3 {
        tick(&mut host);
        half.count_block();
    }
    assert!(BLOCKS.take().is_empty(), "処理が進んでいる");
    tick(&mut host);
    tick(&mut host);
    assert_eq!(BLOCKS.take(), [1]);
    let said: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(matches!(said[..], [PluginEvent::PluginParamValueChanged { device: DEVICE, param_id: 0, value: 0.5 }]), "{said:?}");
}

/// 書き出しの間は、処理が来なくても外から処理させない (描く側が途中で待っているだけかもしれない)。保存には「入っていない」と
/// 知らせ、書き出しが済んだら届ける。
#[test]
fn an_edit_during_a_render_waits_for_its_end() {
    let mut test = test_host();
    let model = Model::with_params(1);
    let module = split_module(&model);
    test.0.modules.seed(Path::new(PATH), Some(&module), None);
    load(&mut test, device(7_806), PluginFormat::Vst3, "");
    let mut host = test.0;
    let tick = |host: &mut PluginHost| {
        std::thread::sleep(std::time::Duration::from_millis(120));
        host.idle_plugins();
    };
    host.handle_command(PluginCommand::SetRenderMode(RenderMode::Offline));
    turn(&model, 0, 0.75);
    (0..3).for_each(|_| tick(&mut host));
    let state = host.collect_all_states(ProjectKey(1)).remove(0);
    assert_eq!(state.window_edits, WindowEdits::Left);
    assert!(model.blocks.borrow().is_empty(), "割り込まない");

    host.handle_command(PluginCommand::SetRenderMode(RenderMode::Realtime));
    (0..3).for_each(|_| tick(&mut host));
    let state = host.collect_all_states(ProjectKey(1)).remove(0);
    assert_eq!((state.window_edits, state.data), (WindowEdits::Reported, Some(0.75f64.to_le_bytes().to_vec())));
}
