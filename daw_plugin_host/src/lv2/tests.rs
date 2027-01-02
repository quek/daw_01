//! 実物の LV2 (MDA / x42、`nix develop` が `DAW01_TEST_LV2_MDA` / `DAW01_TEST_LV2_X42` で渡す) を、本番と同じ経路
//! (`Lv2Plugin::load` → `state_load` → `activate` → audio half の `process`) で動かす。

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use lv2_sys::{LV2_Atom_Object, LV2_Atom_Sequence, LV2_Descriptor, LV2_Handle};

use crate::plugin_instance::{
    AudioProcessorHalf as _,
    HostCallbacks, LoadAudioFormat, LoadedPlugin, NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent,
    TransportContext,
};

use super::audio::{ControlShared, Lv2AudioHalf, RtInstance};
use super::ports::{PortLayout, db_features};
use super::time::TimeUrids;
use super::ui::{UiInfo, UiLink};
use super::worker::{Worker, WorkerRt};
use super::world::Urids;
use super::{Lv2Plugin, Lv2World};

const EPIANO: &str = "http://drobilla.net/plugins/mda/EPiano";
const STEPSEQ: &str = "http://gareus.org/oss/lv2/stepseq#s8n8";
const FIL4: &str = "http://gareus.org/oss/lv2/fil4#stereo";
/// stepseq の `sync` (入力、1 = host の transport に合わせる) と `hostbpm` (出力、受け取った host のテンポ)。
const STEPSEQ_SYNC: u32 = 2;
const STEPSEQ_HOST_BPM: u32 = 10;
const OVERDRIVE: &str = "http://drobilla.net/plugins/mda/Overdrive";
/// ePiano の `env_decay` (index 0、既定 0.5)。
const EPIANO_DECAY: u32 = 0;
const FRAMES: u32 = 512;

fn env_path(var: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("{var} が無い — `nix develop` の中で回す (flake.nix が渡す)"))
}

fn load_from(bundle: &std::path::Path, uri: &str, sample_rate: f64) -> Lv2Plugin {
    load_with(bundle, uri, sample_rate, HostCallbacks::noop())
}

fn load_with(bundle: &std::path::Path, uri: &str, sample_rate: f64, callbacks: HostCallbacks) -> Lv2Plugin {
    let world = Arc::new(Lv2World::load_all().unwrap());
    let format = LoadAudioFormat { sample_rate, max_frames: FRAMES };
    Lv2Plugin::load(world, bundle, uri, format, callbacks).unwrap()
}

fn load(uri: &str, sample_rate: f64) -> Lv2Plugin {
    load_from(&env_path("DAW01_TEST_LV2_MDA"), uri, sample_rate)
}

fn start(p: &mut Lv2Plugin, sample_rate: f64) {
    p.activate(sample_rate, 64, FRAMES).unwrap();
    p.start_processing().unwrap();
}

fn transport() -> TransportContext {
    transport_at(120.0)
}

fn transport_at(bpm: f32) -> TransportContext {
    TransportContext {
        bpm,
        sample_rate: 48_000,
        song_pos_beats: 0.0,
        song_pos_samples: 0,
        tsig_num: 4,
        tsig_denom: 4,
        is_playing: true,
        is_looping: false,
        loop_start_beats: 0.0,
        loop_end_beats: 0.0,
        row: common::process_data::RowTransport::default(),
        pin_to_song: false,
    }
}

/// 1 buffer 回して、出力 (L, R) の peak を返す。テストの中は registry に出していない = 排他。
fn process(p: &Lv2Plugin, notes: &[TimedNoteEvent], params: &[TimedParamEvent], input: &[&[f32]]) -> (f32, f32) {
    process_with(p, notes, params, input, &transport())
}

fn process_with(
    p: &Lv2Plugin,
    notes: &[TimedNoteEvent],
    params: &[TimedParamEvent],
    input: &[&[f32]],
    t: &TransportContext,
) -> (f32, f32) {
    let half = p.audio_half();
    let half = unsafe { half.get() };
    half.process(FRAMES, notes, params, input, &[], t).unwrap();
    let peak = |ch| half.output_buffer(ch).map_or(0.0, |b| b.iter().fold(0.0f32, |m, &x| m.max(x.abs())));
    (peak(0), peak(1))
}

fn note_on(key: u8) -> TimedNoteEvent {
    TimedNoteEvent { time: 0, event: NoteTransition::On { note_id: 1, key, velocity: 0.8 } }
}

#[test]
fn instrument_sounds_only_after_note_on() {
    let mut p = load(EPIANO, 48_000.0);
    start(&mut p, 48_000.0);
    assert_eq!(process(&p, &[], &[], &[]), (0.0, 0.0), "no note = silence");
    let (l, r) = process(&p, &[note_on(60)], &[], &[]);
    assert!(l > 1e-3 && r > 1e-3, "MIDI note reaches the atom port: peak {l} / {r}");
}

