//! LV2 インスタンスの audio half (`plugin_instance` の split-half 設計の `AudioProcessorHalf`)。
//!
//! 一次情報: `lv2.h` (`connect_port` / `run` の契約)、`atom.h` + `util.h` (Sequence の形と 8 byte 境界の詰め方)、
//! `midi.ttl` (`midi:MidiEvent` = 生の MIDI バイト列)。jalv の `lv2_evbuf.c` (入力は空の Sequence、出力は容量を
//! 名乗る Chunk に戻してから `run`) と同じ作法。
//!
//! 制御ポートの値は 2 か所に持つ:
//! - `control` — プラグインが `run` で読み書きする実体 (audio thread だけが触る)。
//! - [`ControlShared`] — main thread (state の保存 / 復元、latency の問い合わせ、UI への通知) との受け渡し用の
//!   atomic の写し。audio thread は param の基準値と出力ポートの値をここへ書き、main thread が書いた値 (復元・UI の操作) は
//!   `dirty` を見て次の `process` の頭で `control` へ取り込む。どちらもロックも確保もしない。
//!
//! property で出る param ([`super::patch`]) の値も同じ表に置く (番号 = slot。ポートの後ろに続く)。
//!
//! `run` 中の RT 制約: このファイルの `process` は確保・ロック・I/O をしない (buffer は `on_activate` で確保済み)。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use anyhow::Result;
use lv2_sys::{LV2_Atom, LV2_Atom_Event, LV2_Atom_Sequence, LV2_Descriptor, LV2_Handle, LV2_URID};

use crate::audio_thread::as_audio_thread;
use crate::out_notes::OutNotes;
use crate::plugin_instance::{
    AudioProcessorHalf, AuxInputBuf, NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent, TransportContext,
};
use crate::param_fold::{FoldedParam, ModLedger};
use crate::process_scaffold::{alloc_planar, copy_aux_inputs_planar, copy_input_planar};

use super::packet;
use super::patch::{self, PatchSide};
use super::ports::{PortKind, PortLayout};
use super::time::{POSITION_BODY_MAX, TimeUrids, TransportTracker};
use super::ui::DspLink;
use super::worker::WorkerRt;
use super::world::Urids;

/// `run` を呼ぶ先 (lilv の `LilvInstance` の中身)。インスタンスを作り直したら quiesced window で差し替える。
#[derive(Clone, Copy)]
pub struct RtInstance {
    pub descriptor: *const LV2_Descriptor,
    pub handle: LV2_Handle,
}

/// property の値が、プラグインの側で変わった ([`ControlShared::take_moved`])。
const MOVED: u8 = 1;
/// そのうち、窓から動かした物。
const MOVED_BY_HAND: u8 = 2;

/// 制御ポートと property の値の atomic の写し (module doc)。index = slot、値は f32 の bit。
pub struct ControlShared {
    values: Box<[AtomicU32]>,
    /// main thread が `values` の入力ポートを書き換えた (次の `process` で `control` へ取り込む)。
    dirty: AtomicBool,
    /// 書き出し中 (`lv2:freeWheeling` に 1 を立てる)。
    freewheel: AtomicBool,
    latency_port: Option<u32>,
    /// property ごとの [`MOVED`] / [`MOVED_BY_HAND`] と、どれかに立っているか。
    moved: Box<[AtomicU8]>,
    any_moved: AtomicBool,
}

impl ControlShared {
    pub fn new(layout: &PortLayout) -> Arc<Self> {
        let values = layout
            .ports
            .iter()
            .map(|p| match p.kind {
                PortKind::Control { default, .. } => AtomicU32::new(default.to_bits()),
                _ => AtomicU32::new(0),
            })
            .chain(layout.props.iter().map(|p| AtomicU32::new(p.fresh.to_bits())))
            .collect();
        Arc::new(Self {
            values,
            dirty: AtomicBool::new(true),
            freewheel: AtomicBool::new(false),
            latency_port: layout.latency_port,
            moved: layout.props.iter().map(|_| AtomicU8::new(0)).collect(),
            any_moved: AtomicBool::new(false),
        })
    }

