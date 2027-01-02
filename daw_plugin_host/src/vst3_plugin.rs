#![allow(unsafe_op_in_unsafe_fn)]

//! VST3 plugin wrapper.
//!
//! Split-half (`docs/plan_arch_refactor.md` §6): [`Vst3Plugin`] is the
//! main-thread half (lifecycle / GUI / state / ARA / params), and
//! [`Vst3AudioHalf`] is the audio-thread half (everything `process()`
//! touches). The audio half holds a **non-owning** `IAudioProcessor`
//! pointer (`ComRef` at call time, no refcount) so a stale registry
//! snapshot dropping its `Arc<AudioHalf>` after the main half unloaded the
//! DSO never calls `Release()` into unmapped code — the pointer is only
//! *used* inside dispatch windows, which the quiesce protocol serializes
//! against teardown.
//!
//! Cross-half shared state is limited to lock-free primitives:
//! `GuiParamEdits` (GUI → DSP edits, `crate::gui_param_edits`), the render-mode flag, and the
//! one-shot diagnostic flags drained by `stop_processing`.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use anyhow::{Context, Result};
use common::plugin_preset::PresetAddr;
use common::protocol::{RenderMode, TailLength};
use crate::module_cache::{ModuleCache, Vst3Module};
use crate::vst3_scan::{c_array_to_string, tuid_to_hex, utf16_buf_to_string};
use vst3::{
    ComPtr, ComRef, ComWrapper, 
    Steinberg::{
        IBStream, IPlugView, IPlugViewContentScaleSupport,
        IPlugViewContentScaleSupportTrait, IPlugViewTrait, IPluginFactory,
        ViewRect, kNotImplemented, kResultOk, kResultTrue,
        Vst::{
            AudioBusBuffers, AudioBusBuffers__type0, BusDirection, BusInfo,
            Event, Event__type0, Event_, IAudioProcessor, IAudioProcessorTrait, IComponent,
            IComponentTrait, IEditController,
            IComponentHandler, IEditControllerTrait, IEventList, IParameterChanges, NoteOffEvent,
            NoteOnEvent, ParameterInfo, ParameterInfo_::ParameterFlags_, ProcessContext,
            ProcessData, ProcessSetup,
            SpeakerArr, SpeakerArrangement,
        },
    },
};

use crate::audio_thread::as_audio_thread;
use crate::plugin_instance::{
    AudioHalf, AudioProcessorHalf, EditorSizer, HostCallbacks, IdleRate, LoadedPlugin, NoteTransition,
    Processing, ResizableProbe, TimedNoteEvent,
};
use crate::process_scaffold::{
    self, AudioPorts, TransportBlock, alloc_planar, alloc_planar_ports, copy_aux_inputs_planar,
    copy_input_planar, refresh_ptrs, refresh_ptrs_ports,
};
use crate::vst3_events::{Vst3InEventList, Vst3OutEventList};
use crate::vst3_host::{Vst3ComponentHandler, Vst3PlugFrame};
use crate::vst3_parts::{Vst3Parts, is_realtime_only, select_audio_class, set_controller_state};
use crate::gui_param_edits::{self, GuiParamEdits};
use crate::param_board::ParamBoard;
use crate::param_text;
use crate::vst3_controller_feed::{ControllerFeed, Vst3OutParamChanges};
use crate::vst3_preset::Vst3Preset;
use crate::vst3_params::{MAX_EDITS_PER_BUFFER, ParamFold, Vst3InParamChanges};
use crate::out_notes::OutNotes;
use crate::{vst3_enums, vst3_stream::{Vst3ReadStream, component_state, controller_state, restore_controller_state}};

// ====================================================================
// Audio half
// ====================================================================

/// Audio-thread half of a VST3 instance: every field `process()` reads or
/// writes. Buffers are (re)allocated by `on_activate` from the plugin-main
/// thread inside a quiesced window.
pub struct Vst3AudioHalf {
    /// Non-owning `IAudioProcessor` pointer (owning `ComPtr` lives on the
    /// main half). Wrapped as a borrowed `ComRef` per call — never
    /// AddRef'd/Release'd here, so this half's Drop never calls into the
    /// (possibly unloaded) DSO.
    audio_raw: *mut IAudioProcessor,
    /// Defensive gate mirroring the main half's `processing` flag.
    processing: Processing,
    sample_rate: f64,
    /// VST3 requires `numOutputs` == total output bus count; multi-output synths
    /// (Surge XT) otherwise mismatch and emit no main output.
    ports: AudioPorts,
    input_buffers: Vec<Vec<f32>>,
    input_ptrs: Vec<*mut f32>,
    output_buffers: Vec<Vec<f32>>,
    output_ptrs: Vec<*mut f32>,
    aux_input_buffers: Vec<Vec<Vec<f32>>>,
    aux_input_ptrs: Vec<Vec<*mut f32>>,
    extra_output_buffers: Vec<Vec<Vec<f32>>>,
    extra_output_ptrs: Vec<Vec<*mut f32>>,
    process_input_bufs: Vec<AudioBusBuffers>,
    process_output_bufs: Vec<AudioBusBuffers>,
    /// Scratch buffer for input events fed to the plugin this tick.
    in_event_buffer: Vec<Event>,
    /// Events the plugin emitted during the previous `process()`.
    collected_out_notes: OutNotes,
    /// Reusable host-side COM objects fed to the plugin every `process()`
    /// (no per-buffer heap alloc). These are Rust-owned vtables — their
    /// Drop never calls into the plugin DSO.
    in_event_list: ComWrapper<Vst3InEventList>,
    out_event_list: ComWrapper<Vst3OutEventList>,
    in_param_changes: ComWrapper<Vst3InParamChanges>,
    out_param_changes: ComWrapper<Vst3OutParamChanges>,
    /// automation / 変調 / 窓の編集を、プラグインへ渡す値の列に畳む。
    params: ParamFold,
    /// GUI → DSP parameter-edit bridge (shared with `Vst3ComponentHandler`).
    gui_param_edits: Arc<GuiParamEdits>,
    /// Pre-allocated scratch for `gui_param_edits.take_into`.
    gui_edit_scratch: Vec<(u32, f64)>,
    /// One-shot diagnostics, shared with the main half which logs them from
    /// `stop_processing()` (off the RT path).
    param_pool_overflowed: Arc<AtomicBool>,
    process_status_err: Arc<AtomicI32>,
    /// 最後の `setupProcessing` に渡した `processMode`。`process()` にも同じ値を渡す
    /// (`ivstaudioprocessor.h`: 切り替えは `setupProcessing` で知らせる)。書くのは main half の activate。
    process_mode: Arc<AtomicI32>,
    /// Transport block the plugin reads via `ProcessData.processContext`.
    process_context: ProcessContext,
    /// [`AudioProcessorHalf::set_ara_idle`]。
    ara_idle: bool,
    /// controller が processor と同じオブジェクト (値を渡すと、DSP の値も書き換えうる)。
    controller_is_processor: bool,
}

// SAFETY: the raw processor pointer is only used inside the AudioHalf
// exclusive-access windows; ComWrapper fields are host-owned Rust objects.
unsafe impl Send for Vst3AudioHalf {}

impl Vst3AudioHalf {
    /// `ivstaudioprocessor.h` の `setProcessing`: 処理の thread から呼んでよい。
    fn tell_processing(&self, on: u8) {
        // SAFETY: `process()` と同じ (dispatch の間、`audio_raw` は生きている)。
        if let Some(audio) = unsafe { ComRef::<IAudioProcessor>::from_raw(self.audio_raw) } {
            as_audio_thread(|| unsafe { audio.setProcessing(on) });
        }
    }

    /// 休んでいれば、処理を始める。
    fn wake(&mut self) -> Result<()> {
        anyhow::ensure!(self.processing != Processing::Stopped, "VST3 plugin not processing");
        if self.processing == Processing::Resting {
            // 断るのは `start_processing` で見てある (`kNotImplemented` は、いつでも処理できる物)。
            self.tell_processing(1);
            self.processing = Processing::Running;
        }
        Ok(())
    }
}