#[test]
fn effect_processes_the_input() {
    let mut p = load(OVERDRIVE, 48_000.0);
    start(&mut p, 48_000.0);
    let sine: Vec<f32> = (0..FRAMES).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
    let (l, r) = process(&p, &[], &[], &[&sine, &sine]);
    assert!(l > 1e-3 && r > 1e-3, "input passes through the plugin: peak {l} / {r}");
    assert_eq!(process(&p, &[], &[], &[]), (0.0, 0.0), "no input = silence");
}

/// 単位は記号で、選択肢の値は名前で言う。どちらも無い param は、文字を持たない。
#[test]
fn a_value_is_told_with_the_unit_or_the_name_in_the_ttl() {
    let p = load_from(&env_path("DAW01_TEST_LV2_X42").join("fil4.lv2"), FIL4, 48_000.0);
    let id = |symbol: &str| p.param_keys().iter().find(|k| k.1 == symbol).unwrap().0;
    let (freq, gain, q, bandwidth) = (id("HPfreq"), id("gain"), id("HPQ"), id("LSq"));
    let text = |id, value| p.param_text(id, value);
    assert_eq!([text(freq, 1234.5), text(freq, 80.0), text(gain, -6.0)].map(Option::unwrap), ["1234 Hz", "80.00 Hz", "-6.000 dB"]);
    assert_eq!([text(q, f64::from(0.7f32)), text(q, 0.5), text(bandwidth, 0.5)], [Some("-3dB @freq, flat".to_owned()), None, None]);
    let value = |id, text| p.param_from_text(id, text);
    assert_eq!([value(freq, "440 Hz"), value(freq, "440"), value(freq, "la")], [Some(440.0), Some(440.0), None]);
    assert_eq!(value(q, "-3DB @freq, flat"), Some(f64::from(0.7f32)));
}

/// 曲を保存した後でプラグインのポートの並びが変わっても (ここでは、対応を入れ替えて同じことを起こす)、曲の番号は同じ名前の
/// つまみを動かす。一覧・今の値・窓からの知らせも、曲の番号で言う。sample rate が変わっても続く。
#[test]
fn a_saved_param_number_follows_the_symbol_when_the_ports_move() {
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut callbacks = HostCallbacks::noop();
    let sink = Arc::clone(&told);
    callbacks.on_param_value = Arc::new(move |id, v| sink.lock().unwrap().push((id, v)));
    let mut p = load_with(&env_path("DAW01_TEST_LV2_X42").join("fil4.lv2"), FIL4, 48_000.0, callbacks);
    let first = p.param_keys();
    let listed = p.enumerate_params();
    assert!(first.iter().map(|k| k.0).eq(listed.iter().map(|i| i.id)), "控えの無い曲の番号");
    let ((a, a_name), (b, b_name)) = (first[0].clone(), first[1].clone());
    let mut saved = first.clone();
    (saved[0].1, saved[1].1) = (b_name, a_name);
    p.restore_param_keys(&saved);
    assert_eq!(p.param_keys(), saved);

    let moved = p.enumerate_params();
    let info = |list: &[common::protocol::PluginParamInfo], id| list.iter().find(|i| i.id == id).unwrap().clone();
    assert_eq!((info(&moved, a).name, info(&moved, b).name), (info(&listed, b).name, info(&listed, a).name));
    let target = info(&moved, a);
    for sample_rate in [48_000.0, 44_100.0] {
        start(&mut p, sample_rate);
        for value in [target.max_value, target.min_value] {
            process(&p, &[], &[TimedParamEvent::global(0, a, value, ParamEventKind::Value)], &[]);
            // `a` は、いまの並びでは index `b` のポート。
            assert_eq!(p.control_value(b).map(f64::from), Some(value));
            assert!(p.ask_param_values().contains(&(a, value)));
        }
        p.stop_processing();
        p.deactivate();
    }
    #[allow(clippy::cast_possible_truncation)]
    p.ui_link().expect("UI がある").ui_writes_float(b, target.max_value as f32);
    assert_eq!(*told.lock().unwrap(), [(a, target.max_value)]);
}

#[test]
fn state_round_trip_restores_params_and_survives_a_sample_rate_change() {
    let mut a = load(EPIANO, 48_000.0);
    start(&mut a, 48_000.0);
    let set = TimedParamEvent::global(0, EPIANO_DECAY, 0.125, ParamEventKind::Value);
    process(&a, &[], &[set], &[]);
    let state = a.state_save().unwrap().expect("LV2 always has state (port values)");

    // 別インスタンスへ (プロジェクトを開く経路: load → state_load → activate)。
    let mut b = load(EPIANO, 48_000.0);
    b.state_load(&state).unwrap();
    assert_eq!(b.control_value(EPIANO_DECAY), Some(0.125));
    start(&mut b, 48_000.0);

    // session の sample rate が変わる = instantiate し直す。値は残り、音も出る。
    b.stop_processing();
    b.deactivate();
    start(&mut b, 44_100.0);
    assert_eq!(b.control_value(EPIANO_DECAY), Some(0.125));
    let resaved = String::from_utf8(b.state_save().unwrap().unwrap()).unwrap();
    assert!(resaved.contains("0.125"), "re-instantiated state keeps the value:\n{resaved}");
    let (l, _) = process(&b, &[note_on(64)], &[], &[]);
    assert!(l > 1e-3, "re-instantiated plugin still sounds: peak {l}");
}


