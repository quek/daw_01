//! 値の文字を daw_gui へ答え、打たれた文字を値へ直す道を、自作の VST3 と CLAP で確かめる。LV2 は `lv2/tests.rs`。

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::time::Instant;

use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_param_info, clap_plugin_params};
use clap_sys::plugin::clap_plugin;
use common::plugin_format::PluginFormat;
use common::protocol::{PluginCommand, PluginEvent};

use crate::param_rescan_tests::{Bench, PATH};
use crate::param_text::{with_unit, without_unit};
use crate::unprocessed_edits_tests::{PLUGIN, clap_module};
use crate::vst3_plugin_tests::fake_vst3::Model;
use crate::vst3_plugin_tests::split_module;

fn texts(bench: &mut Bench, values: &[(u32, f64)]) -> Vec<Option<String>> {
    bench.host.handle_command(PluginCommand::AskParamTexts { device: bench.device, values: values.to_vec() });
    bench.host.run_owed(Instant::now(), true);
    let Ok(PluginEvent::PluginParamTexts { texts, .. }) = bench.events.try_recv() else { panic!("答えが無い") };
    assert!(values.is_empty() || texts.iter().map(|&(id, value, _)| (id, value)).eq(values.iter().copied()), "聞いた値の全部に答える");
    texts.into_iter().map(|t| t.2).collect()
}

fn read(bench: &mut Bench, param_id: u32, text: &str) -> Option<f64> {
    let command = PluginCommand::ReadParamText { device: bench.device, request: 7, param_id, text: text.to_owned() };
    bench.host.handle_command(command);
    let Ok(PluginEvent::PluginParamTextRead { request: 7, value, .. }) = bench.events.try_recv() else { panic!("答えが無い") };
    value
}

fn some(text: &str) -> Option<String> {
    Some(text.to_owned())
}

/// VST3 は単位を値の文字と別に持つ (`ParameterInfo::units`)。
#[test]
fn a_vst3_value_is_told_in_the_plugins_words_with_its_unit() {
    let model = Model::with_params(1);
    model.units.set("Hz");
    let module = split_module(&model);
    let mut bench = Bench::new(7_881);
    bench.host.modules.seed(Path::new(PATH), Some(&module), None);
    bench.load(PluginFormat::Vst3, "");
    assert_eq!(texts(&mut bench, &[(0, 0.5), (0, 0.25)]), [some("500 Hz"), some("250 Hz")]);
    assert_eq!([read(&mut bench, 0, " 750 hz "), read(&mut bench, 0, "750"), read(&mut bench, 0, "abc")], [Some(0.75), Some(0.75), None]);

    let silent = Model::with_params(1);
    let module = split_module(&silent);
    let mut other = Bench::new(7_882);
    other.host.modules.seed(Path::new(PATH), Some(&module), None);
    other.load(PluginFormat::Vst3, "");
    assert_eq!(texts(&mut other, &[(0, 0.5)]), [None], "文字を返さないプラグイン");
    bench.host.shutdown();
    other.host.shutdown();
}

unsafe extern "C" fn count(_: *const clap_plugin) -> u32 {
    1
}

unsafe extern "C" fn info(_: *const clap_plugin, _: u32, info: *mut clap_param_info) -> bool {
    unsafe { (*info).max_value = 100.0 };
    true
}

/// 値 0 は読めない byte、1 は空、2 は断る。ほかは "<値> dB"。
unsafe extern "C" fn to_text(_: *const clap_plugin, _: u32, value: f64, out: *mut c_char, capacity: u32) -> bool {
    let text = match value {
        0.0 => vec![0xff, 0xfe],
        1.0 => vec![],
        _ => format!("{value:.1} dB").into_bytes(),
    };
    assert!(text.len() < capacity as usize);
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr().cast(), out, text.len()) };
    value != 2.0
}

unsafe extern "C" fn to_value(_: *const clap_plugin, _: u32, text: *const c_char, out: *mut f64) -> bool {
    let text = unsafe { CStr::from_ptr(text) }.to_str().unwrap();
    let Some(value) = text.strip_suffix(" dB").and_then(|t| t.parse().ok()) else { return false };
    unsafe { *out = value };
    true
}

unsafe extern "C" fn extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    static PARAMS: clap_plugin_params = clap_plugin_params {
        count: Some(count),
        get_info: Some(info),
        get_value: None,
        value_to_text: Some(to_text),
        text_to_value: Some(to_value),
        flush: None,
    };
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_PARAMS { (&raw const PARAMS).cast() } else { std::ptr::null() }
}

static TALKER: clap_plugin = clap_plugin { get_extension: Some(extension), ..PLUGIN };

#[test]
fn a_clap_value_is_told_in_the_plugins_words() {
    let module = clap_module(&TALKER);
    let mut bench = Bench::new(7_883);
    bench.host.modules.seed(Path::new(PATH), None, Some(&module));
    bench.load(PluginFormat::Clap, "fake.clap");
    let told = texts(&mut bench, &[(0, 6.5), (0, 0.0), (0, 1.0), (0, 2.0)]);
    assert_eq!(told, [some("6.5 dB"), None, None, None], "出せない文字は、無いのと同じ");
    assert_eq!([read(&mut bench, 0, "12.5 dB"), read(&mut bench, 0, "nan dB"), read(&mut bench, 0, "?")], [Some(12.5), None, None]);
    bench.host.shutdown();
}

/// `process()` の中に居る間は聞かない。一覧の文字は出てきてから、打たれた文字は「読めなかった」と、どちらも必ず答える。
#[test]
fn a_plugin_stuck_in_process_is_not_asked_for_its_words() {
    let module = clap_module(&TALKER);
    let mut bench = Bench::new(7_884);
    bench.host.modules.seed(Path::new(PATH), None, Some(&module));
    bench.load(PluginFormat::Clap, "fake.clap");
    let half = bench.host.instances[&bench.device].plugin.audio_half();
    half.watch().enter();
    bench.host.handle_command(PluginCommand::AskParamTexts { device: bench.device, values: vec![(0, 6.5)] });
    bench.host.run_owed(Instant::now(), true);
    assert!(bench.events.try_recv().is_err());
    assert_eq!(read(&mut bench, 0, "12.5 dB"), None);
    half.watch().leave();
    assert_eq!(texts(&mut bench, &[]), [some("6.5 dB")]);
    bench.host.shutdown();
}

#[test]
fn a_unit_is_neither_doubled_nor_cut_out_of_another() {
    assert_eq!([with_unit("-6.0", "dB"), with_unit("-6.0 dB", "dB"), with_unit("Saw", "")], ["-6.0 dB", "-6.0 dB", "Saw"]);
    assert_eq!([without_unit("2.3 kHz", "Hz"), without_unit("230hz", "Hz"), without_unit("50\u{b0}", "%")], ["2.3 kHz", "230", "50\u{b0}"]);
}