impl AudioProcessorHalf for Vst3AudioHalf {
    fn process(
        &mut self,
        frames: u32,
        events: &[TimedNoteEvent],
        param_events: &[crate::plugin_instance::TimedParamEvent],
        input_audio: &[&[f32]],
        aux_inputs: &[crate::plugin_instance::AuxInputBuf<'_>],
        transport: &crate::plugin_instance::TransportContext,
    ) -> Result<bool> {
        self.wake()?;
        if self.ara_idle {
            // region の無い ARA instance は呼ばずに無音を返す (`AudioProcessorHalf::set_ara_idle`)。
            let n = frames as usize;
            process_scaffold::silence_planar(&mut self.output_buffers, n);
            process_scaffold::silence_planar_ports(&mut self.extra_output_buffers, n);
            return Ok(true);
        }

        // --- Copy inputs / aux inputs and refresh channel pointers
        // (format-independent scaffold).
        let n = frames as usize;
        copy_input_planar(&mut self.input_buffers, input_audio, n);
        refresh_ptrs(&mut self.input_buffers, &mut self.input_ptrs);
        copy_aux_inputs_planar(&mut self.aux_input_buffers, aux_inputs, n);
        refresh_ptrs_ports(&mut self.aux_input_buffers, &mut self.aux_input_ptrs);
        refresh_ptrs(&mut self.output_buffers, &mut self.output_ptrs);
        refresh_ptrs_ports(&mut self.extra_output_buffers, &mut self.extra_output_ptrs);

        // --- Build Event buffer and hand it to the reusable input list.
        self.in_event_buffer.clear();
        for te in events {
            // r.md #117: `End` は出力側専用 (VST3 には無い)。
            if matches!(te.event, NoteTransition::End { .. }) {
                continue;
            }
            self.in_event_buffer.push(encode_event(te));
        }
        self.in_event_list.set_events(&self.in_event_buffer);
        self.collected_out_notes.begin();

        // --- Parameter changes: GUI edits (r.md #4: controller `performEdit`, queued by
        // `Vst3ComponentHandler` on the UI thread) + automation / modulation.
        self.gui_edit_scratch.clear();
        self.gui_param_edits.take_into(&mut self.gui_edit_scratch);
        let folded = self.params.fold(&self.gui_edit_scratch, param_events, &self.gui_param_edits.gestures);
        if self.in_param_changes.set_changes(folded) {
            // RT path: raise the flag only; the log happens once in
            // `stop_processing()` on the main half.
            self.param_pool_overflowed.store(true, Ordering::Relaxed);
        }
        if self.controller_is_processor || !transport.is_playing {
            self.params.hold_back_modulated(param_events);
        }

        // `to_com_ptr` only bumps refcounts of host-owned objects (no heap
        // alloc); the ComPtrs' Drop at end-of-scope balances the addRef.
        let in_list_ptr = self
            .in_event_list
            .to_com_ptr::<IEventList>()
            .context("Vst3InEventList has no IEventList")?;
        let out_list_ptr = self
            .out_event_list
            .to_com_ptr::<IEventList>()
            .context("Vst3OutEventList has no IEventList")?;
        let in_param_changes_ptr = self
            .in_param_changes
            .to_com_ptr::<IParameterChanges>()
            .context("Vst3InParamChanges has no IParameterChanges")?;
        let out_param_changes_ptr = self
            .out_param_changes
            .to_com_ptr::<IParameterChanges>()
            .context("Vst3OutParamChanges has no IParameterChanges")?;

        // --- Assemble AudioBusBuffers (main + aux inputs / main + extras).
        self.process_input_bufs.clear();
        // 後続の port があれば 0ch の先頭も渡す (添字 = 宣言順を保つ)。
        if self.ports.input > 0 || !self.ports.aux_in.is_empty() {
            self.process_input_bufs.push(AudioBusBuffers {
                numChannels: self.ports.input as i32,
                silenceFlags: 0,
                __field0: AudioBusBuffers__type0 {
                    channelBuffers32: self.input_ptrs.as_mut_ptr(),
                },
            });
        }
        for bus_idx in 0..self.ports.aux_in.len() {
            self.process_input_bufs.push(AudioBusBuffers {
                numChannels: self.ports.aux_in[bus_idx] as i32,
                silenceFlags: 0,
                __field0: AudioBusBuffers__type0 {
                    channelBuffers32: self.aux_input_ptrs[bus_idx].as_mut_ptr(),
                },
            });
        }
        self.process_output_bufs.clear();
        // 後続の port があれば 0ch の先頭も渡す (添字 = 宣言順を保つ)。
        if self.ports.output > 0 || !self.ports.aux_out.is_empty() {
            self.process_output_bufs.push(AudioBusBuffers {
                numChannels: self.ports.output as i32,
                silenceFlags: 0,
                __field0: AudioBusBuffers__type0 {
                    channelBuffers32: self.output_ptrs.as_mut_ptr(),
                },
            });
        }
        for bus_idx in 0..self.ports.aux_out.len() {
            self.process_output_bufs.push(AudioBusBuffers {
                numChannels: self.ports.aux_out[bus_idx] as i32,
                silenceFlags: 0,
                __field0: AudioBusBuffers__type0 {
                    channelBuffers32: self.extra_output_ptrs[bus_idx].as_mut_ptr(),
                },
            });
        }

        // --- Transport (shared TransportBlock — 非有限 sanitize 込み。旧
        // 実装は VST3 側だけ projectTimeMusic を無検査で渡していた)。
        let b = TransportBlock::derive(transport, self.sample_rate);
        self.process_context.sampleRate = self.sample_rate;
        self.process_context.tempo = b.bpm;
        self.process_context.timeSigNumerator = i32::from(b.tsig_num);
        self.process_context.timeSigDenominator = i32::from(b.tsig_denom);
        // `projectTimeSamples` derives from the same beat position as
        // `projectTimeMusic` (the engine leaves `steady_time` at 0), keeping the
        // two consistent with each other and with the ARA playback regions.
        // Without this, ARA plug-ins (Melodyne) see a frozen position 0 and
        // render the region's first frame forever.
        //
        // r.md #87: この拍は**行のタイムライン** (`TransportBlock` の doc)。ただし
        // ARA を bind した instance は song 時間に固定される
        // (`PluginEntry::transport_pinned_to_song`) — playback region が song 時間に
        // 置かれているため。結果として **ARA を挿した行をランチャーで撃っても
        // ARA 側はアレンジを鳴らし続ける**: ARA のセル対応は未実装で (計画書に項目が
        // 無く per-cell の playback region を切る設計判断が要る)、ここは従来の挙動を
        // 保つ方に倒してある。
        self.process_context.projectTimeSamples = b.pos_samples;
        self.process_context.continousTimeSamples = b.pos_samples;
        self.process_context.projectTimeMusic = b.pos_beats;
        self.process_context.barPositionMusic = b.bar_start_beats;
        self.process_context.cycleStartMusic = b.loop_start_beats;
        self.process_context.cycleEndMusic = b.loop_end_beats;
        let mut state = vst3_enums::CTX_TEMPO_VALID
            | vst3_enums::CTX_TIME_SIG_VALID
            | vst3_enums::CTX_PROJECT_TIME_MUSIC_VALID
            | vst3_enums::CTX_BAR_POSITION_VALID
            | vst3_enums::CTX_CYCLE_VALID
            | vst3_enums::CTX_CONT_TIME_VALID;
        if b.is_playing {
            state |= vst3_enums::CTX_PLAYING;
        }
        if b.cycle_active {
            state |= vst3_enums::CTX_CYCLE_ACTIVE;
        }
        self.process_context.state = state;

        let num_inputs = self.process_input_bufs.len() as i32;
        let inputs_ptr = if self.process_input_bufs.is_empty() {
            std::ptr::null_mut()
        } else {
            self.process_input_bufs.as_mut_ptr()
        };
        // param だけを渡す呼び出しは、音の口を 1 つも渡さない。
        let audio_ports = frames > 0;
        let mut data = ProcessData {
            processMode: self.process_mode.load(Ordering::Relaxed),
            symbolicSampleSize: vst3_enums::SAMPLE_32,
            numSamples: frames as i32,
            numInputs: if audio_ports { num_inputs } else { 0 },
            numOutputs: if audio_ports { self.process_output_bufs.len() as i32 } else { 0 },
            inputs: if audio_ports { inputs_ptr } else { std::ptr::null_mut() },
            outputs: if self.process_output_bufs.is_empty() || !audio_ports {
                std::ptr::null_mut()
            } else {
                self.process_output_bufs.as_mut_ptr()
            },
            inputParameterChanges: in_param_changes_ptr.as_ptr(),
            outputParameterChanges: out_param_changes_ptr.as_ptr(),
            inputEvents: in_list_ptr.as_ptr(),
            outputEvents: out_list_ptr.as_ptr(),
            processContext: &mut self.process_context,
        };
        // SAFETY: `audio_raw` is valid for the duration of this dispatch
        // window (AudioHalf contract — teardown quiesces first). ComRef is
        // borrowed: no AddRef/Release.
        let audio = unsafe { ComRef::<IAudioProcessor>::from_raw(self.audio_raw) }
            .context("IAudioProcessor pointer is null")?;
        let status = unsafe { audio.process(&mut data) };
        if status != kResultOk {
            // Record (don't log) on the RT thread; the warning fires once
            // (off-RT) from `stop_processing()`.
            self.process_status_err.store(status, Ordering::Relaxed);
        }

        // Drain collected events before the ComPtrs drop.
        self.out_event_list.drain_into(&mut self.collected_out_notes);

        // `kResultOk` 以外でも出力は使う: VST3 には「使うな」の決まりが無く (`ivstaudioprocessor.h` の `process`)、音を
        // 書いたうえで別の値を返すプラグインを黙らせないため。
        Ok(true)
    }

    fn output_buffer(&self, channel: usize) -> Option<&[f32]> {
        self.output_buffers.get(channel).map(|v| v.as_slice())
    }

    /// パラアウト: ports `1..` are the extra (non-main) buses.
    fn aux_output_buffer(&self, port: usize, channel: usize) -> Option<&[f32]> {
        self.extra_output_buffers.get(port.checked_sub(1)?)?.get(channel).map(Vec::as_slice)
    }

    fn drain_out_notes_into(&mut self, out: &mut Vec<TimedNoteEvent>) {
        self.collected_out_notes.drain_into(out);
    }

    fn set_ara_idle(&mut self, idle: bool) {
        self.ara_idle = idle;
    }

    fn ara_idle(&self) -> bool {
        self.ara_idle
    }

    fn on_activate(&mut self, sample_rate: f64, max_frames: u32) {
        let mf = max_frames as usize;
        self.sample_rate = sample_rate;
        self.gui_param_edits.gestures.clear();
        (self.input_buffers, self.input_ptrs) = alloc_planar(self.ports.input as usize, mf);
        (self.output_buffers, self.output_ptrs) = alloc_planar(self.ports.output as usize, mf);
        (self.aux_input_buffers, self.aux_input_ptrs) =
            alloc_planar_ports(&self.ports.aux_in, mf);
        (self.extra_output_buffers, self.extra_output_ptrs) =
            alloc_planar_ports(&self.ports.aux_out, mf);
        self.process_input_bufs = Vec::with_capacity(1 + self.ports.aux_in.len());
        self.process_output_bufs = Vec::with_capacity(1 + self.ports.aux_out.len());
        // Prime the transport block so the very first `process()` already
        // sees `kPlaying` — some plugins (SynthMaster 3) refuse to output
        // anything when `processContext` is null or lacks `kPlaying`.
        self.process_context.state =
            vst3_enums::CTX_PLAYING | vst3_enums::CTX_TEMPO_VALID | vst3_enums::CTX_TIME_SIG_VALID;
        self.process_context.sampleRate = sample_rate;
        self.process_context.tempo = 120.0;
        self.process_context.timeSigNumerator = 4;
        self.process_context.timeSigDenominator = 4;
    }

    fn on_deactivate(&mut self) {
        self.output_buffers.clear();
        self.output_ptrs.clear();
        self.extra_output_buffers.clear();
        self.extra_output_ptrs.clear();
        self.process_output_bufs.clear();
    }

    fn set_processing(&mut self, on: bool) {
        self.processing = on.into();
        self.collected_out_notes.forget_sounding();
    }

    fn rest(&mut self) {
        if self.processing != Processing::Running {
            return;
        }
        // `ivstaudioprocessor.h`: 「this could be used to reset some buffers (like Delay line or Reverb)」。
        self.tell_processing(0);
        self.collected_out_notes.forget_sounding();
        self.processing = Processing::Resting;
    }

    fn resting(&self) -> bool {
        self.processing == Processing::Resting
    }
}

// ====================================================================
// Main half
// ====================================================================

/// A loaded VST3 plugin (main half: the IComponent + the associated
/// IEditController for GUI/state). Field drop order is **declaration
/// order**, so `_library` is declared LAST: every ComPtr's `Release()`
/// (which calls back into the DSO) must run before the `Library` Drop
/// unloads the DSO.
pub struct Vst3Plugin {
    id: String,
    name: String,
    path: PathBuf,