/// host のテンポが `time:Position` でプラグインに届く (stepseq は受け取ったテンポを `hostbpm` に出す)。
#[test]
fn transport_reaches_the_plugin() {
    let bundle = env_path("DAW01_TEST_LV2_X42").join("stepseq_s8n8.lv2");
    let mut p = load_from(&bundle, STEPSEQ, 48_000.0);
    start(&mut p, 48_000.0);
    let sync = TimedParamEvent::global(0, STEPSEQ_SYNC, 1.0, ParamEventKind::Value);
    process_with(&p, &[], &[sync], &[], &transport_at(140.0));
    process_with(&p, &[], &[], &[], &transport_at(140.0));
    assert_eq!(p.control_value(STEPSEQ_HOST_BPM), Some(140.0));
}

/// プラグインの UI が制御ポートへ書いた値 (`write_function` の protocol 0) が、次の `process` で DSP に入り、daw_gui へも
/// 値として届く (VST3 の performEdit と同じ口)。UI の DSO は要らない — UI が呼ぶ C の口をそのまま叩く (UI の口は UI を
/// 持つプラグインにだけ作るので、X11 UI のある x42 fil4 で)。
#[test]
fn ui_control_write_reaches_dsp_and_daw() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut callbacks = HostCallbacks::noop();
    let sink = Arc::clone(&seen);
    callbacks.on_param_value = Arc::new(move |id, v| sink.lock().unwrap().push((id, v)));
    let world = Arc::new(Lv2World::load_all().unwrap());
    let format = LoadAudioFormat { sample_rate: 48_000.0, max_frames: FRAMES };
    let bundle = env_path("DAW01_TEST_LV2_X42").join("fil4.lv2");
    let mut p = Lv2Plugin::load(world, &bundle, FIL4, format, callbacks).unwrap();
    start(&mut p, 48_000.0);
    let param = p.enumerate_params().into_iter().find(|i| i.max_value > i.min_value).expect("fil4 has params");
    #[allow(clippy::cast_possible_truncation)]
    let target = (param.min_value + (param.max_value - param.min_value) * 0.25) as f32;
    assert_ne!(p.control_value(param.id), Some(target));

    p.ui_link().expect("fil4 has an X11 UI").ui_writes_float(param.id, target);
    // バイパス中は process() が来ない: それでも、保存する値と UI へ戻す値はもう新しい。
    assert_eq!(p.control_value(param.id), Some(target));
    let saved = p.state_save().unwrap().unwrap();
    let silence = vec![0.0f32; FRAMES as usize];
    process(&p, &[], &[], &[&silence, &silence]);
    assert_eq!(p.control_value(param.id), Some(target));
    assert_eq!(p.dsp_value(param.id), target);
    assert_eq!(p.state_save().unwrap().unwrap(), saved);
    assert_eq!(*seen.lock().unwrap(), vec![(param.id, f64::from(target))]);
}

/// プラグイン自身のバイパス (`lv2:enabled`) は UI から切り替えられ、保存もされる。切り替えるまでは入っている。
#[test]
fn the_ui_can_turn_the_plugins_own_bypass_on_and_it_is_saved() {
    const ENABLE: u32 = 2;
    let bundle = env_path("DAW01_TEST_LV2_X42").join("fil4.lv2");
    let mut p = load_from(&bundle, FIL4, 48_000.0);
    start(&mut p, 48_000.0);
    let silence = vec![0.0f32; FRAMES as usize];
    process(&p, &[], &[], &[&silence, &silence]);
    assert_eq!(p.dsp_value(ENABLE), 1.0);
    p.ui_link().unwrap().ui_writes_float(ENABLE, 0.0);
    process(&p, &[], &[], &[&silence, &silence]);
    assert_eq!(p.dsp_value(ENABLE), 0.0);

    let saved = p.state_save().unwrap().unwrap();
    let mut again = load_from(&bundle, FIL4, 48_000.0);
    again.state_load(&saved).unwrap();
    assert_eq!(again.control_value(ENABLE), Some(0.0));
}

/// 変調の割り当てを消す (= 変調の event が来なくなる) と、つまみは元の値に戻る。
#[test]
fn dropped_modulation_returns_the_port_to_its_value() {
    let mut p = load(EPIANO, 48_000.0);
    start(&mut p, 48_000.0);
    process(&p, &[], &[TimedParamEvent::global(0, EPIANO_DECAY, 0.25, ParamEventKind::Value)], &[]);
    let control = |p: &Lv2Plugin| unsafe { p.audio_half_mut() }.control_port(EPIANO_DECAY);
    process(&p, &[], &[TimedParamEvent::global(0, EPIANO_DECAY, 0.5, ParamEventKind::Mod)], &[]);
    assert_eq!(control(&p), 0.75);
    assert!(p.ask_param_values().contains(&(EPIANO_DECAY, 0.25)), "今の値は、変調を畳む前の値");
    process(&p, &[], &[], &[]);
    assert_eq!(control(&p), 0.25);
}

