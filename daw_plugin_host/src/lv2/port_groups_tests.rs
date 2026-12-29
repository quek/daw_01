//! 音声ポートのグループの読み方を、TTL だけの小さなプラグインと、自作の `run` で確かめる。

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Arc;

use lv2_sys::{LV2_Descriptor, LV2_Handle};

use super::audio::{ControlShared, Lv2AudioHalf, RtInstance};
use super::ports::PortLayout;
use super::time::TimeUrids;
use super::world::Lv2World;
use crate::plugin_instance::{AudioProcessorHalf, AuxInputBuf};
use crate::vst3_plugin_tests::stopped;

const URI: &str = "urn:test:groups";
const FRAMES: u32 = 64;

/// 音声の入力・出力の並び (それぞれに付ける TTL) と、プラグイン・グループに付ける TTL から読んだ構成。
fn layout(inputs: &[&str], outputs: &[&str], extra: &str) -> (Lv2World, PortLayout) {
    let bundle = tempfile::tempdir().unwrap();
    let port = |i: usize, direction: &str, with: &str| {
        format!("[ a lv2:AudioPort, lv2:{direction}Port ; lv2:index {i} ; lv2:symbol \"p{i}\" ; lv2:name \"p{i}\" {with} ]")
    };
    let ports = inputs.iter().map(|with| ("Input", with)).chain(outputs.iter().map(|with| ("Output", with)));
    let ports: Vec<_> = ports.enumerate().map(|(i, (direction, with))| port(i, direction, with)).collect();
    let ttl = format!(
        "@prefix lv2: <http://lv2plug.in/ns/lv2core#> . @prefix pg: <http://lv2plug.in/ns/ext/port-groups#> .
         @prefix doap: <http://usefulinc.com/ns/doap#> .
         <{URI}> a lv2:Plugin ; doap:name \"Groups\" ; lv2:binary <none.so> ; lv2:port {} .\n{extra}",
        ports.join(" , ")
    );
    std::fs::write(bundle.path().join("manifest.ttl"), ttl).unwrap();
    let world = Lv2World::of_bundle(bundle.path());
    let layout = PortLayout::read(&world, world.find_plugin(URI, bundle.path()).unwrap(), 48_000.0).unwrap();
    (world, layout)
}

/// JUCE の書き出し: `isSideChain` も `sideChainOf` も書かず、`mainInput` とグループだけで分ける。
fn juce_like() -> (Lv2World, PortLayout) {
    let (main, side) = ("; pg:group <urn:test:in1>", "; pg:group <urn:test:in2>");
    layout(&[main, main, side, side], &[""], &format!("<{URI}> pg:mainInput <urn:test:in1> ."))
}

#[test]
fn inputs_outside_the_main_group_are_side_chains() {
    let read = |inputs: &[&str], extra: &str| {
        let (_, l) = layout(inputs, &[""], extra);
        (l.main_in, l.aux_in)
    };
    let (_, juce) = juce_like();
    assert_eq!((juce.main_in, juce.aux_in), (vec![0, 1], vec![vec![2, 3]]));
    let (a, b, c) = ("; pg:group <urn:test:a>", "; pg:group <urn:test:b>", "; pg:group <urn:test:c>");
    let main = format!("<{URI}> pg:mainInput <urn:test:b> .");
    assert_eq!(read(&[a, b, "", c, a], &main), (vec![1, 2], vec![vec![0, 4], vec![3]]), "グループごとに 1 つ");
    let main = format!("<{URI}> pg:mainInput <urn:test:a> .");
    assert_eq!(read(&[a, b], &main), (vec![0, 1], vec![]), "左右を別々のグループで名乗る (LSP の Phase Detector)");
    assert_eq!(read(&[a, b, c], &main), (vec![0, 1], vec![vec![2]]), "main は 2 本まで");
    assert_eq!(read(&[a, b, b], &main), (vec![0], vec![vec![1, 2]]));
    let marked_b = format!("{main} <urn:test:b> pg:sideChainOf <urn:test:a> .");
    assert_eq!(read(&[a, b], &marked_b), (vec![0], vec![vec![1]]), "副入力と名乗っている");
    assert_eq!(read(&[a, b], ""), (vec![0, 1], vec![]), "主な入力が分からなければ、全部が主な入力");
    assert_eq!(read(&[a, b], "<urn:test:b> pg:sideChainOf <urn:test:a> ."), (vec![0], vec![vec![1]]));
    assert_eq!(read(&["", "; pg:sideChainOf <urn:test:a>"], ""), (vec![0], vec![vec![1]]));
    let marked = "; lv2:portProperty lv2:isSideChain";
    assert_eq!(read(&["", "", marked, marked], ""), (vec![0, 1], vec![vec![2, 3]]));
}