    /// `terminate` と、つないだ口の後始末を持つ。下の ComPtr より先に落とす。
    parts: Vst3Parts,

    // ComPtrs into the plugin. Drop runs `Release()` which calls into
    // the DSO — must precede `_library` drop below.
    component: ComPtr<IComponent>,
    audio: ComPtr<IAudioProcessor>,
    /// Either == component (single-component plugin) or a distinct object
    /// retrieved via factory.createInstance for the controller CID.
    controller: ComPtr<IEditController>,

    // Host-side classes given to the plugin. Held to keep them alive.
    component_handler: ComWrapper<Vst3ComponentHandler>,

    /// ARA session bound to this instance, if any.
    ara: Option<crate::ara::session::AraSession>,
    /// この instance を ARA の document に bind したことがあるか (bind は instance が死ぬまで解けない。
    /// session を畳んだ後も `true` のまま — `crate::ara::is_idle`)。
    ara_bound: bool,
    /// Last activate params (ARA setup の deactivate → reactivate 用)。
    last_activate: Option<(f64, u32, u32)>,

    active: bool,
    processing: bool,
    /// 最後に activate したときの音の口 (audio half が同じ物を持つ)。
    ports: AudioPorts,
    /// つながっている追加の入力 (bit n = bus n + 1) と、そのうち最後の activate で動かした物。
    wired_inputs: u8,
    active_inputs: u8,
    /// param の単位 (`ParameterInfo::units`、あるものだけ)。一覧を読むたびに読み直す。
    param_units: std::cell::RefCell<std::collections::HashMap<u32, String>>,

    /// Cross-half shared diagnostics (audio half stores, this half drains).
    gui_param_edits: Arc<GuiParamEdits>,
    controller_feed: Arc<ControllerFeed>,
    param_board: Arc<ParamBoard>,
    param_pool_overflowed: Arc<AtomicBool>,
    process_status_err: Arc<AtomicI32>,
    /// 書き出しと伝えない: 実時間でしか動かないと名乗るか、`kOffline` を断った。
    realtime_only: bool,
    /// 次の activate で渡す `processMode` と、いまの activate で渡した物。
    wanted_mode: i32,
    process_mode: Arc<AtomicI32>,

    // --- GUI state -----------------------------------------------------
    view: Option<ComPtr<IPlugView>>,
    /// エディタを初めて開くときに作る ([`Vst3Module::plug_frame`])。
    plug_frame: Option<ComWrapper<Vst3PlugFrame>>,
    callbacks: Arc<HostCallbacks>,
    gui_attached: std::cell::Cell<bool>,
    /// r.md #65: `view` の生ポインタをエディタ窓の event の処理へ貸してよいか。
    /// `gui_create_embedded` で立て、**`gui_destroy` の先頭**で落とす。
    /// [`Vst3Sizer`] はこれを見て `removed()` 済みの view を二度と触らない
    /// (view の所有はこの struct 1 箇所 = SSoT のまま、AddRef を増やさない)。
    view_alive: Arc<AtomicBool>,
    /// r.md #65: attach 中のエディタコンテナの窓 id (`0` = 未 attach)。
    /// `Vst3PlugFrame::resizeView` が同期で窓を直すために読む。
    editor_window_id: Arc<std::sync::atomic::AtomicU64>,
    /// r.md #160: エディタ窓が開いている間 (`HostCallbacks::editor_session` の写し)。
    editor_session: crate::user_edit::EditorSession,

    /// Audio half (shared with the worker registry via `audio_half()`).
    /// Its Drop never calls into the DSO (non-owning processor pointer),
    /// so a stale registry snapshot outliving this struct is benign.
    audio_half: Arc<AudioHalf>,

    /// 共有モジュール (`dlopen` + `ModuleEntry` + factory)。**最後に宣言** して最後に
    /// drop する — 最後のインスタンスが消えた時点で `ModuleExit` + `dlclose` が走る。
    _module: Arc<Vst3Module>,
}

unsafe impl Send for Vst3Plugin {}

impl Vst3Plugin {
    /// controller が今持っている param の値。
    #[cfg(test)]
    pub fn param_now(&self, id: u32) -> Option<f64> {
        vst3_param_values(&self.controller).into_iter().find(|v| v.0 == id).map(|v| v.1)
    }

    /// `module` は [`ModuleCache`](crate::module_cache::ModuleCache) が持つ **パス単位で
    /// 共有された** モジュール。`dlopen` / `ModuleEntry` / `GetPluginFactory` はそこで
    /// 1 回だけ済んでいるので、ここは factory からインスタンスを作るところから始まる。
    pub fn load(
        module: Arc<Vst3Module>,
        path: &Path,
        target_id: &str,
        callbacks: HostCallbacks,
    ) -> Result<Self> {
        let dso_path = module.path().to_path_buf();
        let factory = module.factory();

        let class_info =
            select_audio_class(factory, target_id).with_context(|| format!("VST3 module {}", dso_path.display()))?;
        let class_name = c_array_to_string(&class_info.name);
        let class_cid = class_info.cid;
        let class_cid_hex = tuid_to_hex(&class_cid);
        // Keep the caller-provided id when present so it round-trips through
        // project save / plugin_db lookup.
        let display_id = if target_id.is_empty() {
            class_cid_hex.clone()
        } else {
            target_id.to_string()
        };

        // 途中で失敗しても、DSO (`module`) が消える前に落ちる。
        let mut parts = Vst3Parts::open(factory, &class_cid)?;
        let component = parts.component().clone();
        // r.md #4: the GUI→DSP parameter-edit bridge.
        let gui_param_edits = Arc::new(GuiParamEdits::new());
        let component_handler = ComWrapper::new(Vst3ComponentHandler::new(
            callbacks.clone(),
            gui_param_edits.clone(),
        ));
        // Cast to IAudioProcessor.
        let audio = component
            .cast::<IAudioProcessor>()
            .context("component does not implement IAudioProcessor")?;

        let handler = component_handler.to_com_ptr::<IComponentHandler>().context("component_handler has no IComponentHandler")?;
        let controller = parts.open_controller(factory, &handler)?;

        log_all_buses(&component);

        // Seed the modulation base cache with every param's current value
        // (normalized) so the audio-thread fold never allocates.
        let values = vst3_param_values(&controller);
        let controller_feed = Arc::new(ControllerFeed::new(values.iter().map(|v| v.0)));
        component_handler.bind(Arc::clone(&controller_feed), controller.clone());
        let params = ParamFold::new(&values, !parts.is_separate(), Arc::clone(&controller_feed));
        let param_board = Arc::clone(&params.board);

        let param_pool_overflowed = Arc::new(AtomicBool::new(false));
        let process_status_err = Arc::new(AtomicI32::new(kResultOk));
        let process_mode = Arc::new(AtomicI32::new(vst3_enums::PROCESS_REALTIME));

        let half = Vst3AudioHalf {
            audio_raw: audio.as_ptr(),
            processing: Processing::Stopped,
            sample_rate: 0.0,
            ports: AudioPorts::default(),
            input_buffers: Vec::new(),
            input_ptrs: Vec::new(),
            output_buffers: Vec::new(),
            output_ptrs: Vec::new(),
            aux_input_buffers: Vec::new(),
            aux_input_ptrs: Vec::new(),
            extra_output_buffers: Vec::new(),
            extra_output_ptrs: Vec::new(),
            process_input_bufs: Vec::new(),
            process_output_bufs: Vec::new(),
            in_event_buffer: Vec::with_capacity(256),
            collected_out_notes: OutNotes::new(),
            in_event_list: ComWrapper::new(Vst3InEventList::new()),
            out_event_list: ComWrapper::new(Vst3OutEventList::new()),
            in_param_changes: ComWrapper::new(Vst3InParamChanges::new()),
            out_param_changes: ComWrapper::new(Vst3OutParamChanges::new(Arc::clone(&controller_feed))),
            params,
            gui_param_edits: Arc::clone(&gui_param_edits),
            gui_edit_scratch: Vec::with_capacity(MAX_EDITS_PER_BUFFER),
            param_pool_overflowed: Arc::clone(&param_pool_overflowed),
            process_status_err: Arc::clone(&process_status_err),
            process_mode: Arc::clone(&process_mode),
            process_context: unsafe { std::mem::zeroed() },
            ara_idle: false,
            controller_is_processor: !parts.is_separate(),
        };
        let audio_half = AudioHalf::watched(Box::new(half), Arc::clone(parts.watch()));
        module.joined_by(parts.watch());

        Ok(Self {
            id: display_id,
            name: class_name,
            path: path.to_path_buf(),
            parts,
            component,
            audio,
            controller,
            component_handler,
            ara: None,
            ara_bound: false,
            last_activate: None,
            active: false,
            processing: false,
            ports: AudioPorts::default(),
            wired_inputs: 0,
            active_inputs: 0,
            param_units: Default::default(),
            gui_param_edits,
            controller_feed,
            param_board,
            param_pool_overflowed,
            process_status_err,
            realtime_only: is_realtime_only(factory, &class_cid),
            wanted_mode: vst3_enums::PROCESS_REALTIME,
            process_mode,
            view: None,
            plug_frame: None,
            gui_attached: std::cell::Cell::new(false),
            view_alive: Arc::new(AtomicBool::new(false)),
            editor_window_id: Arc::clone(&callbacks.editor_window_id),
            editor_session: callbacks.editor_session.clone(),
            callbacks: Arc::new(callbacks),
            audio_half,
            _module: module,
        })
    }

