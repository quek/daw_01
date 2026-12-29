//! プラグインが出したノート (CLAP のノート / 生の MIDI、VST3 のノートと CC、LV2 の MIDI) を [`TimedNoteEvent`] に直す。
//!
//! 「どれでも」(`-1`) の note-off と、MIDI の全部止める CC は、出して止めていないノートの控えから当たる物を探し、その鍵で止める
//! (`NoteTransition` は「どれでも」を持たない)。どれも audio thread で呼ばれるので、確保しない。

use common::process_data::{MAX_EVENTS, NOTE_ID_NONE};

use crate::plugin_instance::{NoteTransition, TimedNoteEvent};

/// ノートの宛先。`-1` = どれでも / 番号なし (CLAP `events.h` `clap_event_note`)。
#[derive(Debug, Clone, Copy)]
pub struct Address {
    pub port: i16,
    pub channel: i16,
    pub key: i16,
    pub note_id: i32,
}

impl Address {
    fn matches(&self, sounding: &Self) -> bool {
        let same = |a: i32, b: i32| a == b || a < 0 || b < 0;
        same(self.port.into(), sounding.port.into())
            && same(self.channel.into(), sounding.channel.into())
            && same(self.key.into(), sounding.key.into())
            && same(self.note_id, sounding.note_id)
    }

    fn id(&self) -> u32 {
        u32::try_from(self.note_id).unwrap_or(NOTE_ID_NONE)
    }

    /// 1 つに決まる鍵 (「どれでも」と範囲の外は `None`)。
    fn one_key(&self) -> Option<u8> {
        u8::try_from(self.key).ok().filter(|k| *k < 128)
    }
}

/// 積む関数の戻り値 = 入り切らずに捨てたのでない (読まない・無効なので捨てた物は `true`)。
pub struct OutNotes {
    /// 直前の `process()` が出した分。
    events: Vec<TimedNoteEvent>,
    /// 出して、まだ止めていないノート。古い順。
    sounding: Vec<Address>,
}

/// 控えておく数。
const SOUNDING_CAP: usize = MAX_EVENTS / 2;

impl OutNotes {
    pub fn new() -> Self {
        Self { events: Vec::with_capacity(MAX_EVENTS), sounding: Vec::with_capacity(SOUNDING_CAP) }
    }

    /// `process()` の前に呼ぶ。
    pub fn begin(&mut self) {
        self.events.clear();
    }

    /// 処理を始め直す: 前に鳴らしたノートはもう無い。
    pub fn forget_sounding(&mut self) {
        self.sounding.clear();
    }

    pub fn drain_into(&mut self, out: &mut Vec<TimedNoteEvent>) {
        out.append(&mut self.events);
    }

    /// 1 件積む。控えているノートの note-off の分は、いつも空けておく。入らない分は捨てる (確保しない)。
    fn push(&mut self, time: u32, event: NoteTransition) -> bool {
        let room = self.events.len() + self.sounding.len() < MAX_EVENTS;
        if room {
            self.events.push(TimedNoteEvent { time, event });
        }
        room
    }

    /// 「どれでも」を含む note-on は無効なので捨てる (`events.h`: 「is invalid and can be rejected or ignored」)。
    pub fn on(&mut self, time: u32, at: Address, velocity: f64) -> bool {
        let Some(key) = at.one_key().filter(|_| at.port >= 0 && at.channel >= 0) else { return true };
        let kept = self.sounding.len().min(SOUNDING_CAP - 1);
        // このノートと、その note-off の分。
        if self.events.len() + kept + 2 > MAX_EVENTS {
            return false;
        }
        if self.sounding.len() > kept {
            self.sounding.remove(0);
        }
        self.events.push(TimedNoteEvent { time, event: NoteTransition::On { note_id: at.id(), key, velocity } });
        self.sounding.push(at);
        true
    }

    pub fn off(&mut self, time: u32, at: Address) -> bool {
        let Self { events, sounding } = self;
        let mut found = false;
        sounding.retain(|s| {
            let (true, Some(key)) = (at.matches(s), s.one_key()) else { return true };
            found = true;
            events.push(TimedNoteEvent { time, event: NoteTransition::Off { note_id: s.id(), key } });
            false
        });
        // 控えに無くても、鍵が決まっていれば渡す (控えはあふれた分を忘れる)。
        if !found && let Some(key) = at.one_key() {
            return self.push(time, NoteTransition::Off { note_id: at.id(), key });
        }
        true
    }