#[test]
fn outputs_outside_the_main_group_are_parallel_outs() {
    let read = |outputs: &[&str], extra: &str| {
        let (_, l) = layout(&[], outputs, extra);
        (l.main_out, l.aux_out)
    };
    let (_, analyzer) = layout(&[""], &[], "");
    assert_eq!((analyzer.main_out, analyzer.aux_out), (vec![], vec![]));
    let (a, b) = ("; pg:group <urn:test:a>", "; pg:group <urn:test:b>");
    let main = format!("<{URI}> pg:mainOutput <urn:test:b> .");
    assert_eq!(read(&["", ""], ""), (vec![0, 1], vec![]));
    assert_eq!(read(&["", "", "", "", ""], ""), (vec![0, 1], vec![vec![2, 3], vec![4]]), "グループが無ければ 2 本ずつ");
    assert_eq!(read(&[a, b, "", a, b, "", ""], &main), (vec![1, 4], vec![vec![0, 3], vec![2, 5], vec![6]]));
    assert_eq!(read(&[a, b], &main), (vec![1, 0], vec![]), "左右を別々のグループで名乗る (LSP の Phase Detector)");
    let c = "; pg:group <urn:test:c>";
    assert_eq!(read(&[a, b, c], &main), (vec![1], vec![vec![0], vec![2]]), "帯域に分ける物 (LSP の Crossover Mono)");
    assert_eq!(read(&[a, a, a, b], ""), (vec![0, 1, 2], vec![vec![3]]), "名乗らなければ、先頭の出力のグループが主な出力");
}

thread_local! {
    /// 繋がれたポートと、`run` で入力ポートの先頭に見えた値。
    static PORTS: RefCell<[*mut f32; 5]> = const { RefCell::new([std::ptr::null_mut(); 5]) };
    static HEARD: RefCell<[f32; 4]> = const { RefCell::new([0.0; 4]) };
}

unsafe extern "C" fn connect(_: LV2_Handle, port: u32, to: *mut c_void) {
    PORTS.with_borrow_mut(|p| p[port as usize] = to.cast());
}

unsafe extern "C" fn run(_: LV2_Handle, frames: u32) {
    if frames > 0 {
        let ports = PORTS.with_borrow(|p| *p);
        HEARD.set(std::array::from_fn(|i| unsafe { *ports[i] }));
    }
}

/// ポート n に 0.1 × (n + 1) を出す。
unsafe extern "C" fn run_outputs(_: LV2_Handle, frames: u32) {
    for (i, port) in PORTS.with_borrow(|p| *p).into_iter().enumerate() {
        unsafe { std::slice::from_raw_parts_mut(port, frames as usize) }.fill(0.1 * (i + 1) as f32);
    }
}

type Run = unsafe extern "C" fn(LV2_Handle, u32);

/// `run` を、動かせるようにした audio half。`body` はそれを使う。
fn with_half(world: &Lv2World, layout: PortLayout, run: Run, body: impl FnOnce(&mut Lv2AudioHalf)) {
    let descriptor = LV2_Descriptor {
        URI: c"urn:test:groups".as_ptr(),
        instantiate: None,
        connect_port: Some(connect),
        activate: None,
        run: Some(run),
        deactivate: None,
        cleanup: None,
        extension_data: None,
    };
    let inst = RtInstance { descriptor: &raw const descriptor, handle: std::ptr::null_mut() };
    let shared = ControlShared::new(&layout);
    let time_urids = TimeUrids::new(world.urid(), &world.urids);
    let mut half = Lv2AudioHalf::new(inst, None, Arc::new(layout), shared, world.urids, time_urids, None);
    half.on_activate(48_000.0, FRAMES);
    half.set_processing(true);
    body(&mut half);
}

/// 副入力へ繋いだ音は、2 つ目のグループのポートに届く。
#[test]
fn a_side_chain_reaches_the_second_group() {
    let (world, layout) = juce_like();
    with_half(&world, layout, run, |half| {
        let block = |v: f32| [v; FRAMES as usize];
        let (l, r, sl, sr) = (block(0.1), block(0.2), block(0.3), block(0.4));
        let aux = AuxInputBuf { active: true, l: &sl, r: &sr };
        half.process(FRAMES, &[], &[], &[&l, &r], &[aux], &stopped()).unwrap();
    });
    assert_eq!(HEARD.take(), [0.1, 0.2, 0.3, 0.4]);
}

/// 3 本目以降の出力は、パラアウトの口に出る。1 本だけの口は、左右とも同じ音。
#[test]
fn later_outputs_come_out_of_the_parallel_outs() {
    let (world, layout) = layout(&[], &[""; 5], "");
    let mut pd = Box::new(common::process_data::ProcessData::empty());
    with_half(&world, layout, run_outputs, |half| {
        half.process(FRAMES, &[], &[], &[], &[], &stopped()).unwrap();
        crate::process_server::write_audio(&mut pd, half, FRAMES as usize);
    });
    let last = FRAMES as usize - 1;
    let out = |port: usize| pd.buffer_aux_out[port].each_ref().map(|ch| ch[last]);
    assert_eq!([out(0), out(1), out(2)], [[0.1, 0.2], [0.3, 0.4], [0.5, 0.5]]);
    assert_eq!(pd.aux_out_active[..4], [1, 1, 1, 0]);
}