    /// Exclusive access to the audio half.
    ///
    /// # Safety
    /// Caller (plugin-main thread) must be inside a quiesced window
    /// (`AudioHalf::get` contract).
    #[allow(clippy::mut_from_ref)] // UnsafeCell 経由。契約は Safety 節。
    unsafe fn audio_half_mut(&self) -> &mut (dyn AudioProcessorHalf + 'static) {
        unsafe { self.audio_half.get() }
    }
}


/// Audio + Event bus を全 enumerate して 1 件ずつ INFO ログ。
fn log_all_buses(component: &ComPtr<IComponent>) {
    for (media_label, media) in [
        ("Audio", vst3_enums::AUDIO),
        ("Event", vst3_enums::EVENT),
    ] {
        for (dir_label, dir) in [
            ("In", vst3_enums::INPUT),
            ("Out", vst3_enums::OUTPUT),
        ] {
            let count = unsafe { component.getBusCount(media, dir) };
            for i in 0..count {
                let mut info: BusInfo = unsafe { std::mem::zeroed() };
                let res = unsafe { component.getBusInfo(media, dir, i, &mut info) };
                if res != kResultOk {
                    tracing::warn!(
                        media = media_label,
                        dir = dir_label,
                        index = i,
                        res = format!("{res:#x}"),
                        "VST3 getBusInfo failed"
                    );
                    continue;
                }
                tracing::info!(
                    media = media_label,
                    dir = dir_label,
                    index = i,
                    channels = info.channelCount,
                    bus_type = info.busType,
                    flags = format!("{:#x}", info.flags),
                    name = %utf16_buf_to_string(&info.name),
                    "VST3 bus"
                );
            }
        }
    }
}

/// 指定 audio bus の channel count から SpeakerArrangement を導出。
fn arrangement_for_bus(
    component: &ComPtr<IComponent>,
    dir: BusDirection,
    index: i32,
    fallback: SpeakerArrangement,
) -> SpeakerArrangement {
    let mut info: BusInfo = unsafe { std::mem::zeroed() };
    let res = unsafe {
        component.getBusInfo(vst3_enums::AUDIO, dir, index, &mut info)
    };
    if res != kResultOk {
        return fallback;
    }
    // C4 (r.md #8): channel 数に応じた正確な SpeakerArrangement。標準
    // surround config をマップ、非標準 (5/7/9+) のみ fallback。
    match info.channelCount {
        0 => 0,
        1 => SpeakerArr::kMono,
        2 => SpeakerArr::kStereo,
        3 => SpeakerArr::k30Cine, // L R C
        4 => SpeakerArr::k40Music, // quad: L R Ls Rs
        6 => SpeakerArr::k51, // 5.1: L R C Lfe Ls Rs
        8 => SpeakerArr::k71Music, // 7.1 (side surround)
        _ => fallback,
    }
}

/// `busType == Main` の最初の audio bus の channel count を返す。
fn main_audio_bus_channel_count(
    component: &ComPtr<IComponent>,
    dir: BusDirection,
) -> u32 {
    let count = unsafe { component.getBusCount(vst3_enums::AUDIO, dir) };
    if count == 0 {
        return 0;
    }
    // Pass 1: BusType::kMain (= 0) を探す。
    for i in 0..count {
        let mut info: BusInfo = unsafe { std::mem::zeroed() };
        let res = unsafe {
            component.getBusInfo(vst3_enums::AUDIO, dir, i, &mut info)
        };
        if res == kResultOk && info.busType == 0 {
            return info.channelCount.max(0) as u32;
        }
    }
    // Pass 2: 何も Main が無ければ index 0 をそのまま採用。
    let mut info: BusInfo = unsafe { std::mem::zeroed() };
    let res = unsafe {
        component.getBusInfo(vst3_enums::AUDIO, dir, 0, &mut info)
    };
    if res == kResultOk {
        info.channelCount.max(0) as u32
    } else {
        0
    }
}

/// Channel counts of every audio bus in `dir` *after* index 0. `numInputs` / `numOutputs` は
/// 宣言された bus の総数と一致させるので、host が配線できる数で切り詰めない (余りは無音 / 捨てる)。
fn extra_bus_channels(component: &ComPtr<IComponent>, dir: BusDirection) -> Vec<u32> {
    use vst3::Steinberg::Vst::BusInfo;
    let count = unsafe { component.getBusCount(vst3_enums::AUDIO, dir) };
    let mut extra: Vec<u32> = Vec::new();
    for i in 1..count {
        let mut info: BusInfo = unsafe { std::mem::zeroed() };
        let res = unsafe {
            component.getBusInfo(vst3_enums::AUDIO, dir, i, &mut info)
        };
        extra.push(if res == kResultOk { info.channelCount.max(0) as u32 } else { 0 });
    }
    extra
}

fn audio_ports(component: &ComPtr<IComponent>) -> AudioPorts {
    AudioPorts {
        input: main_audio_bus_channel_count(component, vst3_enums::INPUT),
        output: main_audio_bus_channel_count(component, vst3_enums::OUTPUT),
        aux_in: extra_bus_channels(component, vst3_enums::INPUT),
        aux_out: extra_bus_channels(component, vst3_enums::OUTPUT),
    }
}

/// 全 param の今の値 (normalized、plugin-main thread)。
fn vst3_param_values(controller: &ComPtr<IEditController>) -> Vec<(u32, f64)> {
    enumerate_vst3_params(controller)
        .iter()
        .map(|p| (p.id, unsafe { controller.getParamNormalized(p.id) }))
        .map(|(id, value)| (id, if value.is_finite() { value } else { 0.0 }))
        .collect()
}

fn vst3_param_units(controller: &ComPtr<IEditController>) -> std::collections::HashMap<u32, String> {
    let read = |i| {
        // SAFETY: ParameterInfo is plain data; zeroed start is legal.
        let mut info: ParameterInfo = unsafe { std::mem::zeroed() };
        let ok = unsafe { controller.getParameterInfo(i, &raw mut info) } == kResultOk;
        ok.then(|| (info.id, utf16_buf_to_string(&info.units))).filter(|(_, units)| !units.is_empty())
    };
    (0..unsafe { controller.getParameterCount() }).filter_map(read).collect()
}

/// VST3 param 一覧を `IEditController` から列挙 (plugin-main thread)。
/// VST3 の param は仕様上常に normalized [0,1] なので min/max は 0/1 固定。
fn enumerate_vst3_params(
    controller: &ComPtr<IEditController>,
) -> Vec<common::protocol::PluginParamInfo> {
    let count = unsafe { controller.getParameterCount() };
    if count <= 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        // SAFETY: ParameterInfo is plain data; zeroed start is legal.
        let mut info: ParameterInfo = unsafe { std::mem::zeroed() };
        let res = unsafe { controller.getParameterInfo(i, &raw mut info) };
        if res != kResultOk {
            tracing::warn!(index = i, "IEditController::getParameterInfo non-OK");
            continue;
        }
        let name = utf16_buf_to_string(&info.title);
        let mut flags: u32 = 0;
        if info.flags & ParameterFlags_::kCanAutomate != 0 {
            flags |= common::protocol::plugin_param_flags::AUTOMATABLE;
        }
        if info.flags & ParameterFlags_::kIsReadOnly != 0 {
            flags |= common::protocol::plugin_param_flags::READONLY;
        }
        if info.flags & ParameterFlags_::kIsHidden != 0 {
            flags |= common::protocol::plugin_param_flags::HIDDEN;
        }
        // VST3 の離散 param は stepCount > 0 (kIsList は enum 型)。
        if info.stepCount > 0 || info.flags & ParameterFlags_::kIsList != 0 {
            flags |= common::protocol::plugin_param_flags::STEPPED;
        }
        if info.flags & ParameterFlags_::kIsWrapAround != 0 {
            flags |= common::protocol::plugin_param_flags::PERIODIC;
        }
        out.push(common::protocol::PluginParamInfo {
            id: info.id,
            name,
            // VST3 の module/grouping は unitId + IUnitInfo 階層。flat 表示
            // なので module は空。
            module: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: info.defaultNormalizedValue,
            flags,
        });
    }
    out
}

