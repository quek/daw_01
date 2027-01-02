//! 実物の Surge XT (CLAP / VST3 / LV2、`nix develop` が `DAW01_TEST_CLAP_SURGE` で渡す) で、保存した音色の param に変調を
//! 掛けて外すと、既定値ではなく保存した値に戻ることを確かめる。

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::clap_plugin::ClapPlugin;
use crate::lv2::{Lv2Plugin, Lv2World};
use crate::module_cache::ModuleCache;
use crate::plugin_instance::{
    HostCallbacks, LoadAudioFormat, LoadedPlugin, NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent, TransportContext,
};
use crate::vst3_plugin::Vst3Plugin;

const FRAMES: u32 = 512;

/// 本番の main thread は 1 本。別々の thread から同時に作ると、JUCE が message thread のロックを取り合って固まる。
static MAIN_THREAD: Mutex<()> = Mutex::new(());

fn main_thread() -> MutexGuard<'static, ()> {
    MAIN_THREAD.lock().unwrap_or_else(PoisonError::into_inner)
}

fn clap_path() -> PathBuf {
    PathBuf::from(std::env::var_os("DAW01_TEST_CLAP_SURGE").expect("`nix develop` の中で回す (flake.nix が渡す)"))
}

fn vst3_path() -> PathBuf {
    clap_path().parent().unwrap().with_file_name("vst3").join("Surge XT.vst3")
}