    /// property `i` が、プラグインの側で `value` になった。
    fn note_moved(&self, i: usize, value: f32, by_hand: bool) {
        self.store((self.values.len() - self.moved.len() + i) as u32, value);
        self.moved[i].fetch_max(if by_hand { MOVED_BY_HAND } else { MOVED }, Ordering::Release);
        self.any_moved.store(true, Ordering::Release);
    }

    /// 前に聞いてから、プラグインの側で変わった property の (slot, 値, 窓から動かしたか)。
    pub fn take_moved(&self, mut f: impl FnMut(u32, f32, bool)) {
        if !self.any_moved.swap(false, Ordering::Acquire) {
            return;
        }
        for (slot, moved) in (self.values.len() - self.moved.len()..).zip(&self.moved) {
            let how = moved.swap(0, Ordering::Acquire);
            if let Some(value) = self.get(slot as u32).filter(|_| how != 0) {
                f(slot as u32, value, how == MOVED_BY_HAND);
            }
        }
    }

    pub fn get(&self, port: u32) -> Option<f32> {
        self.values.get(port as usize).map(|v| f32::from_bits(v.load(Ordering::Relaxed)))
    }

    pub(super) fn store(&self, port: u32, value: f32) {
        if let Some(v) = self.values.get(port as usize) {
            v.store(value.to_bits(), Ordering::Relaxed);
        }
    }

    /// main thread から入力ポートの値を変える (state の復元・UI の操作)。
    pub fn set_from_main(&self, port: u32, value: f32) {
        self.store(port, value);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn set_freewheel(&self, on: bool) {
        self.freewheel.store(on, Ordering::Relaxed);
    }

    /// `lv2:reportsLatency` の出力ポートの値 (sample)。無ければ 0。
    pub fn latency(&self) -> u32 {
        self.latency_port.and_then(|p| self.get(p)).map_or(0, |v| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            if v.is_finite() && v > 0.0 { v.round() as u32 } else { 0 }
        })
    }
}

/// 8 byte 境界の atom buffer (`atom.h`: atom は 64 bit 境界に置く)。先頭が `LV2_Atom_Sequence`。
struct AtomBuf {
    port: u32,
    input: bool,
    /// `time:Position` を受ける入力。
    time: bool,
    words: Vec<u64>,
}

impl AtomBuf {
    fn new(port: u32, input: bool, time: bool, capacity: usize) -> Self {
        let header = std::mem::size_of::<LV2_Atom_Sequence>();
        Self { port, input, time, words: vec![0; (header + capacity).div_ceil(8)] }
    }

    fn seq(&mut self) -> &mut LV2_Atom_Sequence {
        // SAFETY: 先頭は 8 byte 境界で、長さは `LV2_Atom_Sequence` (16 byte) 以上ある (`new`)。
        unsafe { &mut *self.words.as_mut_ptr().cast::<LV2_Atom_Sequence>() }
    }

    /// `run` の前に戻す: 入力は空の Sequence、出力は「この容量まで書いてよい」Chunk (lv2_evbuf.c `lv2_evbuf_reset`)。
    fn reset(&mut self, urids: &Urids) {
        let body_capacity = self.words.len() * 8 - std::mem::size_of::<LV2_Atom>();
        let input = self.input;
        let seq = self.seq();
        seq.body.unit = 0;
        seq.body.pad = 0;
        if input {
            seq.atom.size = std::mem::size_of::<lv2_sys::LV2_Atom_Sequence_Body>() as u32;
            seq.atom.type_ = urids.atom_sequence;
        } else {
            seq.atom.size = u32::try_from(body_capacity).unwrap_or(u32::MAX);
            seq.atom.type_ = urids.atom_chunk;
        }
    }