/// 初期化済みの component の bus 構成から port 構成を読む。probe (`--probe-vst3`) と、読み込んだ
/// instance が `SlotPluginLoaded` で報告する値 ([`crate::plugin_instance::PluginInstance::port_config`])
/// の両方がこれを使う。
pub(crate) fn vst3_port_config(component: &ComPtr<IComponent>) -> common::port_config::PortConfig {
    let ev_in = unsafe { component.getBusCount(vst3_enums::EVENT, vst3_enums::INPUT) };
    let ev_out = unsafe { component.getBusCount(vst3_enums::EVENT, vst3_enums::OUTPUT) };
    let au_in = unsafe { component.getBusCount(vst3_enums::AUDIO, vst3_enums::INPUT) };
    let au_out = unsafe { component.getBusCount(vst3_enums::AUDIO, vst3_enums::OUTPUT) };
    common::port_config::PortConfig {
        has_note_input: ev_in > 0,
        has_note_output: ev_out > 0,
        has_audio_output: au_out > 0,
        has_audio_input: au_in > 0,
        // VST3 は映像 port を持たない。
        has_video_input: false,
        has_video_output: false,
    }
}

/// VST3 のクラスを一時 instantiate して、bus 構成から port 構成を、`createView` から
/// 埋め込みエディタの有無を読む (`--probe-vst3` one-shot モード)。
///
/// **`createView` はここでしか呼ばない。** これがプラグインのクラス単位の性質で、
/// instance ごとに呼ぶと 1 本あたり +130 MiB / +860 ms 払う
/// (`common::port_config::PluginProbe::has_embedded_gui` の doc に実測)。
///
/// 分かったところまでを `report` へ渡す: port を読んだ時点 (エディタは走査の暫定値と同じ「有る」) と、エディタまで調べた後。
/// controller を作る所で落ちる・ハングするプラグインでも、port は残る。
pub fn probe_ports(path: &Path, target_id: &str, report: impl FnMut(common::port_config::PluginProbe)) -> Result<()> {
    // 使い捨てプロセスなので cache はここだけの寿命。DSO の読み方 (`dlopen` →
    // `ModuleEntry` → `GetPluginFactory`、畳むときは逆順) の SSoT を `ModuleCache` に寄せる。
    let mut modules = ModuleCache::default();
    probe_factory(modules.vst3(path)?.factory(), target_id, report)
}

/// [`probe_ports`] の、DSO を読んだ後。
pub(crate) fn probe_factory(
    factory: &ComPtr<IPluginFactory>,
    target_id: &str,
    mut report: impl FnMut(common::port_config::PluginProbe),
) -> Result<()> {
    let class_info = select_audio_class(factory, target_id)?;
    let mut parts = Vst3Parts::open(factory, &class_info.cid)?;
    let ports = vst3_port_config(parts.component());
    report(common::port_config::PluginProbe { ports, has_embedded_gui: true });

    // controller が取れなければ、エディタは無し。
    let handler = ComWrapper::new(Vst3ComponentHandler::new(HostCallbacks::noop(), Arc::new(GuiParamEdits::new())));
    let handler = handler.to_com_ptr::<IComponentHandler>().context("component_handler has no IComponentHandler")?;
    let has_embedded_gui = match parts.open_controller(factory, &handler) {
        Ok(controller) => view_supports_embedding(&controller),
        Err(e) => {
            tracing::warn!(error = %e, "VST3 probe: no controller");
            false
        }
    };
    report(common::port_config::PluginProbe { ports, has_embedded_gui });
    Ok(())
}

/// `IEditController::createView("editor")` して X11 の窓に埋め込めるか聞き、view を捨てる。
///
/// **呼ぶのは probe subprocess と、ユーザーが実際にエディタを開く経路だけ。** 呼んだ時点で
/// プラグインはエディタ実体 (スキン画像など) を作るので、instance の load 時に呼んではいけない。
fn view_supports_embedding(controller: &ComPtr<IEditController>) -> bool {
    let view_raw = unsafe { controller.createView(c"editor".as_ptr()) };
    if view_raw.is_null() {
        return false;
    }
    let Some(view) = (unsafe { ComPtr::<IPlugView>::from_raw(view_raw) }) else {
        return false;
    };
    let res = unsafe { view.isPlatformTypeSupported(vst3_enums::PLATFORM_TYPE) };
    res == kResultTrue || res == kResultOk
}

impl Drop for Vst3Plugin {
    fn drop(&mut self) {
        // Tear down the ARA session before releasing the component — its
        // drop issues destroy calls back into this plug-in. Deactivate first
        // so detaching its playback regions is valid.
        if self.ara.is_some() {
            if self.active {
                LoadedPlugin::deactivate(self);
            }
            self.ara = None;
        }
        // r.md #65: **`gui_destroy` を通す**。手書きで `removed()` だけ呼ぶと
        // (a) `view_alive` / `editor_window_id` が落ちず、`InstanceRecord` の drop 順
        // (plugin → editor) の隙間で `Vst3Sizer` が「alive なのに dangling」な
        // `*mut IPlugView` を指し、(b) 閉じる順も踏めない。CLAP 側 (`ClapPlugin::drop`) と同じく契約を 1 箇所に集約する。
        LoadedPlugin::gui_destroy(self);
        self.component_handler.unbind();
        LoadedPlugin::stop_processing(self);
        if self.active {
            unsafe {
                self.component.setActive(0);
            }
        }
        tracing::info!(name = %self.name, path = %self.path.display(), "VST3 plugin destroyed");
    }
}

impl crate::ara::AraLifecycleHost for Vst3Plugin {
    fn ara_session(&self) -> Option<&crate::ara::session::AraSession> {
        self.ara.as_ref()
    }

    fn ara_session_mut(&mut self) -> &mut Option<crate::ara::session::AraSession> {
        &mut self.ara
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn last_activate_params(&self) -> Option<(f64, u32, u32)> {
        self.last_activate
    }

    fn do_deactivate(&mut self) {
        LoadedPlugin::deactivate(self);
    }

    fn do_activate(&mut self, sample_rate: f64, min_frames: u32, max_frames: u32) -> Result<()> {
        LoadedPlugin::activate(self, sample_rate, min_frames, max_frames)
    }
}

impl Vst3Plugin {
    /// 発音側の値のうち、まだ渡していない物を controller へ渡す。
    fn pass_values_to_controller(&self) {
        // つまんでいる間は手の値が勝つ。
        let held = |id| self.gui_param_edits.gestures.is_held(id);
        self.controller_feed.drain(held, |id, value| {
            self.component_handler.as_host(id, || {
                unsafe { self.controller.setParamNormalized(id, value) };
            });
        });
    }
}

impl LoadedPlugin for Vst3Plugin {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn audio_half(&self) -> Arc<AudioHalf> {
        Arc::clone(&self.audio_half)
    }

    fn bind_ara_if_capable(&mut self) -> Result<bool> {
        let factory =
            match unsafe { crate::ara::vst3_ara::ara_factory_from_component(&self.component) } {
                Some(factory) => factory,
                None => return Ok(false),
            };
        let component = self.component.clone();
        let session = unsafe {
            crate::ara::session::AraSession::create(factory, |document_controller| {
                crate::ara::vst3_ara::bind(
                    &component,
                    document_controller,
                    crate::ara::extension::HOST_KNOWN_ROLES,
                    crate::ara::extension::HOST_ASSIGNED_ROLES,
                )
            })
        }?;
        self.ara = Some(session);
        self.ara_bound = true;
        Ok(true)
    }

    fn setup_ara(&mut self, edit: crate::ara::AraEdit<'_>) -> Option<crate::ara::session::Retired> {
        crate::ara::run_setup_ara(self, edit)
    }

    fn ara_session(&self) -> Option<&crate::ara::session::AraSession> {
        self.ara.as_ref()
    }

    fn clear_ara(&mut self) {
        crate::ara::run_clear_ara(self);
    }

    fn enumerate_params(&self) -> Vec<common::protocol::PluginParamInfo> {
        *self.param_units.borrow_mut() = vst3_param_units(&self.controller);
        enumerate_vst3_params(&self.controller)
    }