fn transport() -> TransportContext {
    TransportContext {
        bpm: 120.0,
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

fn process(p: &impl LoadedPlugin, events: &[TimedParamEvent]) {
    let _ = render(p, &[], events);
}

/// 1 block 鳴らして、左の出力のピーク。
fn render(p: &impl LoadedPlugin, notes: &[TimedNoteEvent], events: &[TimedParamEvent]) -> f32 {
    let silence = [0.0; FRAMES as usize];
    // テストの中は registry に出していない = 排他。
    let half = p.audio_half();
    let audio = unsafe { half.get() };
    audio.process(FRAMES, notes, events, &[&silence, &silence], &[], &transport()).unwrap();
    audio.output_buffer(0).unwrap()[..FRAMES as usize].iter().fold(0.0, |m, v| m.max(v.abs()))
}

fn saved_value_survives_modulation<P: LoadedPlugin>(load: impl Fn() -> P, now: impl Fn(&P, u32) -> Option<f64>) {
    let start = |p: &mut P| {
        p.activate(48_000.0, 32, FRAMES).unwrap();
        p.start_processing().unwrap();
    };
    let stop = |p: &mut P| {
        p.stop_processing();
        p.deactivate();
    };
    let mut a = load();
    let param = a.enumerate_params().into_iter().find(|p| p.name.ends_with("Volume")).expect("Volume の param");
    let range = param.max_value - param.min_value;
    // 既定値から離れた値。
    let from = |x: f64| param.min_value + x * range;
    let value = if param.default_value > from(0.5) { from(0.25) } else { from(0.75) };
    start(&mut a);
    process(&a, &[TimedParamEvent::global(0, param.id, value, ParamEventKind::Value)]);
    stop(&mut a);
    let state = a.state_save().unwrap().unwrap();

    let near = |v: Option<f64>| (v.unwrap() - value).abs() < 0.01 * range;
    let mut b = load();
    b.state_load(&state).unwrap();
    // ホストは読み込みの後に聞き直す。
    b.ask_param_values();
    assert!(near(now(&b, param.id)), "{}: 読み込んだ値 {:?}、保存した値 {value}", param.name, now(&b, param.id));
    start(&mut b);
    for _ in 0..4 {
        process(&b, &[TimedParamEvent::global(0, param.id, 0.2, ParamEventKind::Mod)]);
    }
    process(&b, &[]);
    process(&b, &[]);
    stop(&mut b);
    // 発音側の値は、保存して別のインスタンスで読む。
    let mut c = load();
    c.state_load(&b.state_save().unwrap().unwrap()).unwrap();
    assert!(near(now(&c, param.id)), "{}: 変調を外した後 {:?}、保存した値 {value}", param.name, now(&c, param.id));
}

#[test]
fn modulation_returns_to_the_saved_value() {
    let _main = main_thread();
    let (clap, vst3) = (clap_path(), vst3_path());
    let mut modules = ModuleCache::default();
    let module = modules.clap(&clap).unwrap();
    saved_value_survives_modulation(
        || ClapPlugin::load(module.clone(), &clap, "", HostCallbacks::noop()).unwrap(),
        ClapPlugin::param_now,
    );
    let module = modules.vst3(&vst3).unwrap();
    saved_value_survives_modulation(
        || Vst3Plugin::load(module.clone(), &vst3, "", HostCallbacks::noop()).unwrap(),
        Vst3Plugin::param_now,
    );
}

/// VST3 の画面側 (controller) が automation の値に付いてくる (付いてこないと、エディタのつまみが止まって見える)。
#[test]
fn vst3_controller_follows_automation() {
    let _main = main_thread();
    let path = vst3_path();
    let mut p = Vst3Plugin::load(ModuleCache::default().vst3(&path).unwrap(), &path, "", HostCallbacks::noop()).unwrap();
    p.activate(48_000.0, 32, FRAMES).unwrap();
    p.start_processing().unwrap();
    let param = p.enumerate_params().into_iter().find(|p| p.name.ends_with("Volume")).expect("Volume の param");
    for value in [0.25, 0.75] {
        process(&p, &[TimedParamEvent::global(0, param.id, value, ParamEventKind::Value)]);
        p.idle();
        let now = p.param_now(param.id).unwrap();
        assert!((now - value).abs() < 0.01, "{}: 送った値 {value}、画面側 {now}", param.name);
    }
}

/// 押さえたままの声が、初期化の後に鳴らない。Surge XT は deactivate → activate でも `reset()` でも声を消さない。
#[test]
fn a_held_note_is_silent_after_the_plugin_is_restored() {
    let _main = main_thread();
    fn check(mut p: impl LoadedPlugin) {
        p.activate(48_000.0, 32, FRAMES).unwrap();
        p.start_processing().unwrap();
        let on = NoteTransition::On { note_id: 1, key: 60, velocity: 1.0 };
        let _ = render(&p, &[TimedNoteEvent { time: 0, event: on }], &[]);
        let held = (0..40).map(|_| render(&p, &[], &[])).fold(0.0, f32::max);
        assert!(held > 0.01, "前提: 鳴っている ({held})");
        // SAFETY: registry に出していない = 排他。
        unsafe { crate::clean_state::restore(&mut p, 48_000.0, FRAMES, transport(), crate::clean_state::RING_OUT_BUDGET) }.unwrap();
        let left = (0..100).map(|_| render(&p, &[], &[])).fold(0.0, f32::max);
        assert!(left < 1e-5, "残っている音 {left}");
    }
    let (clap, vst3) = (clap_path(), vst3_path());
    let mut modules = ModuleCache::default();
    check(ClapPlugin::load(modules.clap(&clap).unwrap(), &clap, "", HostCallbacks::noop()).unwrap());
    check(Vst3Plugin::load(modules.vst3(&vst3).unwrap(), &vst3, "", HostCallbacks::noop()).unwrap());
}

/// LV2 の param (`patch:writable`) を動かすと、音が変わる。TTL の既定値と同じ値でも届く (Surge の音量は既定 0 と書いてあって、鳴る)。開き直した後も値が分かり、変調はその値から掛かる。
#[test]
fn an_lv2_property_moves_the_sound_and_is_known_after_reopening() {
    let _main = main_thread();
    let bundle = clap_path().parent().unwrap().with_file_name("lv2").join("Surge XT.lv2");
    let world = std::sync::Arc::new(Lv2World::load_all().unwrap());
    let format = LoadAudioFormat { sample_rate: 48_000.0, max_frames: FRAMES };
    let load = || Lv2Plugin::load(world.clone(), &bundle, "https://surge-synthesizer.github.io/lv2/surge-xt", format, HostCallbacks::noop()).unwrap();
    let start = |p: &mut Lv2Plugin| {
        p.activate(48_000.0, 32, FRAMES).unwrap();
        p.start_processing().unwrap();
        let on = NoteTransition::On { note_id: 1, key: 60, velocity: 1.0 };
        render(p, &[TimedNoteEvent { time: 0, event: on }], &[]);
    };
    // 前の値の響きが抜けてからのピーク。
    let peak = |p: &Lv2Plugin, event: Option<TimedParamEvent>| {
        let event = event.as_slice();
        (0..40).map(|_| render(p, &[], event)).skip(20).fold(0.0, f32::max)
    };
    let mut a = load();
    let volume = a.enumerate_params().into_iter().find(|p| p.name == "Global Volume").expect("Global Volume").id;
    start(&mut a);
    let loud = peak(&a, None);
    assert!(loud > 0.01, "前提: 鳴っている");
    // 音量 0 は無音でなく -48 dB。
    let floor = loud / 100.0;
    let quiet = peak(&a, Some(TimedParamEvent::global(0, volume, 0.0, ParamEventKind::Value)));
    assert!(quiet < floor, "音量 0 で鳴っている ({quiet})");
    let state = a.state_save().unwrap().unwrap();

    let mut b = load();
    b.state_load(&state).unwrap();
    assert!(b.ask_param_values().contains(&(volume, 0.0)));
    start(&mut b);
    let quiet = peak(&b, None);
    assert!(quiet < floor, "開き直して鳴っている ({quiet})");
    let up = peak(&b, Some(TimedParamEvent::global(0, volume, 0.8, ParamEventKind::Mod)));
    assert!(up > floor * 10.0, "変調が届かない ({up})");
    let quiet = peak(&b, None);
    assert!(quiet < floor, "変調を外しても鳴っている ({quiet})");
}

/// 挿した直後の LV2 の値とみなす物 (TTL の既定値) が、本当の値: それを送っても、プラグインの状態は変わらない。
#[test]
fn an_lv2_starts_from_the_values_its_description_tells() {
    let _main = main_thread();
    let bundle = clap_path().parent().unwrap().with_file_name("lv2").join("Surge XT Effects.lv2");
    let world = std::sync::Arc::new(Lv2World::load_all().unwrap());
    let format = LoadAudioFormat { sample_rate: 48_000.0, max_frames: FRAMES };
    let uri = "https://surge-synth-team.org//plugins/Surge_XT_Effects";
    // TTL の小数は 6 桁に丸めてあるので、丸めずに書ける値だけを見る。
    let exact = |values: Vec<(u32, f64)>| values.into_iter().filter(|(_, v)| (v * 32.0).fract() == 0.0).collect::<Vec<_>>();
    let state_after = |change: &dyn Fn(f64) -> Option<f64>| {
        let mut p = Lv2Plugin::load(world.clone(), &bundle, uri, format, HostCallbacks::noop()).unwrap();
        p.activate(48_000.0, 32, FRAMES).unwrap();
        p.start_processing().unwrap();
        let values = exact(p.ask_param_values());
        assert!(values.iter().filter(|(_, v)| *v == 0.5).count() == 4 && values.len() > 50, "{values:?}");
        for (id, value) in values {
            if let Some(value) = change(value) {
                process(&p, &[TimedParamEvent::global(0, id, value, ParamEventKind::Value)]);
            }
        }
        process(&p, &[]);
        // プラグイン自身の状態だけ (後ろは、こちらの控え)。
        let state = String::from_utf8(p.state_save().unwrap().unwrap()).unwrap();
        state.split("StateString> \"").nth(1).unwrap().split('"').next().unwrap().to_owned()
    };
    let untouched = state_after(&|_| None);
    assert_eq!(state_after(&Some), untouched);
    assert_ne!(state_after(&|v| Some(if v == 0.5 { 0.6 } else { v })), untouched, "前提: 送った値は届く");
}

/// Surge XT の持つプリセットを集めて読み込むと、そのプリセットの設定になる。中から 2 つ。
#[test]
fn the_plugins_own_presets_are_listed_and_loaded() {
    let _main = main_thread();
    let clap = clap_path();
    let file = crate::scan_worker::Candidate { format: common::plugin_format::PluginFormat::Clap, file: clap.clone(), path: clap.clone() };
    let presets = crate::preset_scan::read_file(&file).unwrap();
    let mut modules = ModuleCache::default();
    let load = |modules: &mut ModuleCache| ClapPlugin::load(modules.clap(&clap).unwrap(), &clap, "", HostCallbacks::noop()).unwrap();
    let id = "org.surge-synth-team.surge-xt";
    let of_surge: Vec<_> = presets.iter().filter(|p| p.plugin_id == id).collect();
    assert!(of_surge.len() > 500, "{}", of_surge.len());
    let untouched = load(&mut modules).state_save().unwrap().unwrap();
    for preset in [of_surge[0], of_surge[of_surge.len() / 2]] {
        assert!(!preset.name.is_empty() && !preset.folder.is_empty(), "{preset:?}");
        let mut p = load(&mut modules);
        p.load_preset(&preset.addr).unwrap();
        let state = p.state_save().unwrap().unwrap();
        assert!(state != untouched, "設定が変わらない: {preset:?}");
        let has_name = state.windows(preset.name.len()).any(|w| w == preset.name.as_bytes());
        assert!(has_name, "別の音が入っている: {preset:?}");
    }
}

/// VST3 の `.vstpreset` を決まった場所から見つけて読み込むと、中の設定になる。
#[test]
fn a_vst3_preset_file_is_found_and_loaded() {
    let _main = main_thread();
    let path = vst3_path();
    let module = ModuleCache::default().vst3(&path).unwrap();
    let load = || Vst3Plugin::load(module.clone(), &path, "", HostCallbacks::noop()).unwrap();
    let mut a = load();
    a.activate(48_000.0, 32, FRAMES).unwrap();
    a.start_processing().unwrap();
    let param = a.enumerate_params().into_iter().find(|p| p.name.ends_with("Volume")).expect("Volume の param");
    process(&a, &[TimedParamEvent::global(0, param.id, 0.25, ParamEventKind::Value)]);
    let sound = a.state_save().unwrap().unwrap();

    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("Maker/Synth/Basses");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Low.vstpreset"), crate::vst3_preset::tests::file(a.id(), &[(b"Comp", &sound)])).unwrap();
    std::fs::write(folder.join("broken.vstpreset"), "not a preset").unwrap();
    let found = crate::preset_scan::vst3_presets(root.path());
    let [preset] = &found[..] else { panic!("{found:?}") };
    assert_eq!((&*preset.plugin_id, &*preset.name, &preset.folder[..]), (a.id(), "Low", &["Basses".to_string()][..]));

    let mut b = load();
    b.load_preset(&preset.addr).unwrap();
    let now = b.param_now(param.id).unwrap();
    assert!((now - 0.25).abs() < 0.01, "{now}");
}