/// 動くレーンに、buffer の頭で 1 度だけ届く一定の変調を掛けても、変調が残る (制御ポートは最後の値が勝つ)。
#[test]
fn a_steady_modulation_survives_a_moving_lane() {
    let mut p = load(EPIANO, 48_000.0);
    start(&mut p, 48_000.0);
    let lane = |time, value| TimedParamEvent::global(time, EPIANO_DECAY, value, ParamEventKind::Value);
    let wobble = TimedParamEvent::global(0, EPIANO_DECAY, 0.5, ParamEventKind::Mod);
    process(&p, &[], &[lane(0, 0.125), wobble, lane(64, 0.25)], &[]);
    assert_eq!(unsafe { p.audio_half_mut() }.control_port(EPIANO_DECAY), 0.75);
}

/// `files` (名前と、`@prefix` の後の中身) の LV2 の bundle を作る。
fn bundle(files: &[(&str, &str)]) -> tempfile::TempDir {
    const PREFIXES: &str = "@prefix lv2: <http://lv2plug.in/ns/lv2core#> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
        @prefix ui: <http://lv2plug.in/ns/extensions/ui#> . @prefix doap: <http://usefulinc.com/ns/doap#> . ";
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in files {
        std::fs::write(dir.path().join(name), format!("{PREFIXES}\n{body}")).unwrap();
    }
    dir
}

/// UI の種別・必須の feature・大きさの固定は、manifest ではなく UI の `rdfs:seeAlso` の先に書いてあっても読む (JUCE の LV2)。
#[test]
fn ui_features_are_read_from_the_files_the_ui_points_to() {
    let dir = bundle(&[
        (
            "manifest.ttl",
            "<urn:t:p> a lv2:Plugin ; lv2:binary <p.so> ; rdfs:seeAlso <p.ttl> . \
             <urn:t:ui> rdfs:seeAlso <ui.ttl> .",
        ),
        ("p.ttl", "<urn:t:p> doap:name \"T\" ; ui:ui <urn:t:ui> ."),
        ("ui.ttl", "<urn:t:ui> a ui:X11UI ; lv2:binary <ui.so> ; lv2:requiredFeature <urn:t:unknown> ; lv2:optionalFeature ui:noUserResize ."),
    ]);
    let world = Lv2World::of_bundle(dir.path());
    let ui = UiInfo::find(&world, world.find_plugin("urn:t:p", dir.path()).unwrap()).unwrap();
    assert!(!ui.usable(), "持っていない feature を必須にする UI は開けない");
    assert!(!ui.resizable);
}

/// 大きさの固定を必須にする UI は、開けて、大きさを変えられない (`ui:noUserResize` と `ui:fixedSize` のどちらでも)。
#[test]
fn a_ui_that_requires_a_fixed_size_opens_and_is_not_resizable() {
    for feature in ["ui:noUserResize", "ui:fixedSize"] {
        let ui = format!("<urn:t:p> a lv2:Plugin ; lv2:binary <p.so> ; doap:name \"T\" ; ui:ui <urn:t:ui> . \
             <urn:t:ui> a ui:X11UI ; lv2:binary <ui.so> ; lv2:requiredFeature {feature} .");
        let dir = bundle(&[("manifest.ttl", &ui)]);
        let world = Lv2World::of_bundle(dir.path());
        let ui = UiInfo::find(&world, world.find_plugin("urn:t:p", dir.path()).unwrap()).unwrap();
        assert!(ui.usable() && !ui.resizable, "{feature}");
    }
}

/// 仕様の bundle (`lv2core.lv2`) が探索パスに無くても、音声入力も持つ楽器を楽器と読む (LV2 版の Surge XT)。
#[test]
fn an_instrument_with_an_audio_input_is_an_instrument_without_the_spec_bundle() {
    let dir = bundle(&[
        ("manifest.ttl", "<urn:t:p> a lv2:Plugin , lv2:InstrumentPlugin ; lv2:binary <p.so> ; rdfs:seeAlso <p.ttl> ."),
        (
            "p.ttl",
            "<urn:t:p> doap:name \"T\" ; lv2:port \
             [ a lv2:AudioPort , lv2:InputPort ; lv2:index 0 ; lv2:symbol \"i\" ; lv2:name \"i\" ] , \
             [ a lv2:AudioPort , lv2:OutputPort ; lv2:index 1 ; lv2:symbol \"o\" ; lv2:name \"o\" ] .",
        ),
    ]);
    let world = Lv2World::of_bundle(dir.path());
    let plugin = world.find_plugin("urn:t:p", dir.path()).unwrap();
    let layout = PortLayout::read(&world, plugin, 48_000.0).unwrap();
    assert!(layout.port_config().has_audio_input);
    assert_eq!(db_features(&world, plugin, &layout), ["instrument"]);
}

