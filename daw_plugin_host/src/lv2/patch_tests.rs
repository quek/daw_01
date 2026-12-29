//! `patch:writable` の param を、本番と同じ経路 (`Lv2Plugin::load` → `state_load` → `activate` → `process` → `idle`) で確かめる。
//! 実体は mda の物を借り、`run` は、受けた atom を控えて、頼んだ atom を出すだけの物に替える。

use std::cell::{Cell, RefCell};
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lv2_sys::{LV2_Handle, LV2_State_Interface};

use super::world::Urids;
use super::{Lv2Plugin, Lv2World};
use crate::host_notify::Rescan;
use crate::plugin_instance::{
    HostCallbacks, LoadAudioFormat, LoadedPlugin as _, NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent,
};
use crate::vst3_plugin_tests::stopped;

const URI: &str = "http://drobilla.net/plugins/mda/Ambience";
const FRAMES: u32 = 64;
const CUTOFF: &str = "a lv2:Parameter ; rdfs:label \"Cutoff\" ; rdfs:range atom:Float ; lv2:default 20 ; lv2:minimum 0 ; lv2:maximum 100";

type Event = (u32, Vec<u8>);

thread_local! {
    static PORTS: Cell<[*mut c_void; 3]> = const { Cell::new([std::ptr::null_mut(); 3]) };
    /// `run` が受けた event の (型, 本体)。
    static HEARD: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    /// 次の `run` が出す event。
    static SAYS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static SEQUENCE: Cell<u32> = const { Cell::new(0) };
}

unsafe extern "C" fn connect(_: LV2_Handle, port: u32, to: *mut c_void) {
    let mut ports = PORTS.get();
    ports[port as usize] = to;
    PORTS.set(ports);
}

unsafe extern "C" fn run(_: LV2_Handle, _: u32) {
    let [input, output, _] = PORTS.get().map(<*mut c_void>::cast::<u8>);
    let word = |at: usize| unsafe { input.add(at).cast::<u32>().read() };
    let (end, mut at) = (8 + word(0) as usize, 16);
    while at < end {
        let (size, ty) = (word(at + 8) as usize, word(at + 12));
        let body = unsafe { std::slice::from_raw_parts(input.add(at + 16), size) }.to_vec();
        HEARD.with_borrow_mut(|h| h.push((ty, body)));
        at += (16 + size).next_multiple_of(8);
    }
    let mut out = vec![0u8; 8];
    for (ty, body) in SAYS.take() {
        out.extend([0; 8]);
        out.extend([body.len() as u32, ty].map(u32::to_ne_bytes).concat());
        out.extend(&body);
        out.resize(out.len().next_multiple_of(8), 0);
    }
    let head = [out.len() as u32, SEQUENCE.get()].map(u32::to_ne_bytes).concat();
    unsafe {
        output.copy_from_nonoverlapping(head.as_ptr(), 8);
        output.add(8).copy_from_nonoverlapping(out.as_ptr(), out.len());
    }
}

/// state を持つが、中身は無いプラグイン。
unsafe extern "C" fn stateful(_: *const c_char) -> *const c_void {
    static STATE: LV2_State_Interface = LV2_State_Interface { save: None, restore: None };
    (&raw const STATE).cast()
}

unsafe extern "C" fn stateless(_: *const c_char) -> *const c_void {
    std::ptr::null()
}

#[derive(Default)]
struct Told {
    by_hand: Mutex<Vec<(u32, f64)>>,
    rescans: Mutex<Vec<Rescan>>,
}

struct Bench {
    plugin: Lv2Plugin,
    told: Arc<Told>,
    /// 開いているエディタの窓。
    window: Arc<AtomicU64>,
    u: Urids,
}