    /// 入力の Sequence の末尾に event を 1 つ足す (`util.h` `lv2_atom_sequence_append_event`)。`body` は event の atom の
    /// 本体 (`type_` の atom header の後ろ)。入らなければ捨てて `false`。
    fn append_event(&mut self, frames: i64, type_: LV2_URID, body: &[u8]) -> bool {
        let ev_header = std::mem::size_of::<LV2_Atom_Event>();
        let used = std::mem::size_of::<LV2_Atom>() + self.seq().atom.size as usize;
        let total = (ev_header + body.len()).next_multiple_of(8);
        let bytes = packet::words_as_bytes_mut(&mut self.words);
        if used + total > bytes.len() {
            return false;
        }
        let ev = &mut bytes[used..used + total];
        ev.fill(0);
        ev[0..8].copy_from_slice(&frames.to_ne_bytes());
        ev[8..12].copy_from_slice(&(body.len() as u32).to_ne_bytes());
        ev[12..16].copy_from_slice(&type_.to_ne_bytes());
        ev[ev_header..ev_header + body.len()].copy_from_slice(body);
        self.seq().atom.size += total as u32;
        true
    }

    /// 半分を超えて埋まっている。
    fn is_half_full(&mut self) -> bool {
        self.seq().atom.size as usize > self.words.len() * 4
    }

    /// 出力の Sequence の event を時刻と本体で列挙する (`util.h` `LV2_ATOM_SEQUENCE_FOREACH`)。
    /// プラグインが Sequence を書かなかった (Chunk のまま) なら何も返さない。プラグインが名乗る大きさは buffer の
    /// 長さで切る (壊れた `atom.size` で buffer の外を読まない)。
    fn for_each_event(&mut self, urids: &Urids, mut f: impl FnMut(i64, LV2_URID, &[u8])) {
        if self.seq().atom.type_ != urids.atom_sequence {
            return;
        }
        let ev_header = std::mem::size_of::<LV2_Atom_Event>();
        let end = std::mem::size_of::<LV2_Atom>() + self.seq().atom.size as usize;
        let bytes = packet::words_as_bytes_mut(&mut self.words);
        let end = end.min(bytes.len());
        let mut at = std::mem::size_of::<LV2_Atom_Sequence>();
        while at + ev_header <= end {
            let frames = i64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap_or([0; 8]));
            let size = u32::from_ne_bytes(bytes[at + 8..at + 12].try_into().unwrap_or([0; 4])) as usize;
            let type_ = u32::from_ne_bytes(bytes[at + 12..at + 16].try_into().unwrap_or([0; 4]));
            let body_end = at + ev_header + size;
            if body_end > end {
                break;
            }
            f(frames, type_, &bytes[at + ev_header..body_end]);
            at += (ev_header + size).next_multiple_of(8);
        }
    }

    fn ptr(&mut self) -> *mut std::ffi::c_void {
        self.words.as_mut_ptr().cast()
    }
}

/// UI との口と、その読み出しの置き場 (UI を持つプラグインだけ)。
struct UiSide {
    link: DspLink,
    /// UI → DSP の atom を 1 つ読み出す置き場 (ring と同じ大きさ + 8 byte — `packet::read_port_atom`)。
    atom: Vec<u64>,
}

/// プラグインの出した・窓の送った `patch:Set` を取り込む先。
struct PropValues<'a> {
    layout: &'a PortLayout,
    shared: &'a ControlShared,
    patch: &'a mut PatchSide,
    params: &'a mut [FoldedParam],
    control: &'a mut [f32],
    ui_open: bool,
    /// 窓でなく、プラグインの出力から。
    from_plugin: bool,
}

impl PropValues<'_> {
    fn take(&mut self, urids: &Urids, type_: LV2_URID, body: &[u8]) {
        if type_ != urids.atom_object {
            return;
        }
        patch::for_each_value(urids, body, |urid, value| {
            let Some(&slot) = self.layout.prop_slots.get(&urid) else { return };
            let Some(prop) = self.layout.prop(slot) else { return };
            let i = slot as usize - self.layout.ports.len();
            let value = value.clamp(prop.min, prop.max);
            // まだ送っていない値があれば、そちらが後から届く。
            if self.patch.is_queued(i) || self.patch.is_echo(i, value, prop, self.from_plugin) {
                return;
            }
            let shown = self.params[slot as usize].base as f32;
            if self.patch.confirms(i, value, shown, prop) {
                return;
            }
            // 変調の掛かったまま保存した状態を戻すと、変調を足した値を言う。変調が掛かっているかは、処理するまで分からない
            // ([`Lv2AudioHalf::take_restored_values`])。
            if self.patch.restoring && shown.is_finite() {
                self.patch.sent[i] = value;
                return;
            }
            // こちらが聞いた答えなら、動かしたのではない。
            let by_hand = self.ui_open && !(self.from_plugin && self.patch.is_asking());
            self.patch.moved(i, value, by_hand);
            self.params[slot as usize].base = f64::from(value);
            self.control[slot as usize] = value;
            self.shared.note_moved(i, value, by_hand);
        });
    }
}