/// [`fail_state`] の save / restore が返す status。
static STATE_STATUS: AtomicU32 = AtomicU32::new(lv2_sys::LV2_State_Status_LV2_STATE_SUCCESS);

/// `p` の state の save / restore を、[`STATE_STATUS`] を返すだけの物に差し替える。
fn fail_state(p: &Lv2Plugin) {
    unsafe extern "C" fn save(
        _: LV2_Handle,
        _: lv2_sys::LV2_State_Store_Function,
        _: lv2_sys::LV2_State_Handle,
        _: u32,
        _: *const *const lv2_sys::LV2_Feature,
    ) -> u32 {
        STATE_STATUS.load(Ordering::Relaxed)
    }
    unsafe extern "C" fn restore(
        _: LV2_Handle,
        _: lv2_sys::LV2_State_Retrieve_Function,
        _: lv2_sys::LV2_State_Handle,
        _: u32,
        _: *const *const lv2_sys::LV2_Feature,
    ) -> u32 {
        STATE_STATUS.load(Ordering::Relaxed)
    }
    unsafe extern "C" fn extension(_: *const std::ffi::c_char) -> *const c_void {
        static STATE: lv2_sys::LV2_State_Interface = lv2_sys::LV2_State_Interface { save: Some(save), restore: Some(restore) };
        (&raw const STATE).cast()
    }
    p.replace_extension_data(extension);
}

/// プラグインの save が失敗しても、つまみ (ポートの値) は保存し、理由を添える。restore の失敗は失敗として返る。「値が無い」
/// だけ (まだファイルを選んでいない、前の版に無い) なら、どちらも失敗にしない。
#[test]
fn a_failed_state_save_keeps_the_knobs_and_says_so() {
    let mut p = load(EPIANO, 48_000.0);
    start(&mut p, 48_000.0);
    process(&p, &[], &[TimedParamEvent::global(0, EPIANO_DECAY, 0.25, ParamEventKind::Value)], &[]);
    fail_state(&p);
    let mut fresh = load(EPIANO, 48_000.0);
    for (status, failed) in
        [(lv2_sys::LV2_State_Status_LV2_STATE_ERR_NO_PROPERTY, false), (lv2_sys::LV2_State_Status_LV2_STATE_ERR_NO_FEATURE, true)]
    {
        STATE_STATUS.store(status, Ordering::Relaxed);
        let (saved, reason) = p.state_save_partial().unwrap();
        assert_eq!(reason.is_some(), failed, "{reason:?}");
        fresh.state_load(&saved.unwrap()).unwrap();
        assert_eq!(fresh.control_value(EPIANO_DECAY), Some(0.25));
    }
    let saved = fresh.state_save().unwrap().unwrap();
    fail_state(&fresh);
    assert!(fresh.state_load(&saved).is_err());
    STATE_STATUS.store(lv2_sys::LV2_State_Status_LV2_STATE_ERR_NO_PROPERTY, Ordering::Relaxed);
    fresh.state_load(&saved).unwrap();
}