    fn param_text(&self, id: u32, value: f64) -> Option<String> {
        let text = param_text::vst3_text(&self.controller, id, value)?;
        Some(param_text::with_unit(&text, self.param_units.borrow().get(&id).map_or("", String::as_str)))
    }

    fn param_from_text(&self, id: u32, text: &str) -> Option<f64> {
        let units = self.param_units.borrow();
        param_text::vst3_value(&self.controller, id, param_text::without_unit(text, units.get(&id).map_or("", String::as_str)))
    }

    fn param_table_fits(&self, params: &[common::protocol::PluginParamInfo]) -> bool {
        self.param_board.ids().eq(params.iter().map(|p| p.id))
    }

    fn refit_param_table(&mut self, _params: &[common::protocol::PluginParamInfo]) {
        self.pass_values_to_controller();
        let values = vst3_param_values(&self.controller);
        let feed = Arc::new(self.controller_feed.refitted(values.iter().map(|v| v.0)));
        self.component_handler.set_feed(Arc::clone(&feed));
        // SAFETY: 呼ぶ側が worker から外してある。
        let half = unsafe { self.audio_half.get_as::<Vst3AudioHalf>() };
        half.params.refit(&values, Arc::clone(&feed));
        half.out_param_changes = ComWrapper::new(Vst3OutParamChanges::new(Arc::clone(&feed)));
        self.param_board = Arc::clone(&half.params.board);
        self.controller_feed = feed;
    }

    fn ask_param_values(&self) -> Vec<(u32, f64)> {
        // 溜まったままだと、controller は古い値を答える。
        self.pass_values_to_controller();
        self.param_board.ask(|id| Some(unsafe { self.controller.getParamNormalized(id) }))
    }

    fn key_names(&self) -> Vec<common::protocol::KeyName> {
        crate::vst3_units::key_names(&self.controller)
    }

    fn activate(&mut self, sample_rate: f64, min_frames: u32, max_frames: u32) -> Result<()> {
        anyhow::ensure!(!self.active, "VST3 plugin already active");
        // remember params so ARA setup can deactivate → reactivate.
        self.last_activate = Some((sample_rate, min_frames, max_frames));

        // 1. Negotiate speaker arrangements for every audio bus (per spec).
        let stereo: SpeakerArrangement = SpeakerArr::kStereo;
        let in_arr_count = unsafe {
            self.component.getBusCount(vst3_enums::AUDIO, vst3_enums::INPUT)
        };
        let out_arr_count = unsafe {
            self.component.getBusCount(vst3_enums::AUDIO, vst3_enums::OUTPUT)
        };
        let mut in_arr: Vec<SpeakerArrangement> = (0..in_arr_count)
            .map(|i| arrangement_for_bus(&self.component, vst3_enums::INPUT, i, stereo))
            .collect();
        let mut out_arr: Vec<SpeakerArrangement> = (0..out_arr_count)
            .map(|i| arrangement_for_bus(&self.component, vst3_enums::OUTPUT, i, stereo))
            .collect();
        tracing::info!(
            in_count = in_arr_count,
            out_count = out_arr_count,
            in_arr = ?in_arr,
            out_arr = ?out_arr,
            "VST3 setBusArrangements request"
        );
        let sba = unsafe {
            self.audio.setBusArrangements(
                in_arr.as_mut_ptr(),
                in_arr.len() as i32,
                out_arr.as_mut_ptr(),
                out_arr.len() as i32,
            )
        };
        if sba != kResultOk && sba != kResultTrue {
            tracing::warn!(res = format!("{sba:#x}"), "setBusArrangements non-OK (continuing)");
        }
        for i in 0..in_arr_count {
            let mut got: SpeakerArrangement = 0;
            let res = unsafe {
                self.audio.getBusArrangement(vst3_enums::INPUT, i, &mut got)
            };
            tracing::info!(
                dir = "In", index = i, res = format!("{res:#x}"),
                arrangement = format!("{got:#x}"),
                "VST3 negotiated arrangement"
            );
        }
        for i in 0..out_arr_count {
            let mut got: SpeakerArrangement = 0;
            let res = unsafe {
                self.audio.getBusArrangement(vst3_enums::OUTPUT, i, &mut got)
            };
            tracing::info!(
                dir = "Out", index = i, res = format!("{res:#x}"),
                arrangement = format!("{got:#x}"),
                "VST3 negotiated arrangement"
            );
        }

        // 2. setupProcessing
        let setup = |mode| {
            let mut setup = ProcessSetup {
                processMode: mode,
                symbolicSampleSize: vst3_enums::SAMPLE_32,
                maxSamplesPerBlock: max_frames as i32,
                sampleRate: sample_rate,
            };
            unsafe { self.audio.setupProcessing(&mut setup) }
        };
        let mut res = setup(self.wanted_mode);
        if res != kResultOk && self.wanted_mode == vst3_enums::PROCESS_OFFLINE {
            tracing::warn!(name = %self.name, res = format!("{res:#x}"), "書き出しの処理を断られたので、実時間の処理のまま描く");
            self.realtime_only = true;
            self.wanted_mode = vst3_enums::PROCESS_REALTIME;
            res = setup(self.wanted_mode);
        }
        anyhow::ensure!(
            res == kResultOk,
            "IAudioProcessor::setupProcessing -> {:#x}",
            res
        );
        self.process_mode.store(self.wanted_mode, Ordering::Relaxed);

        // 3. bus を動かす。追加の音声入力は、つながっている物だけ: 動いている bus の無音を、鳴っていない入力として
        // 掛け算・圧縮に使うプラグインがある (SDK の見本 `againsidechain.cpp`)。動かした bus は動いたままなので、止める方も言う。
        let is_wired = |i: i32| u32::try_from(i - 1).is_ok_and(|n| u32::from(self.wired_inputs).checked_shr(n).unwrap_or(0) & 1 != 0);
        for dir in [vst3_enums::INPUT, vst3_enums::OUTPUT] {
            for media in [vst3_enums::AUDIO, vst3_enums::EVENT] {
                let n = unsafe { self.component.getBusCount(media, dir) };
                for i in 0..n {
                    let extra_input = (media, dir) == (vst3_enums::AUDIO, vst3_enums::INPUT) && i > 0;
                    let on = !extra_input || is_wired(i);
                    unsafe {
                        self.component.activateBus(media, dir, i, u8::from(on));
                    }
                }
            }
        }

        // 4. setActive(true)
        let res = unsafe { self.component.setActive(1) };
        anyhow::ensure!(
            res == kResultOk,
            "IComponent::setActive(1) -> {:#x}",
            res
        );

        // 5. Allocate the audio half's process buffers + prime its
        // transport block. 口は、並びの交渉まで済んだいまの物を数える。
        self.ports = audio_ports(&self.component);
        self.active_inputs = self.wired_inputs & self.ports.aux_input_mask();
        tracing::info!(name = %self.name, ports = ?self.ports, "VST3 audio buses");
        // SAFETY: 下の `on_activate` と同じ quiesced window。
        unsafe { self.audio_half.get_as::<Vst3AudioHalf>() }.ports = self.ports.clone();
        // SAFETY: quiesced window (install / reinit / ARA setup call sites).
        unsafe { self.audio_half_mut().on_activate(sample_rate, max_frames) };
        let ara_idle = crate::ara::is_idle(self.ara_bound, self.ara.as_ref());
        // SAFETY: 上の `on_activate` と同じ quiesced window。
        unsafe { self.audio_half_mut().set_ara_idle(ara_idle) };
        self.active = true;
        tracing::info!(name = %self.name, sample_rate, max_frames, "VST3 plugin activated");
        Ok(())
    }

    fn deactivate(&mut self) {
        if !self.active {
            return;
        }
        unsafe {
            self.component.setActive(0);
        }
        self.active = false;
        // SAFETY: quiesced window.
        unsafe { self.audio_half_mut().on_deactivate() };
    }

    fn start_processing(&mut self) -> Result<()> {
        anyhow::ensure!(self.active, "VST3 plugin not active");
        anyhow::ensure!(!self.processing, "VST3 plugin already processing");
        let res = unsafe { self.audio.setProcessing(1) };
        // Some plugins (SynthMaster 3) return `kNotImplemented`; those are
        // always ready to process.
        anyhow::ensure!(
            res == kResultOk || res == kNotImplemented,
            "IAudioProcessor::setProcessing(1) -> {:#x}",
            res
        );
        self.processing = true;
        // SAFETY: quiesced window.
        unsafe { self.audio_half_mut().set_processing(true) };
        Ok(())
    }

    fn stop_processing(&mut self) {
        if !self.processing {
            return;
        }
        // SAFETY: quiesced window.
        if !unsafe { self.audio_half_mut().resting() } {
            unsafe { self.audio.setProcessing(0) };
        }
        self.processing = false;
        // SAFETY: quiesced window.
        unsafe { self.audio_half_mut().set_processing(false) };
        // Drain the RT-set one-shot diagnostics here (off the hot path).
        if self.param_pool_overflowed.swap(false, Ordering::Relaxed) {
            tracing::warn!(
                plugin = %self.name,
                limit = crate::vst3_params::MAX_PARAM_QUEUES,
                "VST3 param changes pool overflow; extra distinct params dropped"
            );
        }
        {
            let status = self.process_status_err.swap(kResultOk, Ordering::Relaxed);
            if status != kResultOk {
                tracing::warn!(
                    plugin = %self.name,
                    status = format!("{status:#x}"),
                    "VST3 process returned non-OK"
                );
            }
        }
    }