/// LV2 インスタンス 1 つの audio half。
pub struct Lv2AudioHalf {
    inst: RtInstance,
    /// worker を使うプラグインだけ (`run` の後に応答を渡して `end_run`)。
    worker: Option<WorkerRt>,
    processing: bool,
    layout: Arc<PortLayout>,
    shared: Arc<ControlShared>,
    urids: Urids,
    time_urids: TimeUrids,
    /// 制御ポートの実体と、property に送る値 (index = slot)。確保は 1 回だけ (プラグインはこのアドレスを握る)。
    control: Box<[f32]>,
    /// 変調を畳む前の値と、いまの変調。index = slot。
    params: Box<[FoldedParam]>,
    patch: PatchSide,
    mods: ModLedger,
    audio_in: Vec<Vec<f32>>,
    audio_out: Vec<Vec<f32>>,
    /// 副入力の port ごと・ch ごとの buffer。
    aux_in: Vec<Vec<Vec<f32>>>,
    /// main より後ろの出力の口ごと・ch ごとの buffer。
    aux_out: Vec<Vec<Vec<f32>>>,
    /// CV ポート (入力は無音、出力は捨てる)。`(port, buffer)`。
    cv: Vec<(u32, Vec<f32>)>,
    atoms: Vec<AtomBuf>,
    collected_out_notes: OutNotes,
    transport: TransportTracker,
    position: [u8; POSITION_BODY_MAX],
    ui: Option<UiSide>,
    /// activate した block 長 (`run` に渡してよい最大)。
    max_frames: u32,
}

// SAFETY: `inst` の生ポインタは LV2 の audio class の関数 (`run` / `connect_port`) にだけ使い、AudioHalf の排他契約の
// 中で呼ぶ。他は所有しているデータ。
unsafe impl Send for Lv2AudioHalf {}

impl Lv2AudioHalf {
    /// プラグインが見ている制御ポートの値 (変調を畳んだ後)。
    #[cfg(test)]
    pub(super) fn control_port(&self, port: u32) -> f32 {
        self.control[port as usize]
    }

    pub fn new(
        inst: RtInstance,
        worker: Option<WorkerRt>,
        layout: Arc<PortLayout>,
        shared: Arc<ControlShared>,
        urids: Urids,
        time_urids: TimeUrids,
        ui: Option<(DspLink, usize)>,
    ) -> Self {
        let control: Box<[f32]> = (0..layout.slot_count()).map(|i| shared.get(i as u32).unwrap_or(0.0)).collect();
        let params = control.iter().map(|&v| FoldedParam::new(f64::from(v), 0)).collect();
        let patch = PatchSide::new(layout.ports.len(), layout.props.len());
        let mut atoms = Vec::new();
        let mut cv = Vec::new();
        for p in &layout.ports {
            match p.kind {
                PortKind::Atom { capacity, time, .. } => atoms.push(AtomBuf::new(p.index, p.input, time, capacity)),
                PortKind::Cv => cv.push((p.index, Vec::new())),
                PortKind::Audio | PortKind::Control { .. } | PortKind::Unconnected => {}
            }
        }
        let ui = ui.map(|(link, ring_bytes)| UiSide {
            link,
            atom: vec![0; ring_bytes.div_ceil(8) + 1],
        });
        Self {
            inst,
            worker,
            processing: false,
            layout,
            shared,
            urids,
            time_urids,
            control,
            params,
            patch,
            mods: ModLedger::default(),
            audio_in: Vec::new(),
            audio_out: Vec::new(),
            aux_in: Vec::new(),
            aux_out: Vec::new(),
            cv,
            atoms,
            collected_out_notes: OutNotes::new(),
            transport: TransportTracker::default(),
            position: [0; POSITION_BODY_MAX],
            ui,
            max_frames: 0,
        }
    }