    /// 受けたノートのボイスを閉じた通知。鍵の無い物は、どのノートか決められないので捨てる (engine の表が期限で外す)。
    pub fn end(&mut self, time: u32, at: Address) -> bool {
        at.one_key().is_none_or(|key| self.push(time, NoteTransition::End { note_id: at.id(), key }))
    }

    /// 生の MIDI の 1 件。ノートと、全部止める CC (120 / 123) だけを読む。
    pub fn midi(&mut self, time: u32, port: i16, bytes: &[u8]) -> bool {
        let &[status, a, b, ..] = bytes else { return true };
        let (a, b) = (a & 0x7f, b & 0x7f);
        let at = Address { port, channel: i16::from(status & 0x0f), key: a.into(), note_id: -1 };
        match status & 0xf0 {
            0x90 if b > 0 => self.on(time, at, f64::from(b) / 127.0),
            0x80 | 0x90 => self.off(time, at),
            0xb0 if matches!(a, 120 | 123) => self.off(time, Address { key: -1, ..at }),
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(On か, 番号, 鍵)`。
    fn taken(notes: &mut OutNotes) -> Vec<(bool, u32, u8)> {
        let mut out = Vec::new();
        notes.drain_into(&mut out);
        out.iter()
            .map(|e| match e.event {
                NoteTransition::On { note_id, key, .. } => (true, note_id, key),
                NoteTransition::Off { note_id, key } | NoteTransition::End { note_id, key } => (false, note_id, key),
            })
            .collect()
    }

    const ANY: Address = Address { port: -1, channel: -1, key: -1, note_id: -1 };

    #[test]
    fn a_wildcard_note_off_stops_the_notes_it_matches() {
        let mut notes = OutNotes::new();
        let on = |notes: &mut OutNotes, key, note_id| notes.on(0, Address { port: 0, channel: 0, key, note_id }, 1.0);
        for (key, id) in [(60, 7), (64, 8), (67, -1)] {
            on(&mut notes, key, id);
        }
        // 鍵の無い note-on は無効。
        on(&mut notes, -1, 9);
        assert_eq!(taken(&mut notes), [(true, 7, 60), (true, 8, 64), (true, NOTE_ID_NONE, 67)]);
        notes.off(0, Address { channel: 1, ..ANY });
        assert_eq!(taken(&mut notes), [], "別の channel のノートは止めない");
        notes.off(0, Address { key: 64, ..ANY });
        assert_eq!(taken(&mut notes), [(false, 8, 64)], "番号は控えから");
        notes.off(0, ANY);
        assert_eq!(taken(&mut notes), [(false, 7, 60), (false, NOTE_ID_NONE, 67)]);
        notes.off(0, ANY);
        assert_eq!(taken(&mut notes), []);
        notes.off(0, Address { key: 50, ..ANY });
        assert_eq!(taken(&mut notes), [(false, NOTE_ID_NONE, 50)], "控えに無くても、鍵があれば渡す");
    }

    #[test]
    fn midi_becomes_notes() {
        let mut notes = OutNotes::new();
        for bytes in [&[0x90, 60, 100][..], &[0x91, 60, 100], &[0x90, 62, 100], &[0x90, 60, 0], &[0xb0, 1, 64], &[0xf8]] {
            notes.midi(0, 0, bytes);
        }
        let none = NOTE_ID_NONE;
        assert_eq!(taken(&mut notes), [(true, none, 60), (true, none, 60), (true, none, 62), (false, none, 60)]);
        notes.midi(0, 0, &[0xb0, 123, 0]);
        assert_eq!(taken(&mut notes), [(false, none, 62)], "その channel だけ");
    }

    /// 1 block にあふれるほど出しても、出した note-on の note-off は必ず渡る。
    #[test]
    fn the_note_offs_of_delivered_notes_always_fit() {
        let mut notes = OutNotes::new();
        let at = |i: i32| Address { port: 0, channel: 0, key: (i % 128) as i16, note_id: i };
        let capacity = notes.events.capacity();
        for i in 0..1_000 {
            notes.on(0, at(i), 1.0);
        }
        let on = taken(&mut notes);
        assert!(on.len() >= 100 && on.iter().all(|n| n.0), "{}", on.len());
        notes.begin();
        for i in 1_000..2_000 {
            notes.end(0, at(i));
        }
        for i in 0..1_000 {
            notes.off(0, at(i));
        }
        assert_eq!(notes.events.capacity(), capacity, "確保しない");
        let after = taken(&mut notes);
        assert!(on.iter().all(|&(_, id, key)| after.contains(&(false, id, key))));
    }
}