/// プラグインの save が失敗しても、前に保存したプロパティ (選んだファイルなど) を消さない。つまみは今の値。
#[test]
fn a_failed_state_save_keeps_the_properties_saved_before() {
    use lv2_sys::{LV2_Feature, LV2_State_Handle, LV2_State_Interface, LV2_State_Retrieve_Function, LV2_State_Store_Function};
    /// save の答え。`NO_PROPERTY` のときは、保存してから答える。
    static STATUS: AtomicU32 = AtomicU32::new(0);
    /// `atom:String` と鍵の URID。
    static URIDS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
    const FILE: &[u8] = b"/tmp/piano.sf2\0";
    static RESTORED: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
    unsafe extern "C" fn save(
        _: LV2_Handle,
        store: LV2_State_Store_Function,
        state: LV2_State_Handle,
        flags: u32,
        _: *const *const LV2_Feature,
    ) -> u32 {
        let status = STATUS.load(Ordering::Relaxed);
        if status == lv2_sys::LV2_State_Status_LV2_STATE_ERR_UNKNOWN {
            return status;
        }
        let [ty, key] = [0, 1].map(|i| URIDS[i].load(Ordering::Relaxed));
        status.max(unsafe { store.unwrap()(state, key, FILE.as_ptr().cast(), FILE.len(), ty, flags) })
    }
    unsafe extern "C" fn restore(
        _: LV2_Handle,
        retrieve: LV2_State_Retrieve_Function,
        state: LV2_State_Handle,
        _: u32,
        _: *const *const LV2_Feature,
    ) -> u32 {
        let (mut size, mut ty, mut flags) = (0, 0, 0);
        let key = URIDS[1].load(Ordering::Relaxed);
        let value = unsafe { retrieve.unwrap()(state, key, &raw mut size, &raw mut ty, &raw mut flags) };
        let value = if value.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(value.cast::<u8>(), size) } };
        *RESTORED.lock().unwrap() = value.to_vec();
        0
    }
    unsafe extern "C" fn extension(_: *const std::ffi::c_char) -> *const c_void {
        static STATE: LV2_State_Interface = LV2_State_Interface { save: Some(save), restore: Some(restore) };
        (&raw const STATE).cast()
    }
    let not_carried = Arc::new(AtomicU32::new(0));
    let with_file = || {
        let told = Arc::clone(&not_carried);
        let on_state_not_carried = Arc::new(move |_| _ = told.fetch_add(1, Ordering::Relaxed));
        let callbacks = HostCallbacks { on_state_not_carried, ..HostCallbacks::noop() };
        let p = load_with(&env_path("DAW01_TEST_LV2_MDA"), EPIANO, 48_000.0, callbacks);
        p.replace_extension_data(extension);
        let urid = p.world_urid();
        URIDS[0].store(urid.map_bytes(lv2_sys::LV2_ATOM__String), Ordering::Relaxed);
        URIDS[1].store(urid.map(c"http://example.org/file"), Ordering::Relaxed);
        p
    };
    let set = |p: &Lv2Plugin, value| process(p, &[], &[TimedParamEvent::global(0, EPIANO_DECAY, value, ParamEventKind::Value)], &[]);
    let restored = |saved: &[u8]| {
        let mut fresh = with_file();
        fresh.state_load(saved).unwrap();
        (std::mem::take(&mut *RESTORED.lock().unwrap()), fresh.control_value(EPIANO_DECAY))
    };

    let mut p = with_file();
    start(&mut p, 48_000.0);
    set(&p, 0.25);
    let saved = p.state_save().unwrap().unwrap();
    assert_eq!(restored(&saved), (FILE.to_vec(), Some(0.25)), "前提: ふつうに保存できる");

    // ほかに値の無い物があると答えても、保存した物は残す。
    STATUS.store(lv2_sys::LV2_State_Status_LV2_STATE_ERR_NO_PROPERTY, Ordering::Relaxed);
    let (part, reason) = p.state_save_partial().unwrap();
    assert!(reason.is_none());
    assert_eq!(restored(&part.unwrap()).0, FILE);

    // 保存できた後の失敗と、開いた曲の設定のままの失敗。
    let mut opened = with_file();
    opened.state_load(&saved).unwrap();
    start(&mut opened, 48_000.0);
    STATUS.store(lv2_sys::LV2_State_Status_LV2_STATE_ERR_UNKNOWN, Ordering::Relaxed);
    for (mut p, value) in [(p, 0.5f32), (opened, 0.75)] {
        set(&p, value.into());
        for _ in 0..2 {
            let (saved, reason) = p.state_save_partial().unwrap();
            assert!(reason.is_some(), "失敗は知らせる");
            assert_eq!(restored(&saved.unwrap()), (FILE.to_vec(), Some(value)));
        }
        // sample rate が変わって作り直すときも、同じ物で補い、知らせる。
        let told = not_carried.load(Ordering::Relaxed);
        p.stop_processing();
        p.deactivate();
        start(&mut p, 44_100.0);
        assert_eq!((p.control_value(EPIANO_DECAY), not_carried.load(Ordering::Relaxed) - told), (Some(value), 1));
    }
}

/// 窓からのメッセージを受けた `run` が worker に頼んだ仕事 (ファイルの読み込み) は、応答がプラグインに渡るまで「処理を
/// 待っている編集」。頼み続けるプラグインでも、編集の後に頼んだ分は待たない。
#[test]
fn work_requested_by_an_edit_is_waited_for() {
    use lv2_sys::{LV2_Worker_Interface, LV2_Worker_Respond_Function, LV2_Worker_Respond_Handle, LV2_Worker_Status};
    unsafe extern "C" fn work(
        _: LV2_Handle,
        respond: LV2_Worker_Respond_Function,
        to: LV2_Worker_Respond_Handle,
        size: u32,
        data: *const c_void,
    ) -> LV2_Worker_Status {
        std::thread::sleep(std::time::Duration::from_millis(30));
        unsafe { respond.unwrap()(to, size, data) }
    }
    unsafe extern "C" fn response(handle: LV2_Handle, _: u32, _: *const c_void) -> LV2_Worker_Status {
        unsafe { *handle.cast::<u32>() += 1 };
        0
    }
    static IFACE: LV2_Worker_Interface = LV2_Worker_Interface { work: Some(work), work_response: Some(response), end_run: None };
    let mut answered = 0u32;
    let handle: LV2_Handle = (&raw mut answered).cast();
    let mut worker = Worker::new("test").unwrap();
    let mut rt = worker.bind(&raw const IFACE, handle).unwrap();
    let schedule = unsafe { &*worker.schedule_feature().cast::<lv2_sys::LV2_Worker_Schedule>() };
    // `run()` の 1 回: 仕事を頼み、応答を受け取る。
    let run = |rt: &mut WorkerRt| {
        unsafe { schedule.schedule_work.unwrap()(schedule.handle, 4, (&raw const answered).cast()) };
        rt.after_run(handle);
    };
    run(&mut rt);
    assert!(!worker.has_unfinished_edits(), "編集でない仕事は待たない");
    run(&mut rt);
    rt.note_edits_taken();
    assert!(worker.has_unfinished_edits());
    let started = std::time::Instant::now();
    while worker.has_unfinished_edits() {
        assert!(started.elapsed().as_secs() < 10);
        std::thread::sleep(std::time::Duration::from_millis(5));
        run(&mut rt);
    }
    assert!(unsafe { *handle.cast::<u32>() } >= 2, "編集の頼んだ仕事の応答は渡っている");
    worker.stop();
}