    /// インスタンスを作り直したとき (sample rate の変更)。quiesced window のみ。ポートは次の `on_activate` で繋ぐ
    /// (buffer はまだ確保されていないことがある)。範囲は新しい sample rate で読み直した `layout` に替える。
    pub fn set_instance(&mut self, inst: RtInstance, worker: Option<WorkerRt>, layout: Arc<PortLayout>) {
        self.inst = inst;
        self.worker = worker;
        self.layout = layout;
    }

    /// 状態を戻した後。property の値を写しから取り直す ([`PatchSide::restart`])。quiesced window か publish 前のみ。
    pub fn restart_props(&mut self, resend: bool) {
        let ports = self.layout.ports.len();
        for slot in ports..self.control.len() {
            let value = self.shared.get(slot as u32).unwrap_or(f32::NAN);
            self.control[slot] = value;
            self.params[slot].base = f64::from(value);
        }
        self.patch.restart(resend);
    }

    /// param の番号を決め直した `layout` に替える (ポートの並びは同じ)。publish 前のみ。
    pub fn set_layout(&mut self, layout: Arc<PortLayout>) {
        self.layout = layout;
    }

    /// 全ポートを buffer に繋ぐ (`lv2.h`: `run` の前に全ポートを `connect_port` する。任意接続の型を知らないポートは
    /// NULL)。`on_activate` で buffer を確保した後だけ呼ぶ。
    fn connect_all(&mut self) {
        let Some(connect) = (unsafe { (*self.inst.descriptor).connect_port }) else {
            return;
        };
        let h = self.inst.handle;
        let con = |port: u32, p: *mut std::ffi::c_void| unsafe { connect(h, port, p) };
        let audio = [(&self.layout.main_in, &mut self.audio_in), (&self.layout.main_out, &mut self.audio_out)];
        for (ports, bufs) in audio {
            for (&port, buf) in ports.iter().zip(bufs.iter_mut()) {
                con(port, buf.as_mut_ptr().cast());
            }
        }
        for (ports, bufs) in [(&self.layout.aux_in, &mut self.aux_in), (&self.layout.aux_out, &mut self.aux_out)] {
            for (&port, buf) in ports.iter().flatten().zip(bufs.iter_mut().flatten()) {
                con(port, buf.as_mut_ptr().cast());
            }
        }
        for (port, buf) in &mut self.cv {
            con(*port, buf.as_mut_ptr().cast());
        }
        for a in &mut self.atoms {
            con(a.port, a.ptr());
        }
        for p in &self.layout.ports {
            match p.kind {
                PortKind::Control { .. } => con(p.index, std::ptr::from_mut(&mut self.control[p.index as usize]).cast()),
                PortKind::Unconnected => con(p.index, std::ptr::null_mut()),
                _ => {}
            }
        }
    }

    /// `run` を 1 回 (audio thread の申告の中で) と、その後の worker の応答 / `end_run`。
    fn run(&mut self, frames: u32) {
        let Some(run) = (unsafe { (*self.inst.descriptor).run }) else {
            return;
        };
        let h = self.inst.handle;
        let worker = &mut self.worker;
        as_audio_thread(|| {
            unsafe { run(h, frames) };
            if let Some(w) = worker {
                w.after_run(h);
            }
        });
    }

    /// main thread の書き換えと、ホストが値を決めるポート (`lv2:freeWheeling`) を `control` へ入れ、atom を戻す。
    fn prepare_run(&mut self) {
        if self.shared.dirty.swap(false, Ordering::Acquire) {
            for &i in &self.layout.control_inputs {
                if let Some(v) = self.shared.get(i) {
                    self.control[i as usize] = v;
                    self.params[i as usize].base = f64::from(v);
                }
            }
        }
        let freewheel = self.shared.freewheel.load(Ordering::Relaxed);
        for &i in &self.layout.freewheel_inputs {
            self.control[i as usize] = f32::from(u8::from(freewheel));
        }
        let urids = self.urids;
        for a in &mut self.atoms {
            a.reset(&urids);
        }
    }

