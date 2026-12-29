#![allow(unsafe_op_in_unsafe_fn)]

//! `IEventList` wrappers for feeding notes into the plugin and collecting
//! whatever it emits.
//!
//! The audio thread drives these on every `process()`; both sides use
//! `UnsafeCell` to keep the API simple while avoiding lock overhead. The
//! audio thread is single-threaded so there is no actual sharing.

use std::cell::UnsafeCell;

use com_scrape_types::Class;
use vst3::Steinberg::{
    kInvalidArgument, kResultOk, tresult,
    Vst::{Event, IEventList, IEventListTrait},
};

use crate::out_notes::{Address, OutNotes};
use crate::vst3_enums;

// --- Input list (host -> plugin) -------------------------------------------

/// Reusable input event list: the `Vst3AudioHalf` owns a single
/// `ComWrapper<Vst3InEventList>` for its lifetime and calls `set_events`
/// at the top of every `process()` to refill the backing buffer. Using
/// `UnsafeCell` (rather than `RefCell` or a lock) avoids runtime cost in
/// the audio thread.
pub struct Vst3InEventList {
    events: UnsafeCell<Vec<Event>>,
}

// SAFETY: `set_events` (refill) and the plugin's vtable reads both happen
// inside the same audio-half `process()` call — a single thread at a time
// under the `AudioHalf` exclusive-access contract (quiesce protocol), so
// there is no actual sharing.
unsafe impl Send for Vst3InEventList {}
unsafe impl Sync for Vst3InEventList {}

impl Vst3InEventList {
    pub fn new() -> Self {
        Self {
            events: UnsafeCell::new(Vec::with_capacity(256)),
        }
    }

    /// Copies `src` into the internal buffer, replacing its previous
    /// contents. Capacity is retained across calls so this allocates only
    /// when `src` exceeds the high-water mark.
    pub fn set_events(&self, src: &[Event]) {
        let events = unsafe { &mut *self.events.get() };
        events.clear();
        events.extend_from_slice(src);
    }
}

impl Class for Vst3InEventList {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Vst3InEventList {
    unsafe fn getEventCount(&self) -> i32 {
        let events = &*self.events.get();
        events.len() as i32
    }

    unsafe fn getEvent(&self, index: i32, e: *mut Event) -> tresult {
        if e.is_null() || index < 0 {
            return kInvalidArgument;
        }
        let events = &*self.events.get();
        let Some(src) = events.get(index as usize) else {
            return kInvalidArgument;
        };
        *e = *src;
        kResultOk
    }

    unsafe fn addEvent(&self, _e: *mut Event) -> tresult {
        // Input list is read-only from the plugin's perspective.
        kInvalidArgument
    }
}

// --- Output list (plugin -> host) ------------------------------------------

/// Upper bound on events the plugin may emit in a single `process()`. The
/// plugin calls `addEvent` from the audio thread, so the backing `Vec` must
/// never reallocate: we pre-reserve `OUT_EVENT_CAP` and silently drop any
/// overflow rather than grow on the RT thread.
const OUT_EVENT_CAP: usize = 4096;

pub struct Vst3OutEventList {
    events: UnsafeCell<Vec<Event>>,
}

unsafe impl Send for Vst3OutEventList {}
unsafe impl Sync for Vst3OutEventList {}

impl Vst3OutEventList {
    pub fn new() -> Self {
        Self {
            events: UnsafeCell::new(Vec::with_capacity(OUT_EVENT_CAP)),
        }
    }

    /// 集めた event をノートに直して `notes` へ移す。ノートと、鳴っている音を全部止める MIDI の CC 以外は捨てる。
    pub fn drain_into(&self, notes: &mut OutNotes) {
        let events = unsafe { &mut *self.events.get() };
        for ev in events.drain(..) {
            let time = ev.sampleOffset.max(0) as u32;
            let port = i16::try_from(ev.busIndex.max(0)).unwrap_or(0);
            // `noteId` の `-1` (番号なし。JUCE 製は全部これ) はそのまま渡す (`0` は有効な番号)。
            let at = |channel: i16, pitch: i16, note_id| Address { port, channel: channel.max(0), key: pitch.clamp(0, 127), note_id };
            match u32::from(ev.r#type) {
                vst3_enums::EVENT_NOTE_ON => {
                    // SAFETY: 型は `type` のとおり (以下も)。
                    let note = unsafe { ev.__field0.noteOn };
                    notes.on(time, at(note.channel, note.pitch, note.noteId), f64::from(note.velocity));
                }
                vst3_enums::EVENT_NOTE_OFF => {
                    let note = unsafe { ev.__field0.noteOff };
                    notes.off(time, at(note.channel, note.pitch, note.noteId));
                }
                vst3_enums::EVENT_LEGACY_MIDI_CC_OUT => {
                    let cc = unsafe { ev.__field0.midiCCOut };
                    // 128 以上は CC ではない (`ivstmidicontrollers.h`: アフタータッチやピッチベンド)。
                    if cc.controlNumber < 128 {
                        notes.midi(time, port, &[0xb0 | (cc.channel as u8 & 0x0f), cc.controlNumber, cc.value as u8]);
                    }
                }
                _ => {}
            }
        }
    }
}

impl Class for Vst3OutEventList {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Vst3OutEventList {
    unsafe fn getEventCount(&self) -> i32 {
        let events = &*self.events.get();
        events.len() as i32
    }