    fn set_render_mode(&mut self, mode: RenderMode) -> bool {
        self.wanted_mode = match mode {
            RenderMode::Offline if !self.realtime_only => vst3_enums::PROCESS_OFFLINE,
            _ => vst3_enums::PROCESS_REALTIME,
        };
        self.active && self.process_mode.load(Ordering::Relaxed) != self.wanted_mode
    }

    fn query_latency(&mut self) -> u32 {
        // VST3 spec (`IAudioProcessor::getLatencySamples`): call after
        // `setupProcessing` completed (Setup Done). We invoke right after
        // our `activate()`, so we're safely past the barrier.
        unsafe { self.audio.getLatencySamples() }
    }

    fn query_tail(&self) -> TailLength {
        // `ivstaudioprocessor.h`: `kNoTail` = 0、`kInfiniteTail` = `kMaxInt32u`。SDK と JUCE の既定の実装も 0 を返すので、
        // 0 は「続かない」とも「答えない」とも取れる。
        match unsafe { self.audio.getTailSamples() } {
            0 => TailLength::Unknown,
            u32::MAX => TailLength::Endless,
            frames => TailLength::Frames(frames),
        }
    }

    fn editor_touch(&self) -> u64 {
        self.editor_session.touch()
    }

    /// VST3 は音の無い `process()` (`numSamples` = 0) で param だけを渡せる
    /// (dev portal の FAQ「Communication」: 「with audio buffer set to nullptr」)。
    fn unprocessed_edits(&self) -> Option<u32> {
        (self.processing && self.gui_param_edits.has_pending()).then_some(0)
    }

    fn holds_param(&self) -> bool {
        self.gui_param_edits.gestures.any_held()
    }

    fn blocks_to_take_edits(&self) -> u64 {
        gui_param_edits::BLOCKS_TO_TAKE_ALL
    }

    fn state_save(&self) -> Result<Option<Vec<u8>>> {
        component_state(&self.component)
    }

    fn state_load(&mut self, data: &[u8]) -> Result<()> {
        let read = ComWrapper::new(Vst3ReadStream::new(data));
        let stream_ptr = read
            .to_com_ptr::<IBStream>()
            .context("Vst3ReadStream has no IBStream")?;
        let res = unsafe { self.component.setState(stream_ptr.as_ptr()) };
        anyhow::ensure!(
            res == kResultOk,
            "IComponent::setState -> {:#x}",
            res
        );
        // controller は component の state を自分では知らない (`ivsteditcontroller.h`: host が渡す)。渡さないと窓のつまみも
        // `getParamNormalized` も既定値のまま。
        if self.parts.is_separate() {
            set_controller_state(&self.controller, data);
        }
        // 読み込む前の値へ、溜まっていた編集で戻さない。
        self.gui_param_edits.clear();
        Ok(())
    }

    /// 1 つの物が両方を兼ねる plugin では、component の設定に入っている。
    fn controller_state_save(&self) -> Option<Vec<u8>> {
        if !self.parts.is_separate() {
            return None;
        }
        controller_state(&self.controller)
    }

    fn load_preset(&mut self, preset: &PresetAddr) -> Result<()> {
        let PresetAddr::Vst3 { file } = preset else { anyhow::bail!("not a VST3 preset") };
        let preset = Vst3Preset::read(Path::new(file))?;
        anyhow::ensure!(preset.class_id.eq_ignore_ascii_case(&self.id), "the preset is for another plugin ({})", preset.class_id);
        self.state_load(&preset.component)?;
        if let Some(controller) = &preset.controller {
            self.controller_state_load(controller);
        }
        Ok(())
    }

    fn controller_state_load(&mut self, data: &[u8]) {
        if self.parts.is_separate() {
            restore_controller_state(&self.controller, data);
        }
    }

    fn aux_output_port_count(&self) -> usize {
        self.ports.aux_output_count()
    }

    fn aux_input_port_count(&self) -> usize {
        self.ports.aux_input_count()
    }

    fn set_wired_inputs(&mut self, wired: u8) -> bool {
        self.wired_inputs = wired;
        self.active && wired & self.ports.aux_input_mask() != self.active_inputs
    }

    fn port_config(&self) -> Option<common::port_config::PortConfig> {
        Some(vst3_port_config(&self.component))
    }

    /// **load 経路からは呼ばない** (`createView` = エディタ実体の生成)。plugin DB の
    /// `has_embedded_gui` が SSoT で、これはユーザーがエディタを開く直前の最終確認用。
    fn gui_is_embed_supported(&self) -> bool {
        let supported = view_supports_embedding(&self.controller);
        if !supported {
            tracing::warn!(plugin = %self.name, "VST3 plugin reports no X11 editor");
        }
        supported
    }

    /// DSO の分の登録 (`Vst3Module`) は残す: 生き残った instance や、後で載せ直した instance が使う。どれも居なければ
    /// 配らない (`process_watch::Gate`)。
    fn abandon(&mut self) {
        crate::run_loop::abandon(self.parts.run_loop_owner());
    }

    /// エディタが開いている間、発音側の値を画面へ返す。
    fn idle_rate(&self) -> IdleRate {
        if self.view.is_some() { IdleRate::Fast } else { IdleRate::None }
    }

    fn idle(&mut self) {
        self.pass_values_to_controller();
    }

    fn gui_create_embedded(&mut self) -> Result<()> {
        if self.view.is_some() {
            return Ok(());
        }
        // 閉じている間に動いた値から始める。
        self.idle();
        let view_raw = unsafe { self.controller.createView(c"editor".as_ptr()) };
        if view_raw.is_null() {
            tracing::warn!(
                plugin = %self.name,
                "VST3 createView returned null — plugin has no editor"
            );
            anyhow::bail!("IEditController::createView returned null");
        }
        let Some(view) = (unsafe { ComPtr::<IPlugView>::from_raw(view_raw) }) else {
            anyhow::bail!("createView returned null after from_raw");
        };
        let supported = unsafe { view.isPlatformTypeSupported(vst3_enums::PLATFORM_TYPE) };
        tracing::info!(
            plugin = %self.name,
            supported = format!("{supported:#x}"),
            expected_ok = format!("{kResultOk:#x}"),
            "VST3 isPlatformTypeSupported(X11EmbedWindowID)"
        );
        // Attach the plug-frame so resize requests get routed back.
        let frame = self.plug_frame.get_or_insert_with(|| self._module.plug_frame());
        frame.open(&self.callbacks);
        let frame = frame.to_com_ptr::<vst3::Steinberg::IPlugFrame>().context("plug_frame has no IPlugFrame")?;
        let set_frame_res = unsafe { view.setFrame(frame.as_ptr()) };
        tracing::info!(
            plugin = %self.name,
            res = format!("{set_frame_res:#x}"),
            "VST3 setFrame"
        );
        self.view = Some(view);
        // r.md #65: ここから `gui_destroy` までの間だけ、エディタ窓は view の
        // 生ポインタを借りてよい。
        self.view_alive.store(true, Ordering::Release);
        // The editor view now exists — push the current ARA selection so the
        // plug-in's editor displays the track's regions.
        if let Some(session) = self.ara.as_ref() {
            session.notify_editor_selection();
        }
        Ok(())
    }

    fn gui_get_size(&self) -> Option<(u32, u32)> {
        let view = self.view.as_ref()?;
        let mut rect = ViewRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let res = unsafe { view.getSize(&mut rect) };
        if res != kResultOk {
            return None;
        }
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        Some((w, h))
    }

    fn gui_set_scale(&mut self, scale: f64) -> Result<bool> {
        // C1 (r.md #8): IPlugViewContentScaleSupport を実装する plugin に
        // DPI scale を渡す。非対応 plugin は自前で DPI を扱うので false。
        let Some(view) = self.view.as_ref() else {
            return Ok(false);
        };
        let Some(scale_support) = view.cast::<IPlugViewContentScaleSupport>() else {
            return Ok(false);
        };
        #[allow(clippy::cast_possible_truncation)]
        let res = unsafe { scale_support.setContentScaleFactor(scale as f32) };
        Ok(res == kResultOk)
    }

    fn gui_sizer(&self) -> Option<Box<dyn EditorSizer>> {
        let view = self.view.as_ref()?;
        Some(Box::new(Vst3Sizer {
            view: view.as_ptr(),
            alive: Arc::clone(&self.view_alive),
        }))
    }

    fn gui_set_parent(&mut self, window: u64) -> Result<()> {
        let view = self
            .view
            .as_ref()
            .context("gui not created — call gui_create_embedded first")?;
        // **`attached` の前**に窓を公開する。`attached` の doc は
        // *"Note that in this call the plug-in could call a IPlugFrame::resizeView ()!"*
        // と明記していて、attach の内側から来る resize もここで同期処理できねばならない。
        self.editor_window_id.store(window, Ordering::Release);
        self.editor_session.open();
        let res = unsafe { view.attached(window as *mut c_void, vst3_enums::PLATFORM_TYPE) };
        tracing::info!(
            plugin = %self.name,
            window = format!("{window:#x}"),
            res = format!("{res:#x}"),
            "VST3 IPlugView::attached"
        );
        anyhow::ensure!(
            res == kResultOk,
            "IPlugView::attached -> {:#x}",
            res
        );
        // attached 直後に getSize で plugin が要求する初期サイズを取得 + ログ。
        let mut rect = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
        let size_res = unsafe { view.getSize(&mut rect) };
        tracing::info!(
            plugin = %self.name,
            res = format!("{size_res:#x}"),
            w = rect.right - rect.left,
            h = rect.bottom - rect.top,
            "VST3 getSize after attached"
        );
        self.gui_attached.set(true);
        Ok(())
    }