    /// 入力の制御ポートの基準値を決める (automation の値)。写しにも書く (保存・UI へ戻す値)。
    fn set_base(&mut self, port: u32, value: f64) {
        let Some((min, max)) = self.layout.param_range(port) else {
            return;
        };
        #[allow(clippy::cast_possible_truncation)]
        let v = (value as f32).clamp(min, max);
        self.params[port as usize].base = f64::from(v);
        self.shared.store(port, v);
    }

    #[allow(clippy::cast_possible_truncation)]
    /// param の event を制御ポートへ (LV2 の制御ポートは block 単位 — 同じ buffer の後の event が勝つ)。
    fn apply_params(&mut self, param_events: &[TimedParamEvent]) {
        let epoch = self.mods.begin();
        let is_mod = |e: &&TimedParamEvent| e.kind == ParamEventKind::Mod && e.note_id < 0;
        for port in param_events.iter().filter(is_mod).filter_map(|e| self.layout.ids.port(e.param_id)) {
            self.params[port as usize].mark(port, &mut self.mods);
        }
        // 変調が来なくなった param は基準値に戻す (`control` は最後に畳んだ値のまま)。
        let Self { mods, params, control, patch, .. } = self;
        mods.settle(|port, epoch| {
            let p = &params[port as usize];
            if !p.is_modulated(epoch) {
                control[port as usize] = p.base as f32;
                patch.touch(port);
            }
            p.is_modulated(epoch)
        });
        for ev in param_events.iter().filter(|e| e.kind == ParamEventKind::Value || is_mod(e)) {
            let Some(port) = self.layout.ids.port(ev.param_id) else { continue };
            let Some((min, max)) = self.layout.param_range(port).map(|(min, max)| (f64::from(min), f64::from(max))) else {
                continue;
            };
            let i = port as usize;
            let held = self.held_in_ui(ev.param_id) || self.patch.in_hand(port);
            match ev.kind {
                ParamEventKind::Value => self.set_base(port, ev.value),
                // 変調は正規化 offset。LV2 の制御ポートに非破壊の変調の口は無いので、基準値に畳む。
                ParamEventKind::Mod => self.params[i].set_offset(ev.value * (max - min)),
            }
            // UI で掴んでいる間は畳まない (手で動かしている値をそのまま鳴らす — r.md #140)。
            if held && ev.kind == ParamEventKind::Mod {
                continue;
            }
            self.control[i] = self.params[i].value(epoch, held, (min, max)) as f32;
            self.patch.touch(port);
        }
        if std::mem::take(&mut self.patch.restoring) {
            self.take_restored_values();
        }
    }

    /// 状態を戻したときにプラグインの言った値を取り込む。これから送る値のある物 (変調・レーン) は、控えの値のままにする。
    #[allow(clippy::cast_possible_truncation)]
    fn take_restored_values(&mut self) {
        let ports = self.layout.ports.len();
        for (i, prop) in self.layout.props.iter().enumerate() {
            let p = &mut self.params[ports + i];
            if !self.patch.is_queued(i) && self.patch.differs(i, p.base as f32, prop) {
                let value = self.patch.sent[i];
                p.base = f64::from(value);
                self.control[ports + i] = value;
                self.shared.note_moved(i, value, false);
            }
        }
    }

    fn held_in_ui(&self, param_id: u32) -> bool {
        self.ui.as_ref().is_some_and(|u| u.link.gestures.is_held(param_id))
    }

    /// transport が連続していなければ `time:Position` を、それを受ける atom 入力の頭 (frame 0) に積む
    /// (`super::time`)。note より先に積む (Sequence は時刻順)。
    fn write_transport(&mut self, transport: &TransportContext, frames: u32) {
        if !self.layout.has_time_input {
            return;
        }
        let Some(len) = self.transport.update(transport, frames, &self.time_urids, &mut self.position) else {
            return;
        };
        let object = self.time_urids.atom_object;
        for a in self.atoms.iter_mut().filter(|a| a.time) {
            a.append_event(0, object, &self.position[..len]);
        }
    }

