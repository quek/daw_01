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

/// 音声入力の並び (それぞれに付ける TTL) と、プラグイン・グループに付ける TTL から読んだ構成。
fn layout(inputs: &[&str], extra: &str) -> (Lv2World, PortLayout) {
    let bundle = tempfile::tempdir().unwrap();
    let port = |i: usize, direction: &str, with: &str| {
        format!("[ a lv2:AudioPort, lv2:{direction}Port ; lv2:index {i} ; lv2:symbol \"p{i}\" ; lv2:name \"p{i}\" {with} ]")
    };
    let mut ports: Vec<_> = inputs.iter().enumerate().map(|(i, with)| port(i, "Input", with)).collect();
    ports.push(port(inputs.len(), "Output", ""));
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
    layout(&[main, main, side, side], &format!("<{URI}> pg:mainInput <urn:test:in1> ."))
}

#[test]
fn inputs_outside_the_main_group_are_side_chains() {
    let read = |inputs: &[&str], extra: &str| {
        let (_, l) = layout(inputs, extra);
        (l.main_in, l.aux_in)
    };
    let (_, juce) = juce_like();
    assert_eq!((juce.main_in, juce.aux_in), (vec![0, 1], vec![vec![2, 3]]));
    let (a, b, c) = ("; pg:group <urn:test:a>", "; pg:group <urn:test:b>", "; pg:group <urn:test:c>");
    let main = format!("<{URI}> pg:mainInput <urn:test:b> .");
    assert_eq!(read(&[a, b, "", c, a], &main), (vec![1, 2], vec![vec![0, 4], vec![3]]), "グループごとに 1 つ");
    assert_eq!(read(&[a, b], ""), (vec![0, 1], vec![]), "主な入力が分からなければ、全部が主な入力");
    assert_eq!(read(&[a, b], "<urn:test:b> pg:sideChainOf <urn:test:a> ."), (vec![0], vec![vec![1]]));
    assert_eq!(read(&["", "; pg:sideChainOf <urn:test:a>"], ""), (vec![0], vec![vec![1]]));
    let marked = "; lv2:portProperty lv2:isSideChain";
    assert_eq!(read(&["", "", marked, marked], ""), (vec![0, 1], vec![vec![2, 3]]));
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

/// 副入力へ繋いだ音は、2 つ目のグループのポートに届く。
#[test]
fn a_side_chain_reaches_the_second_group() {
    let (world, layout) = juce_like();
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
    let (layout, shared) = (Arc::new(layout.clone()), ControlShared::new(&layout));
    let time_urids = TimeUrids::new(world.urid(), &world.urids);
    let mut half = Lv2AudioHalf::new(inst, None, layout, shared, world.urids, time_urids, None);
    half.on_activate(48_000.0, FRAMES);
    half.set_processing(true);
    let block = |v: f32| [v; FRAMES as usize];
    let (l, r, sl, sr) = (block(0.1), block(0.2), block(0.3), block(0.4));
    let aux = AuxInputBuf { active: true, l: &sl, r: &sr };
    half.process(FRAMES, &[], &[], &[&l, &r], &[aux], &stopped()).unwrap();
    assert_eq!(HEARD.take(), [0.1, 0.2, 0.3, 0.4]);
}