impl Bench {
    /// `props` = property の (名前, 記述)。
    fn new(props: &[(&str, &str)], keeps_state: bool) -> Self {
        let bundle = tempfile::tempdir().unwrap();
        let mda = std::env::var("DAW01_TEST_LV2_MDA").expect("DAW01_TEST_LV2_MDA が無い — `nix develop` の中で回す");
        let port = "a atom:AtomPort ; atom:bufferType atom:Sequence ; atom:supports patch:Message , midi:MidiEvent";
        let writable: Vec<_> = props.iter().map(|(name, _)| format!("<urn:p:{name}>")).collect();
        let described: String = props.iter().map(|(name, d)| format!("<urn:p:{name}> {d} .\n")).collect();
        let ttl = format!(
            "@prefix lv2: <http://lv2plug.in/ns/lv2core#> . @prefix atom: <http://lv2plug.in/ns/ext/atom#> .
             @prefix patch: <http://lv2plug.in/ns/ext/patch#> . @prefix midi: <http://lv2plug.in/ns/ext/midi#> .
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . @prefix ui: <http://lv2plug.in/ns/extensions/ui#> .
             @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> . @prefix doap: <http://usefulinc.com/ns/doap#> .
             <{URI}> a lv2:Plugin ; doap:name \"P\" ; lv2:binary <file://{mda}/Ambience.so> ; ui:ui <urn:t:ui> ;
                patch:writable {} ; lv2:port
                [ a lv2:InputPort ; {port} ; lv2:index 0 ; lv2:symbol \"in\" ; lv2:name \"in\" ] ,
                [ a lv2:OutputPort ; {port} ; lv2:index 1 ; lv2:symbol \"out\" ; lv2:name \"out\" ] ,
                [ a lv2:InputPort , lv2:ControlPort ; lv2:index 2 ; lv2:symbol \"gain\" ; lv2:name \"Gain\" ] .
             <urn:t:ui> a ui:X11UI ; lv2:binary <ui.so> .
             {described}",
            writable.join(" , ")
        );
        std::fs::write(bundle.path().join("manifest.ttl"), ttl).unwrap();
        let world = Arc::new(Lv2World::of_bundle(bundle.path()));
        let told = Arc::new(Told::default());
        let (hand, rescan) = (Arc::clone(&told), Arc::clone(&told));
        let callbacks = HostCallbacks {
            on_param_value: Arc::new(move |id, value| hand.by_hand.lock().unwrap().push((id, value))),
            on_params_rescan: Arc::new(move |what| rescan.rescans.lock().unwrap().push(what)),
            ..HostCallbacks::noop()
        };
        let window = Arc::clone(&callbacks.editor_window_id);
        let format = LoadAudioFormat { sample_rate: 48_000.0, max_frames: FRAMES };
        let plugin = Lv2Plugin::load(world, bundle.path(), URI, format, callbacks).unwrap();
        plugin.replace_extension_data(if keeps_state { stateful } else { stateless });
        plugin.replace_run(connect, run);
        let u = plugin.urids();
        SEQUENCE.set(u.atom_sequence);
        Self { plugin, told, window, u }
    }

    fn start(&mut self) {
        self.plugin.activate(48_000.0, FRAMES, FRAMES).unwrap();
        self.plugin.start_processing().unwrap();
        HEARD.take();
    }

    fn id(&self, name: &str) -> u32 {
        self.plugin.param_keys().iter().find(|k| k.1 == format!("urn:p:{name}")).expect("property の番号").0
    }

    /// 1 buffer 回し、プラグインが `patch:Set` で受けた (URID, 値) を返す。
    fn process(&self, params: &[(u32, f64, ParamEventKind)], notes: &[TimedNoteEvent]) -> Vec<(u32, f32)> {
        let params: Vec<_> = params.iter().map(|&(id, v, kind)| TimedParamEvent::global(0, id, v, kind)).collect();
        HEARD.take();
        let half = self.plugin.audio_half();
        unsafe { half.get() }.process(FRAMES, notes, &params, &[], &[], &stopped()).unwrap();
        let mut sets = Vec::new();
        HEARD.with_borrow(|heard| {
            for (_, body) in heard.iter().filter(|(ty, _)| *ty == self.u.atom_object) {
                super::patch::for_each_value(&self.u, body, |urid, value| sets.push((urid, value)));
            }
        });
        sets
    }

    fn urid(&self, name: &str) -> u32 {
        self.plugin.world_urid().map(&CString::new(format!("urn:p:{name}")).unwrap())
    }

    /// `patch:Set` の本体 (プラグイン・窓の作る物。値の atom の後ろに余りを付けない)。
    fn set(&self, name: &str, value: f32) -> Vec<u8> {
        let u = &self.u;
        let words = [0, u.patch_set, u.patch_property, 0, 4, u.atom_urid, self.urid(name), 0, u.patch_value, 0, 4, u.atom_float];
        [words.map(u32::to_ne_bytes).concat(), value.to_ne_bytes().to_vec()].concat()
    }

    fn plugin_says(&self, name: &str, value: f32) {
        SAYS.with_borrow_mut(|s| s.push((self.u.atom_object, self.set(name, value))));
    }

    fn value(&self, name: &str) -> Option<f64> {
        let id = self.id(name);
        self.plugin.ask_param_values().into_iter().find(|v| v.0 == id).map(|v| v.1)
    }
}

use ParamEventKind::{Mod, Value};

#[test]
fn numeric_properties_are_listed_and_the_rest_is_not() {
    let b = Bench::new(
        &[
            ("cutoff", CUTOFF),
            ("mode", "rdfs:label \"Mode\" ; rdfs:range atom:Int ; lv2:minimum 0 ; lv2:maximum 2 ; \
                lv2:scalePoint [ rdfs:label \"Low\" ; rdf:value 1 ]"),
            ("on", "rdfs:label \"On\" ; rdfs:range atom:Bool"),
            ("file", "rdfs:label \"File\" ; rdfs:range atom:Path"),
            ("open", "rdfs:label \"Open\" ; rdfs:range atom:Float"),
        ],
        true,
    );
    let params = b.plugin.enumerate_params();
    let mut shown: Vec<_> = params.iter().map(|p| (p.name.as_str(), p.min_value, p.max_value, p.default_value)).collect();
    shown.sort_by_key(|p| p.0);
    assert_eq!(shown, [("Cutoff", 0.0, 100.0, 20.0), ("Gain", 0.0, 1.0, 0.0), ("Mode", 0.0, 2.0, 0.0), ("On", 0.0, 1.0, 0.0)]);
    assert_eq!(b.plugin.param_text(b.id("mode"), 1.0).as_deref(), Some("Low"));
    assert_eq!(b.value("cutoff"), Some(20.0));
}

/// 挿した直後の値は、書いてある既定値。その値を送るときも、1 度は届ける。どの既定値も下限なら、書いていないのと同じ。
#[test]
fn a_fresh_plugin_has_its_written_defaults_unless_they_say_nothing() {
    let zero = "rdfs:range atom:Float ; lv2:default 0 ; lv2:minimum 0 ; lv2:maximum 1";
    let missing = "rdfs:range atom:Float ; lv2:minimum 0 ; lv2:maximum 1";
    let mut told = Bench::new(&[("cutoff", CUTOFF), ("zero", zero), ("missing", missing)], true);
    told.start();
    assert_eq!([told.value("cutoff"), told.value("zero"), told.value("missing")], [Some(20.0), Some(0.0), None]);
    assert_eq!(told.process(&[(told.id("cutoff"), 0.1, Mod)], &[]), [(told.urid("cutoff"), 30.0)]);
    assert_eq!(told.process(&[(told.id("cutoff"), 0.1, Mod), (told.id("zero"), 0.0, Value)], &[]), [(told.urid("zero"), 0.0)]);

    let mut silent = Bench::new(&[("a", zero), ("b", zero)], true);
    silent.start();
    assert_eq!((silent.value("a"), silent.process(&[(silent.id("a"), 0.5, Mod)], &[])), (None, vec![]));
    assert_eq!(silent.process(&[(silent.id("a"), 0.0, Value)], &[]), [(silent.urid("a"), 0.0)]);
}

/// 窓で動かしたつまみは、前の値を知らなくても、動かしたと伝わる。聞いた答えは、窓が開いていても、動かしたのではない。
#[test]
fn the_first_move_in_the_window_counts() {
    let zero = "rdfs:range atom:Float ; lv2:minimum 0 ; lv2:maximum 1";
    let told = "rdfs:range atom:Float ; lv2:default 0.5 ; lv2:minimum 0 ; lv2:maximum 1";
    let mut b = Bench::new(&[("a", zero), ("b", zero), ("told", told)], true);
    b.start();
    b.plugin.ui_link().unwrap().pretend_open();
    b.plugin_says("a", 0.25);
    b.process(&[], &[]);
    // 分かっていた値と同じ知らせは、動かしたのではない。
    b.plugin_says("told", 0.5);
    b.process(&[], &[]);
    b.plugin_says("b", 0.5);
    b.process(&[], &[]);
    b.plugin.idle();
    assert_eq!(*b.told.by_hand.lock().unwrap(), [(b.id("b"), 0.5)]);
    assert_eq!(b.value("a"), Some(0.25));
}

/// レーンの値と変調は、どの型の property にも、その型の `patch:Set` で届く。変調が終われば、レーンの値に戻る。
#[test]
fn lanes_and_modulation_reach_the_property() {
    let mut b = Bench::new(
        &[("cutoff", CUTOFF), ("steps", "rdfs:range atom:Long ; lv2:minimum 0 ; lv2:maximum 10")],
        true,
    );
    b.start();
    let (cutoff, steps) = (b.id("cutoff"), b.id("steps"));
    let urid = b.urid("cutoff");
    assert_eq!(b.process(&[], &[]), [], "触っていない値は送らない");
    assert_eq!(b.process(&[(cutoff, 40.0, Value)], &[]), [(urid, 40.0)]);
    assert_eq!(b.process(&[(cutoff, 40.0, Value)], &[]), [], "同じ値は送り直さない");
    assert_eq!(b.process(&[(cutoff, 0.25, Mod)], &[]), [(urid, 65.0)]);
    assert_eq!(b.value("cutoff"), Some(40.0), "保存・表示するのは変調の前の値");
    assert_eq!(b.plugin.param_text(steps, 6.6).as_deref(), Some("7"), "段の値は丸めて見せる");
    assert_eq!(b.process(&[], &[]), [(urid, 40.0)]);
    assert_eq!(b.process(&[(steps, 7.0, Value)], &[]), [(b.urid("steps"), 7.0)]);
}

/// プラグインの言う値が、いまの値になる。窓が閉じていれば値の聞き直しだけ、開いていれば、動かしたつまみとして伝わる。
#[test]
fn a_value_told_by_the_plugin_becomes_the_value() {
    let mut b = Bench::new(&[("cutoff", CUTOFF)], true);
    b.start();
    let (cutoff, urid) = (b.id("cutoff"), b.urid("cutoff"));
    b.plugin_says("cutoff", 60.0);
    b.process(&[], &[]);
    b.plugin.idle();
    assert_eq!((b.value("cutoff"), b.told.rescans.lock().unwrap().len()), (Some(60.0), 1));
    assert_eq!(b.process(&[(cutoff, 0.1, Mod)], &[]), [(urid, 70.0)], "変調は、その値から");
    b.plugin_says("cutoff", 69.6);
    assert_eq!(b.process(&[(cutoff, 0.2, Mod)], &[]), [(urid, 80.0)]);
    assert_eq!(b.value("cutoff"), Some(60.0), "送った値への返事 (丸めた値) は、動かしたのではない");
    assert!(b.told.by_hand.lock().unwrap().is_empty());

    b.plugin.ui_link().unwrap().pretend_open();
    b.plugin_says("cutoff", 30.0);
    b.process(&[], &[]);
    b.process(&[], &[]);
    b.plugin_says("cutoff", 35.0);
    b.process(&[], &[]);
    b.plugin.idle();
    assert_eq!(*b.told.by_hand.lock().unwrap(), [(cutoff, 35.0)]);
    assert_eq!(b.process(&[(cutoff, 0.1, Mod)], &[]), [], "手で動かしている間は、変調を掛けない");

    // 窓が `write_function` で送る `patch:Set` は、プラグインが言い直さなくても分かる。
    b.told.by_hand.lock().unwrap().clear();
    b.plugin.ui_link().unwrap().ui_writes_atom(0, b.u.atom_object, &b.set("cutoff", 50.0));
    assert_eq!(b.process(&[], &[]), [(urid, 50.0)]);
    b.plugin.idle();
    assert_eq!((*b.told.by_hand.lock().unwrap()).as_slice(), [(cutoff, 50.0)]);
}

/// JUCE は、読み込んだ後に今の値を聞いても答えない。保存したときの値を使い、それも無ければ、既定値から変調を掛けない。
#[test]
fn values_come_back_with_the_state() {
    let props = [("cutoff", CUTOFF)];
    let mut b = Bench::new(&props, true);
    let before = b.plugin.state_save().unwrap().unwrap();
    b.start();
    b.process(&[(b.id("cutoff"), 40.0, Value)], &[]);
    let saved = b.plugin.state_save().unwrap().unwrap();

    let reopened = |state: &[u8], keeps_state| {
        let mut b = Bench::new(&props, keeps_state);
        b.plugin.state_load(state).unwrap();
        b.start();
        b
    };
    let same = reopened(&saved, true);
    assert_eq!((same.value("cutoff"), same.process(&[], &[])), (Some(40.0), vec![]), "プラグインが自分で戻している");
    let asked = HEARD.with_borrow(|h| h.iter().any(|(_, body)| body[4..8] == same.u.patch_get.to_ne_bytes()));
    assert!(asked, "今の値を聞く");
    assert_eq!(same.process(&[(same.id("cutoff"), 0.1, Mod)], &[]), [(same.urid("cutoff"), 50.0)]);

    // 控えの無い、前の版の曲。
    let old = String::from_utf8(before).unwrap();
    assert!(old.contains("lv2-property-values"));
    let old = old.replace("lv2-property-values", "something-else");
    let unknown = reopened(old.as_bytes(), true);
    assert_eq!((unknown.value("cutoff"), unknown.process(&[(unknown.id("cutoff"), 0.1, Mod)], &[])), (None, vec![]));
    unknown.plugin_says("cutoff", 70.0);
    unknown.process(&[(unknown.id("cutoff"), 0.1, Mod)], &[]);
    assert_eq!(unknown.value("cutoff"), Some(70.0), "答えれば分かる");

    // state を持たないプラグインには、控えた値を送る。
    let resent = reopened(&saved, false);
    assert_eq!(resent.process(&[], &[]), [(resent.urid("cutoff"), 40.0)]);
}

/// 変調の掛かったまま保存した状態には、変調を足した値が入り、JUCE は読み込みの後 (`activate` の中の `run`) にそれを言う。
/// 変調が掛かっていれば、元の値は控えのまま。掛かっていなければ、言われた値を取り込む (控えより新しいことがある)。
#[test]
fn a_restored_value_is_taken_unless_it_is_modulated() {
    let mut b = Bench::new(&[("cutoff", CUTOFF)], true);
    b.start();
    b.process(&[(b.id("cutoff"), 40.0, Value)], &[]);
    let saved = b.plugin.state_save().unwrap().unwrap();
    let reopened = || {
        let mut b = Bench::new(&[("cutoff", CUTOFF)], true);
        b.plugin.state_load(&saved).unwrap();
        b.plugin_says("cutoff", 65.0);
        b.start();
        b
    };

    let modulated = reopened();
    modulated.process(&[(modulated.id("cutoff"), 0.1, Mod)], &[]);
    assert_eq!(modulated.value("cutoff"), Some(40.0));
    assert_eq!(modulated.process(&[], &[]), [(modulated.urid("cutoff"), 40.0)], "変調が終われば、元の値");

    let plain = reopened();
    assert_eq!((plain.process(&[], &[]), plain.value("cutoff")), (vec![], Some(65.0)));

    // 処理の来ない間 (バイパス中) に窓で動かした分は、最初の buffer で言われる。
    let moved = reopened();
    moved.plugin_says("cutoff", 70.0);
    moved.process(&[], &[]);
    assert_eq!((moved.process(&[], &[]), moved.value("cutoff")), (vec![], Some(70.0)));
}

/// 毎 buffer 変わる変調が掛かっていても、窓で動かせる。押している間は送らず、離した後は、手で決めた値から掛ける。
#[test]
fn a_modulated_value_can_be_moved_in_the_window() {
    let _input = crate::user_edit::lock_input_for_test();
    let mut b = Bench::new(&[("cutoff", CUTOFF)], true);
    b.start();
    b.plugin.ui_link().unwrap().pretend_open();
    b.window.store(7, Ordering::Relaxed);
    let (cutoff, urid) = (b.id("cutoff"), b.urid("cutoff"));
    assert_eq!(b.process(&[(cutoff, 0.1, Mod)], &[]), [(urid, 30.0)]);
    crate::user_edit::note_pressed_window(Some(8));
    assert_eq!(b.process(&[(cutoff, 0.15, Mod)], &[]), [(urid, 35.0)], "別のプラグインの窓");
    crate::user_edit::note_pressed_window(Some(7));
    assert_eq!(b.process(&[(cutoff, 0.2, Mod)], &[]), []);
    b.plugin_says("cutoff", 60.0);
    assert_eq!(b.process(&[(cutoff, 0.3, Mod)], &[]), []);
    crate::user_edit::note_pressed_window(None);
    b.plugin.idle();
    assert_eq!(*b.told.by_hand.lock().unwrap(), [(cutoff, 60.0)]);
    let hand_buffers = 48_000 * 3 / 10 / FRAMES + 1;
    (0..hand_buffers).for_each(|_| drop(b.process(&[], &[])));
    assert_eq!(b.process(&[(cutoff, 0.1, Mod)], &[]), [(urid, 70.0)]);
}

/// 一度に入りきらない値は次の buffer へ回り、note は落ちない。
#[test]
fn many_values_are_spread_over_buffers_and_leave_room_for_notes() {
    let names: Vec<_> = (0..300).map(|i| format!("p{i}")).collect();
    let props: Vec<_> = names.iter().map(|n| (n.as_str(), CUTOFF)).collect();
    let mut b = Bench::new(&props, true);
    b.start();
    let values: Vec<_> = names.iter().map(|n| (b.id(n), 50.0, Value)).collect();
    let note = TimedNoteEvent { time: 0, event: NoteTransition::On { note_id: 1, key: 60, velocity: 0.8 } };
    let first = b.process(&values, &[note]);
    assert!(HEARD.with_borrow(|h| h.iter().any(|(ty, _)| *ty == b.u.midi_event)), "note が届く");
    assert!(!first.is_empty() && first.len() < 300);
    let mut all = first;
    for _ in 0..4 {
        all.extend(b.process(&[], &[]));
    }
    all.sort_by_key(|v| v.0);
    all.dedup();
    assert_eq!(all.len(), 300);
}