    /// 変わった property の値を、`patch:Message` を受ける atom 入力の頭に積む。note の分を空けておき、残りは次の buffer へ。
    fn write_props(&mut self) {
        let Some(port) = self.layout.patch_in else { return };
        let window = self.ui.as_ref().map_or(0, |ui| ui.link.window.load(Ordering::Acquire));
        self.patch.paused = crate::user_edit::is_window_pressed(window);
        if self.patch.paused {
            return;
        }
        let Some(buf) = self.atoms.iter_mut().find(|a| a.port == port) else { return };
        let urids = self.urids;
        self.patch.send(&urids, &self.layout.props, &self.control, |body| {
            !buf.is_half_full() && buf.append_event(0, urids.atom_object, body)
        });
    }

    fn ui_is_open(&self) -> bool {
        self.ui.as_ref().is_some_and(|ui| ui.link.ui_open.load(Ordering::Acquire))
    }

    /// プラグインの出した property の値を取り込む。
    fn read_props(&mut self) {
        if self.layout.props.is_empty() {
            return;
        }
        let ui_open = self.ui_is_open();
        let urids = self.urids;
        let Self { layout, shared, patch, params, control, atoms, .. } = self;
        let mut values = PropValues { layout, shared, patch, params, control, ui_open, from_plugin: true };
        for a in atoms.iter_mut().filter(|a| !a.input) {
            a.for_each_event(&urids, |_, type_, body| values.take(&urids, type_, body));
        }
    }

    /// UI が送った atom のメッセージを、その atom 入力の頭 (frame 0) に積む。積んだか。
    fn write_ui_atoms(&mut self) -> bool {
        let ui_open = self.ui_is_open();
        let urids = self.urids;
        let Self { ui, layout, shared, patch, params, control, atoms, .. } = self;
        let Some(ui) = ui else {
            return false;
        };
        let mut values = PropValues { layout, shared, patch, params, control, ui_open, from_plugin: false };
        if ui.link.from_ui.is_empty() {
            return false;
        }
        ui.link.taking.store(true, Ordering::Release);
        while let Some((port, atom)) = packet::read_port_atom(&mut ui.link.from_ui, &mut ui.atom) {
            let type_ = u32::from_ne_bytes([atom[4], atom[5], atom[6], atom[7]]);
            let body = &atom[std::mem::size_of::<LV2_Atom>()..];
            if let Some(a) = atoms.iter_mut().find(|a| a.input && a.port == port)
                && a.append_event(0, type_, body)
            {
                values.take(&urids, type_, body);
            }
        }
        true
    }

    /// [`Self::write_ui_atoms`] が積んだ atom を、`run` が受け取った。
    fn ui_atoms_taken(&mut self) {
        if let Some(worker) = &self.worker {
            worker.note_edits_taken();
        }
        if let Some(ui) = &self.ui {
            ui.link.taking.store(false, Ordering::Release);
        }
    }

    /// atom 出力の event を UI へ (UI が開いている間だけ。入らなければ捨てる — 次の buffer がまた送る)。param の外の状態が
    /// 変わったという知らせ (`state:StateChanged`) は、ホストも見る。
    fn forward_atoms_to_ui(&mut self) {
        let Some(ui) = &mut self.ui else {
            return;
        };
        if !ui.link.ui_open.load(Ordering::Acquire) {
            return;
        }
        let urids = self.urids;
        let to_ui = &mut ui.link.to_ui;
        for a in self.atoms.iter_mut().filter(|a| !a.input) {
            let port = a.port;
            a.for_each_event(&urids, |_, type_, body| {
                if type_ == urids.atom_object && body.get(4..8) == Some(&urids.state_changed.to_ne_bytes()) {
                    ui.link.state_changed.store(true, Ordering::Release);
                }
                let _ = packet::write_port_atom(to_ui, port, type_, body);
            });
        }
    }

    fn write_notes(&mut self, events: &[TimedNoteEvent], frames: u32) {
        let Some(port) = self.layout.midi_in else {
            return;
        };
        let midi_event = self.urids.midi_event;
        let Some(buf) = self.atoms.iter_mut().find(|a| a.port == port) else {
            return;
        };
        for ev in events {
            let time = i64::from(ev.time.min(frames.saturating_sub(1)));
            match ev.event {
                NoteTransition::On { key, velocity, .. } => {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let vel = (velocity * 127.0).round().clamp(1.0, 127.0) as u8;
                    buf.append_event(time, midi_event, &[0x90, key & 0x7f, vel]);
                }
                NoteTransition::Off { key, .. } => {
                    buf.append_event(time, midi_event, &[0x80, key & 0x7f, 0]);
                }
                // 出力側だけの通知 (`NoteTransition::End`)。入力には送らない。
                NoteTransition::End { .. } => {}
            }
        }
    }