/// 作り直しで戻せなかった設定は、起こし直すときにもう一度戻す。戻せた後は、今の値を保存する。
#[test]
fn a_state_that_could_not_be_restored_is_tried_again_on_revival() {
    let decay = |value| [TimedParamEvent::global(0, EPIANO_DECAY, value, ParamEventKind::Value)];
    let mut before = load(EPIANO, 48_000.0);
    start(&mut before, 48_000.0);
    process(&before, &[], &decay(0.25), &[]);
    let saved = before.state_save().unwrap().unwrap();

    let mut p = load(EPIANO, 48_000.0);
    p.leave_unrestored(&saved);
    assert_eq!(p.state_save().unwrap().unwrap(), saved, "戻せないうちは前の設定を保存する");
    start(&mut p, 48_000.0);
    assert_eq!(p.control_value(EPIANO_DECAY), Some(0.25));
    process(&p, &[], &decay(0.75), &[]);
    let mut again = load(EPIANO, 48_000.0);
    again.state_load(&p.state_save().unwrap().unwrap()).unwrap();
    assert_eq!(again.control_value(EPIANO_DECAY), Some(0.75));
}

/// UI が送った atom のメッセージは、`run` に渡るまで「処理を待っている編集」(渡さないと、保存する設定に入らない)。
#[test]
fn a_message_from_the_ui_waits_for_the_next_run() {
    unsafe extern "C" fn connect(_: LV2_Handle, _: u32, _: *mut c_void) {}
    unsafe extern "C" fn run(_: LV2_Handle, _: u32) {}
    let dir = bundle(&[
        ("manifest.ttl", "<urn:t:p> a lv2:Plugin ; lv2:binary <p.so> ; rdfs:seeAlso <p.ttl> ."),
        (
            "p.ttl",
            "<urn:t:p> doap:name \"T\" ; lv2:port [ a <http://lv2plug.in/ns/ext/atom#AtomPort> , lv2:InputPort ; \
             lv2:index 0 ; lv2:symbol \"i\" ; lv2:name \"i\" ] .",
        ),
    ]);
    let world = Lv2World::of_bundle(dir.path());
    let layout = Arc::new(PortLayout::read(&world, world.find_plugin("urn:t:p", dir.path()).unwrap(), 48_000.0).unwrap());
    let shared = ControlShared::new(&layout);
    let (link, dsp, ring) = UiLink::new(Arc::clone(&layout), Arc::clone(&shared), HostCallbacks::noop(), world.urids.event_transfer);
    let descriptor = LV2_Descriptor {
        URI: c"urn:t:p".as_ptr(),
        instantiate: None,
        connect_port: Some(connect),
        activate: None,
        run: Some(run),
        deactivate: None,
        cleanup: None,
        extension_data: None,
    };
    let inst = RtInstance { descriptor: &raw const descriptor, handle: std::ptr::null_mut() };
    let time = TimeUrids::new(world.urid(), &world.urids);
    let mut half = Lv2AudioHalf::new(inst, None, layout, shared, world.urids, time, Some((dsp, ring)));
    half.on_activate(48_000.0, FRAMES);
    half.set_processing(true);
    assert!(!link.has_unprocessed_atoms());
    link.ui_writes_atom(0, world.urids.atom_object, &[0; 8]);
    assert!(link.has_unprocessed_atoms());
    half.process(FRAMES, &[], &[], &[], &[], &transport()).unwrap();
    assert!(!link.has_unprocessed_atoms());
}

/// 毎回の `run` で `state:StateChanged` を 1 つ出すプラグイン。
struct Notifier {
    out: *mut c_void,
    urids: Urids,
}

unsafe extern "C" fn notifier_connect(handle: LV2_Handle, _port: u32, data: *mut c_void) {
    unsafe { (*handle.cast::<Notifier>()).out = data };
}