    fn gui_show(&mut self) -> Result<bool> {
        // VST3 has no show/hide concept. Consider "attached" == shown.
        Ok(self.gui_attached.get())
    }

    fn gui_hide(&self) -> Result<()> {
        // No-op on VST3 — actual hide is deferred to `gui_destroy`.
        Ok(())
    }

    fn gui_destroy(&mut self) {
        // **先頭で** alive を落とす (r.md #65): これ以降 `Vst3Sizer` は FFI を
        // 呼ばない。`pump_pending_messages` 由来の nested dispatch で
        // `gui_destroy` の途中に窓のサイズ変更の event が再入しても、ここで塞がる。
        self.view_alive.store(false, Ordering::Release);
        self.editor_window_id.store(0, Ordering::Release);
        if let Some(view) = self.view.take() {
            // `removed()` の中から来る resizeView を断る。
            if let Some(frame) = &self.plug_frame {
                frame.close();
            }
            // JUCE のホストと同じ順 (`juce_VST3PluginFormat.cpp` の `~VST3PluginWindow`)。SDK の editorhost は逆だが、JUCE
            // 6.0〜8.0.1 は `removed()` の中で frame から run loop を引いて登録を外すので、先に frame を外すと外せない。
            unsafe {
                if self.gui_attached.replace(false) {
                    let _ = view.removed();
                }
                let _ = view.setFrame(std::ptr::null_mut());
            }
            self._module.editor_closed();
            tracing::info!(plugin = %self.name, registrations = self._module.registrations(), "VST3 editor closed");
            // view ComPtr drops -> release.
            drop(view);
        }
        self.gui_param_edits.gestures.release_all(&self.callbacks);
        // `removed()` の中で確定した編集 (入力途中の数値欄) まで数えてから閉じる。
        self.editor_session.close();
    }
}

/// [`EditorSizer`] の VST3 実装 (r.md #65)。
///
/// `IPlugView*` を **AddRef せずに借用**する。所有は [`Vst3Plugin::view`] 1 箇所の
/// ままで、`alive` が false になった後は一切触らない (`gui_destroy` が先頭で落とす)。
/// 自前 AddRef して持つと view の所有者が 2 箇所になり、`removed()` → release と
/// 競合したときに UAF になる。
struct Vst3Sizer {
    view: *mut IPlugView,
    alive: Arc<AtomicBool>,
}

// plugin-main スレッド専用。`EditorWindow` と同じ理由で `Send` を宣言する
// (`EditorSizer: Send` を満たすためだけで、実際にスレッドを跨がない)。
unsafe impl Send for Vst3Sizer {}

impl Vst3Sizer {
    /// 生きている view への **借用** (`ComRef` は refcount を触らない)。
    /// `gui_destroy` 後は `None`。
    fn view(&self) -> Option<ComRef<'_, IPlugView>> {
        if !self.alive.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: `alive` が true の間は [`Vst3Plugin::view`] が `ComPtr` を保持して
        // いるので生きている (所有はあちら 1 箇所 = SSoT)。`ComRef` は AddRef も
        // Release もしないので、借用が所有権と競合しない。
        unsafe { ComRef::from_raw(self.view) }
    }
}

impl EditorSizer for Vst3Sizer {
    fn constrain_client_size(&self, w: u32, h: u32) -> (u32, u32) {
        let Some(view) = self.view() else { return (w, h) };
        let before = ViewRect {
            left: 0,
            top: 0,
            right: clamp_view_dim(w),
            bottom: clamp_view_dim(h),
        };
        let mut rect = before;
        // **戻り値では分岐しない**。`iplugview.h` は `checkSizeConstraint` の戻り値を
        // 一切規定しておらず (規定しているのは「不可なら rect を許容サイズへ直す」だけ)、
        // dev portal のシーケンス図は実プラグインが `kResultTrue (always)` を返すと
        // 注記している。editorhost は `!= kResultTrue` のときだけ採用する実装だが、
        // それだと丸めが常に捨てられる。JUCE と同じく **呼び出し前後の rect 比較**で判定する。
        let _ = unsafe { view.checkSizeConstraint(&mut rect) };
        let (nw, nh) = (rect.right - rect.left, rect.bottom - rect.top);
        if nw > 0 && nh > 0 && (nw, nh) != (before.right, before.bottom) {
            (nw as u32, nh as u32)
        } else {
            (w, h)
        }
    }

    /// `getSize` の答えで省かない: JUCE は `onSize` の前から新しい大きさを答えるのに、自分の X の窓は `onSize` でしか
    /// 直さない (`iplugview.h`: "Afterwards the host has to call IPlugView::onSize ()")。
    fn notify_client_size(&self, w: u32, h: u32) {
        let Some(view) = self.view() else { return };
        let mut rect = ViewRect {
            left: 0,
            top: 0,
            right: clamp_view_dim(w),
            bottom: clamp_view_dim(h),
        };
        let res = unsafe { view.onSize(&mut rect) };
        // `kResultFalse` (0x1) は失敗ではない。`iplugview.h` は `onSize` の戻り値を
        // 規定しておらず、editorhost も JUCE も見ていない。以前ここを
        // `ensure!(res == kResultOk)` にしていたため、正常動作している VST3 が
        // 軒並み WARN を吐いていた。
        //
        // r.md #65: 戻り値は**捨てずに info で残す**。「onSize を呼んだ」ことと
        // 「プラグインが受け入れた」ことは別の事実で、後者が分からないと
        // 「Applied なのに窓が変わらない」の切り分けができない。
        tracing::info!(
            target: "editor_resize",
            res = format!("{res:#x}"),
            w,
            h,
            "VST3 IPlugView::onSize"
        );
    }

    fn can_resize(&self) -> ResizableProbe {
        let Some(view) = self.view() else {
            // view が無い = `gui_create_embedded` 前 / `gui_destroy` 後。
            // 「プラグインが不可と答えた」のとは**別の事実**なので区別して残す。
            return ResizableProbe::unavailable();
        };
        let raw = unsafe { view.canResize() };
        ResizableProbe {
            verdict: raw == kResultTrue,
            queried: true,
            raw,
            // VST3 は `canResize()==false` のときホストが枠を出すことを禁じていない
            // (`iplugview.h` に must not / shall not が無い)。
            drag_requires_verdict: false,
        }
    }

    fn resize_hints(&self) -> Option<crate::plugin_instance::ResizeHints> {
        // VST3 に軸別可否 / アスペクト比の API は無い (`checkSizeConstraint` が
        // 丸めて返してくるのに任せる)。
        None
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

/// `ViewRect` へ入れる前に plugin 由来の寸法を健全な範囲へ切る
/// (`editor_window::clamp_dim` と同じ意図: `u32` → `i32` の折り返し防止)。
fn clamp_view_dim(v: u32) -> i32 {
    v.clamp(1, 16_384) as i32
}

pub(crate) fn encode_event(te: &TimedNoteEvent) -> Event {
    match te.event {
        // VST3 NoteOn/Off の `noteId` 標準 field に `note_id` を詰める。
        NoteTransition::On { note_id, key, velocity } => {
            let vst_note_id =
                if note_id <= i32::MAX as u32 { note_id as i32 } else { -1 };
            let note_on = NoteOnEvent {
                channel: 0,
                pitch: key as i16,
                tuning: 0.0,
                velocity: velocity as f32,
                length: 0,
                noteId: vst_note_id,
            };
            let mut ev = Event {
                busIndex: 0,
                sampleOffset: te.time as i32,
                ppqPosition: 0.0,
                flags: 0,
                r#type: Event_::EventTypes_::kNoteOnEvent as u16,
                __field0: event_type0_zero(),
            };
            unsafe {
                // SAFETY: we wrote a valid NoteOn into the union variant.
                std::ptr::write(
                    &mut ev.__field0 as *mut _ as *mut NoteOnEvent,
                    note_on,
                );
            }
            ev
        }
        // `End` は入力に来ない (呼び側で落とす)。 来ても note-off 相当で害はない。
        NoteTransition::Off { note_id, key } | NoteTransition::End { note_id, key } => {
            let vst_note_id =
                if note_id <= i32::MAX as u32 { note_id as i32 } else { -1 };
            let note_off = NoteOffEvent {
                channel: 0,
                pitch: key as i16,
                velocity: 0.0,
                noteId: vst_note_id,
                tuning: 0.0,
            };
            let mut ev = Event {
                busIndex: 0,
                sampleOffset: te.time as i32,
                ppqPosition: 0.0,
                flags: 0,
                r#type: Event_::EventTypes_::kNoteOffEvent as u16,
                __field0: event_type0_zero(),
            };
            unsafe {
                std::ptr::write(
                    &mut ev.__field0 as *mut _ as *mut NoteOffEvent,
                    note_off,
                );
            }
            ev
        }
    }
}

fn event_type0_zero() -> Event__type0 {
    // Zero-init is safe as a starting point since `std::ptr::write` fills
    // the chosen variant before the plugin reads it.
    unsafe { std::mem::zeroed() }
}