    fn read_notes(&mut self, frames: u32) {
        self.collected_out_notes.begin();
        let Some(port) = self.layout.midi_out else {
            return;
        };
        let urids = self.urids;
        let out = &mut self.collected_out_notes;
        let Some(buf) = self.atoms.iter_mut().find(|a| a.port == port) else {
            return;
        };
        buf.for_each_event(&urids, |t, type_, body| {
            if type_ == urids.midi_event {
                out.midi(u32::try_from(t.max(0)).unwrap_or(0).min(frames.saturating_sub(1)), 0, body);
            }
        });
    }

    /// 出力の制御ポートの値を写しへ (latency / メーター)。
    fn publish_outputs(&self) {
        for &i in &self.layout.control_outputs {
            self.shared.store(i, self.control[i as usize]);
        }
    }
}

impl AudioProcessorHalf for Lv2AudioHalf {
    fn process(
        &mut self,
        frames: u32,
        events: &[TimedNoteEvent],
        param_events: &[TimedParamEvent],
        input_audio: &[&[f32]],
        aux_inputs: &[AuxInputBuf<'_>],
        transport: &TransportContext,
    ) -> Result<bool> {
        anyhow::ensure!(self.processing, "plugin not processing");
        anyhow::ensure!(frames <= self.max_frames, "LV2: {frames} frames exceed the activated block length");
        let n = frames as usize;
        self.prepare_run();
        self.apply_params(param_events);
        copy_input_planar(&mut self.audio_in, input_audio, n);
        copy_aux_inputs_planar(&mut self.aux_in, aux_inputs, n);
        self.write_transport(transport, frames);
        self.write_props();
        let from_ui = self.write_ui_atoms();
        self.write_notes(events, frames);
        self.run(frames);
        if from_ui {
            self.ui_atoms_taken();
        }
        self.read_props();
        self.patch.clock += u64::from(frames);
        self.read_notes(frames);
        self.forward_atoms_to_ui();
        self.publish_outputs();
        // LV2 の `run` は何も返さない。
        Ok(true)
    }

    fn output_buffer(&self, channel: usize) -> Option<&[f32]> {
        self.audio_out.get(channel).map(Vec::as_slice)
    }

    fn aux_output_buffer(&self, port: usize, channel: usize) -> Option<&[f32]> {
        self.aux_out.get(port.checked_sub(1)?)?.get(channel).map(Vec::as_slice)
    }

    fn drain_out_notes_into(&mut self, out: &mut Vec<TimedNoteEvent>) {
        self.collected_out_notes.drain_into(out);
    }

    /// buffer を確保して全ポートを繋ぎ、`run(0)` で出力の制御ポート (latency 等) を埋める (`lv2.h` `run`: 「when
    /// sample_count is 0, the plugin should update any output ports that represent a single instant in time … useful
    /// for latent plugins」)。main half の LV2 `activate` の直後、quiesced window か publish 前に呼ばれる。
    fn on_activate(&mut self, sample_rate: f64, max_frames: u32) {
        let mf = max_frames as usize;
        self.max_frames = max_frames;
        self.audio_in = alloc_planar(self.layout.main_in.len(), mf).0;
        self.audio_out = alloc_planar(self.layout.main_out.len(), mf).0;
        let per_port = |ports: &[Vec<u32>]| ports.iter().map(|ports| alloc_planar(ports.len(), mf).0).collect();
        (self.aux_in, self.aux_out) = (per_port(&self.layout.aux_in), per_port(&self.layout.aux_out));
        for (_, buf) in &mut self.cv {
            *buf = vec![0.0; mf];
        }
        self.transport.reset(sample_rate);
        self.patch.set_sample_rate(sample_rate);
        self.connect_all();
        self.prepare_run();
        self.run(0);
        self.read_props();
        self.publish_outputs();
    }

    fn set_processing(&mut self, on: bool) {
        self.processing = on;
        self.collected_out_notes.forget_sounding();
    }
}
