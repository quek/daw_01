//! ノートの書き方 (dialect) の違う CLAP へノートを渡し、プラグインが同じ書き方で返したノートを読む。

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;

use clap_sys::events::{CLAP_EVENT_MIDI, CLAP_EVENT_NOTE_ON, clap_event_midi};
use clap_sys::ext::note_ports::{
    CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, clap_note_dialect, clap_note_port_info, clap_plugin_note_ports,
};
use clap_sys::plugin::clap_plugin;
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};

use crate::clap_plugin::ClapPlugin;
use crate::plugin_instance::{HostCallbacks, LoadedPlugin, NoteTransition, TimedNoteEvent};
use crate::unprocessed_edits_tests::{PLUGIN, clap_module};
use crate::vst3_plugin_tests::stopped;

/// 届いた event の `(種別, MIDI なら中身)`。
type Heard = (u16, Option<[u8; 3]>);

thread_local! {
    static DIALECTS: Cell<clap_note_dialect> = const { Cell::new(0) };
    static HEARD: RefCell<Vec<Heard>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn port_count(_: *const clap_plugin, _: bool) -> u32 {
    1
}

unsafe extern "C" fn port_info(_: *const clap_plugin, _: u32, _: bool, info: *mut clap_note_port_info) -> bool {
    unsafe { (*info).supported_dialects = DIALECTS.get() };
    true
}

unsafe extern "C" fn extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    static PORTS: clap_plugin_note_ports = clap_plugin_note_ports { count: Some(port_count), get: Some(port_info) };
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_NOTE_PORTS { (&raw const PORTS).cast() } else { std::ptr::null() }
}

/// 届いた event を、そのまま出す。
unsafe extern "C" fn echo(_: *const clap_plugin, process: *const clap_process) -> clap_process_status {
    let (input, output) = unsafe { (&*(*process).in_events, &*(*process).out_events) };
    for i in 0..unsafe { (input.size.unwrap())(input) } {
        let event = unsafe { (input.get.unwrap())(input, i) };
        let type_ = unsafe { (*event).type_ };
        let midi = (type_ == CLAP_EVENT_MIDI).then(|| unsafe { (*event.cast::<clap_event_midi>()).data });
        HEARD.with_borrow_mut(|h| h.push((type_, midi)));
        assert!(unsafe { (output.try_push.unwrap())(output, event) });
    }
    CLAP_PROCESS_CONTINUE
}

static ECHO: clap_plugin = clap_plugin { process: Some(echo), get_extension: Some(extension), ..PLUGIN };

/// 書き方が `dialects` の plugin に 1 音を渡す。戻り値 = (届いた event、返ってきたノートの `(On か, 番号, 鍵)`)。
fn play(dialects: clap_note_dialect) -> (Vec<Heard>, Vec<(bool, u32, u8)>) {
    DIALECTS.set(dialects);
    let mut plugin = ClapPlugin::load(clap_module(&ECHO), Path::new("test.clap"), "", HostCallbacks::noop()).unwrap();
    plugin.activate(48_000.0, 1, 64).unwrap();
    plugin.start_processing().unwrap();
    let events = [
        TimedNoteEvent { time: 0, event: NoteTransition::On { note_id: 7, key: 60, velocity: 0.001 } },
        TimedNoteEvent { time: 9, event: NoteTransition::Off { note_id: 7, key: 60 } },
    ];
    let half = plugin.audio_half();
    // SAFETY: このスレッドしか触らない。
    let half = unsafe { half.get() };
    half.process(64, &events, &[], &[], &[], &stopped()).unwrap();
    let mut out = Vec::new();
    half.drain_out_notes_into(&mut out);
    assert_eq!(out.iter().map(|e| e.time).collect::<Vec<_>>(), [0, 9]);
    let out = out.iter().map(|e| match e.event {
        NoteTransition::On { note_id, key, .. } => (true, note_id, key),
        NoteTransition::Off { note_id, key } | NoteTransition::End { note_id, key } => (false, note_id, key),
    });
    (HEARD.take(), out.collect())
}

/// CLAP の書き方を受ける port には CLAP のノート、MIDI しか受けない port (LSP) には MIDI で渡す。MIDI で出したノートも読む。
#[test]
fn notes_go_in_and_out_in_the_dialect_of_the_plugin() {
    let none = common::process_data::NOTE_ID_NONE;
    let (heard, back) = play(CLAP_NOTE_DIALECT_MIDI);
    assert_eq!(heard, [(CLAP_EVENT_MIDI, Some([0x90, 60, 1])), (CLAP_EVENT_MIDI, Some([0x80, 60, 0]))]);
    assert_eq!(back, [(true, none, 60), (false, none, 60)]);
    let (heard, back) = play(CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI);
    assert_eq!(heard[0], (CLAP_EVENT_NOTE_ON, None));
    assert_eq!(back, [(true, 7, 60), (false, 7, 60)]);
}

thread_local! {
    static CALLS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

fn called(name: &'static str) {
    assert!(crate::audio_thread::is_audio_thread(), "{name} は [audio-thread]");
    CALLS.with_borrow_mut(|c| c.push(name));
}

unsafe extern "C" fn start(_: *const clap_plugin) -> bool {
    called("start");
    true
}

unsafe extern "C" fn stop(_: *const clap_plugin) {
    called("stop");
}

unsafe extern "C" fn reset(_: *const clap_plugin) {
    called("reset");
}

unsafe extern "C" fn run(_: *const clap_plugin, _: *const clap_process) -> clap_process_status {
    called("process");
    CLAP_PROCESS_CONTINUE
}

static RESTFUL: clap_plugin =
    clap_plugin { start_processing: Some(start), stop_processing: Some(stop), reset: Some(reset), process: Some(run), get_extension: Some(extension), ..PLUGIN };

/// 休ませるときは溜めた音を捨てさせてから止め、次の `process()` で始める。休んだまま止めても、2 度は止めない。
#[test]
fn a_resting_plugin_starts_again_with_the_next_block() {
    let mut plugin = ClapPlugin::load(clap_module(&RESTFUL), Path::new("test.clap"), "", HostCallbacks::noop()).unwrap();
    plugin.activate(48_000.0, 1, 64).unwrap();
    plugin.start_processing().unwrap();
    let half = plugin.audio_half();
    // SAFETY: このスレッドしか触らない。
    let half = || unsafe { half.get() };
    let run = || crate::audio_thread::as_audio_thread(|| half().process(64, &[], &[], &[], &[], &stopped())).unwrap();
    run();
    (0..2).for_each(|_| half().rest());
    run();
    run();
    half().rest();
    plugin.stop_processing();
    assert_eq!(CALLS.take(), ["start", "process", "reset", "stop", "start", "process", "process", "reset", "stop"]);
    plugin.start_processing().unwrap();
    assert_eq!(CALLS.take(), ["start"]);
}