unsafe extern "C" fn notifier_run(handle: LV2_Handle, _frames: u32) {
    let me = unsafe { &*handle.cast::<Notifier>() };
    let u = me.urids;
    let object = std::mem::size_of::<LV2_Atom_Object>() as u32;
    // Sequence の本体 (unit, pad) + event の時刻 + Object 全体。
    let words: [u32; 10] = [8 + 8 + object, u.atom_sequence, 0, 0, 0, 0, object - 8, u.atom_object, 0, u.state_changed];
    const { assert!(std::mem::size_of::<LV2_Atom_Sequence>() == 16) };
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), me.out.cast::<u32>(), words.len()) };
}

/// UI が開いている間の `state:StateChanged` は、ユーザーの変更として伝わる (JUCE 製の UI は `write_function` を通さない)。
#[test]
fn a_state_change_the_plugin_announces_while_its_ui_is_open_is_reported() {
    let dir = bundle(&[
        ("manifest.ttl", "<urn:t:p> a lv2:Plugin ; lv2:binary <p.so> ; rdfs:seeAlso <p.ttl> ."),
        (
            "p.ttl",
            "<urn:t:p> doap:name \"T\" ; lv2:port [ a <http://lv2plug.in/ns/ext/atom#AtomPort> , lv2:OutputPort ; \
             lv2:index 0 ; lv2:symbol \"o\" ; lv2:name \"o\" ] .",
        ),
    ]);
    let world = Lv2World::of_bundle(dir.path());
    let layout = Arc::new(PortLayout::read(&world, world.find_plugin("urn:t:p", dir.path()).unwrap(), 48_000.0).unwrap());
    let shared = ControlShared::new(&layout);
    let reports = Arc::new(AtomicU32::new(0));
    let mut callbacks = HostCallbacks::noop();
    let seen = Arc::clone(&reports);
    callbacks.on_state_changed = Arc::new(move || _ = seen.fetch_add(1, Ordering::Relaxed));
    let session = callbacks.editor_session.clone();
    let (link, dsp, ring) = UiLink::new(Arc::clone(&layout), Arc::clone(&shared), callbacks, world.urids.event_transfer);
    let ui_open = Arc::clone(&dsp.ui_open);

    let descriptor = LV2_Descriptor {
        URI: c"urn:t:p".as_ptr(),
        instantiate: None,
        connect_port: Some(notifier_connect),
        activate: None,
        run: Some(notifier_run),
        deactivate: None,
        cleanup: None,
        extension_data: None,
    };
    let mut plugin = Notifier { out: std::ptr::null_mut(), urids: world.urids };
    let inst = RtInstance { descriptor: &raw const descriptor, handle: (&raw mut plugin).cast() };
    let time = TimeUrids::new(world.urid(), &world.urids);
    let mut half = Lv2AudioHalf::new(inst, None, layout, shared, world.urids, time, Some((dsp, ring)));
    half.on_activate(48_000.0, FRAMES);
    half.set_processing(true);
    let mut run_and_look = || {
        half.process(FRAMES, &[], &[], &[], &[], &transport()).unwrap();
        link.report_state_changes();
        reports.load(Ordering::Relaxed)
    };

    let _input = crate::user_edit::lock_input_for_test();
    session.open();
    crate::user_edit::note_mouse_input();
    assert_eq!(run_and_look(), 0, "UI が開く前");
    ui_open.store(true, Ordering::Release);
    assert_eq!(run_and_look(), 1);
}

/// 窓に触ったことが、閉じる前の比較 (daw_gui の `plugin_dirty`) へ届く。
#[test]
fn input_in_the_editor_marks_the_instance_as_touched() {
    let world = Arc::new(Lv2World::load_all().unwrap());
    let format = LoadAudioFormat { sample_rate: 48_000.0, max_frames: FRAMES };
    let callbacks = HostCallbacks::noop();
    let session = callbacks.editor_session.clone();
    let p = Lv2Plugin::load(world, &env_path("DAW01_TEST_LV2_MDA"), EPIANO, format, callbacks).unwrap();
    let _input = crate::user_edit::lock_input_for_test();
    session.open();
    assert_eq!(p.editor_touch(), 0);
    crate::user_edit::note_mouse_input();
    assert_ne!(p.editor_touch(), 0);
}

/// プリセットを集めて読み込むと、書いてあるポートの値になる。
#[test]
fn the_presets_in_the_bundles_are_listed_and_loaded() {
    let world = Lv2World::load_all().unwrap();
    world.find_plugin(EPIANO, &env_path("DAW01_TEST_LV2_MDA")).unwrap();
    let presets = super::scan::presets_in(&world);
    let of_epiano: Vec<_> = presets.iter().filter(|p| p.plugin_id == EPIANO).collect();
    assert!(of_epiano.len() > 1 && of_epiano.iter().all(|p| !p.name.is_empty()), "{of_epiano:?}");
    let sounds: std::collections::HashSet<Vec<u64>> = of_epiano
        .iter()
        .map(|preset| {
            let mut p = load(EPIANO, 48_000.0);
            p.load_preset(&preset.addr).unwrap();
            p.ask_param_values().into_iter().map(|(_, v)| v.to_bits()).collect()
        })
        .collect();
    assert!(sounds.len() > 1, "どれを読んでも同じ値");
}
