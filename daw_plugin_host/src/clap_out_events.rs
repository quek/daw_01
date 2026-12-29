//! CLAP の `process()` が出す event の受け口 (`out_events.try_push`)。audio thread で呼ばれるので、確保しない。

use std::ffi::c_void;

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_DONT_RECORD, CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END,
    CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_gesture, clap_event_param_value, clap_output_events,
};
use common::protocol::{PluginParamInfo, plugin_param_flags};

use crate::clap_notes;
use crate::out_notes::OutNotes;
use crate::plugin_instance::{OutParams, OutValue};
use crate::process_scaffold::ParamMap;

/// 一覧に無い param の event を、1 block に受ける数。
const STRANGERS: usize = 64;

/// 1 つの param が、最後に event を出した block (0 = まだ無い)。
#[derive(Default)]
struct Row {
    meter: bool,
    touched: u64,
    released: u64,
    /// `values` の中の場所も。
    valued: (u64, usize),
}

/// 1 block の間に出た param の event。同じ param の分は 1 つにまとめる (値は最後の物) ので、一覧にある param の分は
/// あふれない。
pub struct ClapOutParams {
    rows: ParamMap<Row>,
    block: u64,
    strangers: usize,
    touches: Vec<u32>,
    values: Vec<OutValue>,
    releases: Vec<u32>,
    /// r.md #160: 記録してよい・読み取り専用でない値が来た。
    edited: bool,
}

impl ClapOutParams {
    pub fn new(params: &[PluginParamInfo]) -> Self {
        let row = |p: &PluginParamInfo| (p.id, Row { meter: p.flags & plugin_param_flags::READONLY != 0, ..Row::default() });
        let rows: ParamMap<Row> = params.iter().map(row).collect();
        let cap = rows.len() + STRANGERS;
        Self {
            rows,
            block: 0,
            strangers: 0,
            touches: Vec::with_capacity(cap),
            values: Vec::with_capacity(cap),
            releases: Vec::with_capacity(cap),
            edited: false,
        }
    }

    /// `process()` の頭。
    pub fn begin(&mut self) {
        self.block += 1;
        self.strangers = 0;
        self.touches.clear();
        self.values.clear();
        self.releases.clear();
    }

    pub fn get(&self) -> OutParams<'_> {
        OutParams { touches: &self.touches, values: &self.values, releases: &self.releases }
    }

    pub fn take_edited(&mut self) -> bool {
        std::mem::take(&mut self.edited)
    }

    fn touch(&mut self, id: u32) -> bool {
        let seen = self.rows.get_mut(&id).map(|row| &mut row.touched);
        list_once(&mut self.touches, id, seen, self.block, &mut self.strangers)
    }

    fn release(&mut self, id: u32) -> bool {
        let seen = self.rows.get_mut(&id).map(|row| &mut row.released);
        list_once(&mut self.releases, id, seen, self.block, &mut self.strangers)
    }

    fn value(&mut self, id: u32, value: f64, recordable: bool) -> bool {
        let mut meter = false;
        if let Some(row) = self.rows.get_mut(&id) {
            meter = row.meter;
            self.edited |= recordable && !meter;
            if row.valued.0 == self.block {
                self.values[row.valued.1].value = value;
                return true;
            }
            row.valued = (self.block, self.values.len());
        } else if admit_stranger(&mut self.strangers) {
            self.edited |= recordable;
        } else {
            return false;
        }
        self.values.push(OutValue { id, value, meter });
        true
    }
}

/// 一覧に無い param の分を、まだ受けられるか。
fn admit_stranger(strangers: &mut usize) -> bool {
    let room = *strangers < STRANGERS;
    *strangers += usize::from(room);
    room
}

/// `id` を 1 block に 1 度だけ並べる。`seen` = その param が最後に並んだ block (`None` = 一覧に無い param)。戻り値 = 捨てていない。
fn list_once(list: &mut Vec<u32>, id: u32, seen: Option<&mut u64>, block: u64, strangers: &mut usize) -> bool {
    match seen {
        Some(seen) if *seen == block => return true,
        Some(seen) => *seen = block,
        None if !admit_stranger(strangers) => return false,
        None => {}
    }
    list.push(id);
    true
}

/// `try_push` の `ctx`。`process()` の間だけ、その stack に居る。
pub struct OutEventCollector<'a> {
    pub notes: &'a mut OutNotes,
    pub params: &'a mut ClapOutParams,
}

impl OutEventCollector<'_> {
    /// `self` は、戻り値を使い終わるまで動かさない。
    pub fn as_clap(&mut self) -> clap_output_events {
        clap_output_events { ctx: std::ptr::from_mut(self).cast::<c_void>(), try_push: Some(try_push) }
    }
}

/// `event` を `T` として読む。短すぎれば `None`。
///
/// # Safety
/// `event` は `header.size` バイト読める event で、種類は `T` の物。
unsafe fn read<'a, T>(event: *const clap_event_header) -> Option<&'a T> {
    let size = unsafe { (*event).size } as usize;
    (size >= size_of::<T>()).then(|| unsafe { &*event.cast::<T>() })
}

/// 積めなければ `false` (`events.h`: 「returns false if the event could not be pushed to the queue」)。ホストが読まない種類の
/// event は、送り直されても同じなので `true`。
unsafe extern "C" fn try_push(list: *const clap_output_events, event: *const clap_event_header) -> bool {
    if list.is_null() || event.is_null() {
        return false;
    }
    // SAFETY: `ctx` は `OutEventCollector::as_clap` が入れた物で、`process()` の間は生きている。plugin は並行に呼ばない。
    let Some(OutEventCollector { notes, params }) = (unsafe { (*list).ctx.cast::<OutEventCollector<'_>>().as_mut() }) else {
        return false;
    };
    let header = unsafe { &*event };
    if header.space_id != CLAP_CORE_EVENT_SPACE_ID {
        return true;
    }
    match header.type_ {
        // SAFETY (以下も): 種類は `type_` のとおり。長さは `read` が見る。
        CLAP_EVENT_PARAM_GESTURE_BEGIN => {
            unsafe { read::<clap_event_param_gesture>(event) }.is_some_and(|e| params.touch(e.param_id))
        }
        CLAP_EVENT_PARAM_GESTURE_END => {
            unsafe { read::<clap_event_param_gesture>(event) }.is_some_and(|e| params.release(e.param_id))
        }
        // r.md #160: MIDI CC で動いた値 (`events.h` の CLAP_EVENT_DONT_RECORD: "useful when a parameter changes because of a
        // MIDI CC") とメーターは、中身の変更に数えない。
        CLAP_EVENT_PARAM_VALUE => unsafe { read::<clap_event_param_value>(event) }
            .is_some_and(|e| params.value(e.param_id, e.value, header.flags & CLAP_EVENT_DONT_RECORD == 0)),
        _ => unsafe { clap_notes::collect(event, notes) },
    }
}
