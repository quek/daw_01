//! CLAP のノートの受け渡し。書き方 (dialect) は note port ごとにプラグインが申告する (`ext/note-ports.h`)。
//!
//! 送る側: CLAP の書き方を受ける port には `CLAP_EVENT_NOTE_*`、MIDI しか受けない port (LSP) には `CLAP_EVENT_MIDI`。
//! 受ける側: どちらも読む (JUCE の包みと LSP は MIDI だけで出す)。

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_NOTE_CHOKE, CLAP_EVENT_NOTE_END, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON,
    clap_event_header, clap_event_midi, clap_event_note,
};
use clap_sys::ext::note_ports::{
    CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI_MPE, clap_host_note_ports,
    clap_note_dialect, clap_plugin_note_ports,
};
use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;

use crate::out_notes::{Address, OutNotes};
use crate::plugin_instance::{NoteTransition, TimedNoteEvent};

/// ホストの側の `clap.note-ports`。
pub const HOST_NOTE_PORTS: clap_host_note_ports =
    clap_host_note_ports { supported_dialects: Some(supported_dialects), rescan: Some(rescan) };

unsafe extern "C" fn supported_dialects(_host: *const clap_host) -> clap_note_dialect {
    CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI
}

/// 書き方は activate のたびに読み直す ([`takes_only_midi`])。書き方を変えてよいのは止まっている間だけなので、ここですることは無い。
unsafe extern "C" fn rescan(_host: *const clap_host, _flags: u32) {}

/// ノートを入れる port (先頭) が、CLAP の書き方を受けず MIDI を受けるか ([main-thread])。
pub fn takes_only_midi(plugin: *const clap_plugin) -> bool {
    let Some(get_ext) = (unsafe { (*plugin).get_extension }) else { return false };
    let ext = unsafe { get_ext(plugin, CLAP_EXT_NOTE_PORTS.as_ptr()).cast::<clap_plugin_note_ports>().as_ref() };
    let Some((count, get)) = ext.and_then(|e| e.count.zip(e.get)) else { return false };
    // SAFETY: 整数と文字の配列だけの構造体。
    let mut info = unsafe { std::mem::zeroed() };
    let ok = unsafe { count(plugin, true) > 0 && get(plugin, 0, true, &raw mut info) };
    ok && info.supported_dialects & CLAP_NOTE_DIALECT_CLAP == 0
        && info.supported_dialects & (CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI_MPE) != 0
}

/// プラグインへ渡すノート 1 件。
#[derive(Clone, Copy)]
pub enum InNote {
    Clap(clap_event_note),
    Midi(clap_event_midi),
}

impl InNote {
    /// `End` は出力側 (plugin → host) 専用なので `None`。
    pub fn encode(ev: &TimedNoteEvent, as_midi: bool) -> Option<Self> {
        let (type_, note_id, key, velocity) = match ev.event {
            NoteTransition::On { note_id, key, velocity } => (CLAP_EVENT_NOTE_ON, note_id, key, velocity),
            NoteTransition::Off { note_id, key } => (CLAP_EVENT_NOTE_OFF, note_id, key, 0.0),
            NoteTransition::End { .. } => return None,
        };
        let header = |size: usize, type_| clap_event_header {
            size: size as u32,
            time: ev.time,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_,
            flags: 0,
        };
        if as_midi {
            // velocity 0 の 0x90 は note-off と読まれる。
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let data = match ev.event {
                NoteTransition::On { .. } => [0x90, key & 0x7f, (velocity * 127.0).round().clamp(1.0, 127.0) as u8],
                _ => [0x80, key & 0x7f, 0],
            };
            let header = header(size_of::<clap_event_midi>(), CLAP_EVENT_MIDI);
            return Some(Self::Midi(clap_event_midi { header, port_index: 0, data }));
        }
        Some(Self::Clap(clap_event_note {
            header: header(size_of::<clap_event_note>(), type_),
            // 番号なし (`NOTE_ID_NONE`) は i32 に収まらない = `-1`。
            note_id: i32::try_from(note_id).unwrap_or(-1),
            port_index: 0,
            channel: 0,
            key: i16::from(key),
            velocity,
        }))
    }

    pub fn header(&self) -> &clap_event_header {
        match self {
            Self::Clap(e) => &e.header,
            Self::Midi(e) => &e.header,
        }
    }
}

/// プラグインが出した event がノートなら `notes` に積む。短すぎる event は読まない。戻り値 = 捨てていない (ノートでない物は `true`)。
///
/// # Safety
/// `event` は `header.size` バイト読める CLAP の core event。
pub unsafe fn collect(event: *const clap_event_header, notes: &mut OutNotes) -> bool {
    let header = unsafe { &*event };
    let holds = |size: usize| header.size as usize >= size;
    match header.type_ {
        CLAP_EVENT_MIDI if holds(size_of::<clap_event_midi>()) => {
            let midi = unsafe { &*event.cast::<clap_event_midi>() };
            notes.midi(header.time, i16::try_from(midi.port_index).unwrap_or(i16::MAX), &midi.data)
        }
        type_ @ (CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF | CLAP_EVENT_NOTE_CHOKE | CLAP_EVENT_NOTE_END)
            if holds(size_of::<clap_event_note>()) =>
        {
            let note = unsafe { &*event.cast::<clap_event_note>() };
            let at = Address { port: note.port_index, channel: note.channel, key: note.key, note_id: note.note_id };
            match type_ {
                CLAP_EVENT_NOTE_ON => notes.on(header.time, at, note.velocity),
                CLAP_EVENT_NOTE_END => notes.end(header.time, at),
                _ => notes.off(header.time, at),
            }
        }
        _ => true,
    }
}
