//! 実物の Surge XT (CLAP / VST3、`nix develop` が `DAW01_TEST_CLAP_SURGE` で渡す) で、保存した音色の param に変調を
//! 掛けて外すと、既定値ではなく保存した値に戻ることを確かめる。

use std::path::PathBuf;

use crate::clap_plugin::ClapPlugin;
use crate::module_cache::ModuleCache;
use crate::plugin_instance::{HostCallbacks, LoadedPlugin, ParamEventKind, TimedParamEvent, TransportContext};
use crate::vst3_plugin::Vst3Plugin;

const FRAMES: u32 = 512;

fn clap_path() -> PathBuf {
    PathBuf::from(std::env::var_os("DAW01_TEST_CLAP_SURGE").expect("`nix develop` の中で回す (flake.nix が渡す)"))
}

fn vst3_path() -> PathBuf {
    clap_path().parent().unwrap().with_file_name("vst3").join("Surge XT.vst3")
}

fn process(p: &impl LoadedPlugin, events: &[TimedParamEvent]) {
    let transport = TransportContext {
        bpm: 120.0,
        sample_rate: 48_000,
        song_pos_beats: 0.0,
        tsig_num: 4,
        tsig_denom: 4,
        is_playing: true,
        is_looping: false,
        loop_start_beats: 0.0,
        loop_end_beats: 0.0,
        row: common::process_data::RowTransport::default(),
        pin_to_song: false,
    };
    let silence = [0.0; FRAMES as usize];
    // テストの中は registry に出していない = 排他。
    let half = p.audio_half();
    unsafe { half.get() }.process(FRAMES, &[], events, &[&silence, &silence], &[], &transport).unwrap();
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