    unsafe fn getEvent(&self, index: i32, e: *mut Event) -> tresult {
        if e.is_null() || index < 0 {
            return kInvalidArgument;
        }
        let events = &*self.events.get();
        let Some(src) = events.get(index as usize) else {
            return kInvalidArgument;
        };
        *e = *src;
        kResultOk
    }

    unsafe fn addEvent(&self, ev: *mut Event) -> tresult {
        if ev.is_null() {
            return kInvalidArgument;
        }
        let events = &mut *self.events.get();
        // Called on the audio thread: never reallocate. Drop overflow past
        // the pre-reserved bound instead of growing the backing buffer.
        if events.len() >= OUT_EVENT_CAP {
            return kResultOk;
        }
        events.push(*ev);
        kResultOk
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_instance::{NoteTransition, TimedNoteEvent};
    use crate::vst3_plugin::encode_event;
    use common::process_data::NOTE_ID_NONE;
    use vst3::Steinberg::Vst::LegacyMIDICCOutEvent;

    /// 番号の無いノート (`noteId = -1`、JUCE 製は全部これ) を 0 番にしない。0 番は有効な番号で、和音が 1 つのノートになる。
    #[test]
    fn a_note_without_an_id_stays_without_an_id() {
        let list = Vst3OutEventList::new();
        for note_id in [NOTE_ID_NONE, 0] {
            for event in [NoteTransition::On { note_id, key: 60, velocity: 1.0 }, NoteTransition::Off { note_id, key: 60 }] {
                let mut ev = encode_event(&TimedNoteEvent { time: 0, event });
                assert_eq!(unsafe { list.addEvent(&raw mut ev) }, kResultOk);
            }
        }
        let mut notes = OutNotes::new();
        list.drain_into(&mut notes);
        let mut out = Vec::new();
        notes.drain_into(&mut out);
        let ids = out.iter().map(|e| match e.event {
            NoteTransition::On { note_id, .. } | NoteTransition::Off { note_id, .. } | NoteTransition::End { note_id, .. } => note_id,
        });
        assert_eq!(ids.collect::<Vec<_>>(), [NOTE_ID_NONE, NOTE_ID_NONE, 0, 0]);
    }

    /// JUCE 製の MIDI エフェクトは、全部止める MIDI (CC 120 / 123) を `kLegacyMIDICCOutEvent` で出す。出したノートを止める。
    #[test]
    fn an_all_notes_off_controller_stops_the_notes() {
        let list = Vst3OutEventList::new();
        let mut notes = OutNotes::new();
        let mut send = |ev: &mut Event| {
            assert_eq!(unsafe { list.addEvent(std::ptr::from_mut(ev)) }, kResultOk);
            notes.begin();
            list.drain_into(&mut notes);
            let mut out = Vec::new();
            notes.drain_into(&mut out);
            out.iter().map(|e| (e.time, matches!(e.event, NoteTransition::Off { key: 60, .. }))).collect::<Vec<_>>()
        };
        let on = NoteTransition::On { note_id: NOTE_ID_NONE, key: 60, velocity: 1.0 };
        let mut cc = encode_event(&TimedNoteEvent { time: 5, event: on });
        assert_eq!(send(&mut cc.clone()), [(5, false)]);
        cc.r#type = vst3_enums::EVENT_LEGACY_MIDI_CC_OUT as u16;
        for (number, stopped) in [(1, vec![]), (123, vec![(5, true)]), (123, vec![])] {
            cc.__field0.midiCCOut = LegacyMIDICCOutEvent { controlNumber: number, channel: 0, value: 0, value2: 0 };
            assert_eq!(send(&mut cc.clone()), stopped, "CC {number}");
        }
    }
}
