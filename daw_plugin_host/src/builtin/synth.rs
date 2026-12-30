//! 内蔵音源 (FM4 / ピアノ) に共通の外側。音は [`AudioProcessorHalf`] が作る。
//!
//! param の値の持ち主は Song の device (`PluginInstance::param_values`。engine が毎 buffer 送ってくる) なので state は
//! 持たず、埋め込み GUI も無い (画面は daw_gui が描く)。

use std::sync::Arc;

use anyhow::{Result, bail};
use common::process_data::MAX_EVENTS;
use common::protocol::{PluginParamInfo, RenderMode, TailLength};

use crate::plugin_instance::{AudioHalf, AudioProcessorHalf, LoadedPlugin, NoteTransition, TimedNoteEvent};

pub struct BuiltinSynth {
    id: &'static str,
    name: &'static str,
    params: &'static [PluginParamInfo],
    audio: Arc<AudioHalf>,
    /// 最後に activate した (sample rate, 最大 frame 数)。
    format: Option<(f64, u32)>,
}

impl BuiltinSynth {
    pub fn new(id: &'static str, name: &'static str, params: &'static [PluginParamInfo], audio: Box<dyn AudioProcessorHalf>) -> Self {
        Self { id, name, params, audio: AudioHalf::new(audio), format: None }
    }
}

impl LoadedPlugin for BuiltinSynth {
    fn id(&self) -> &str {
        self.id
    }

    fn name(&self) -> &str {
        self.name
    }

    fn audio_half(&self) -> Arc<AudioHalf> {
        Arc::clone(&self.audio)
    }

    fn activate(&mut self, sample_rate: f64, _min_frames: u32, max_frames: u32) -> Result<()> {
        // SAFETY: quiesced window (install / reinit call sites).
        unsafe { self.audio.get().on_activate(sample_rate, max_frames) };
        self.format = Some((sample_rate, max_frames));
        Ok(())
    }

    fn deactivate(&mut self) {}

    fn start_processing(&mut self) -> Result<()> {
        Ok(())
    }

    fn stop_processing(&mut self) {}

    fn reset(&mut self) {
        if let Some((sample_rate, max_frames)) = self.format {
            // SAFETY: `LoadedPlugin::reset` は quiesced window でだけ呼ばれる。
            unsafe { self.audio.get().on_activate(sample_rate, max_frames) };
        }
    }

    fn set_render_mode(&mut self, _mode: RenderMode) -> bool {
        // live と書き出しで同じ計算をする。
        false
    }

    fn query_latency(&mut self) -> u32 {
        0
    }

    fn query_tail(&self) -> TailLength {
        TailLength::Frames(0)
    }

    fn enumerate_params(&self) -> Vec<PluginParamInfo> {
        self.params.to_vec()
    }

    fn state_save(&self) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn state_load(&mut self, _data: &[u8]) -> Result<()> {
        Ok(())
    }

    fn gui_is_embed_supported(&self) -> bool {
        false
    }

    fn gui_create_embedded(&mut self) -> Result<()> {
        bail!("{} has no GUI", self.name)
    }

    fn gui_get_size(&self) -> Option<(u32, u32)> {
        None
    }

    fn gui_set_scale(&mut self, _scale: f64) -> Result<bool> {
        Ok(false)
    }

    fn gui_set_parent(&mut self, _window: u64) -> Result<()> {
        bail!("{} has no GUI", self.name)
    }

    fn gui_show(&mut self) -> Result<bool> {
        Ok(false)
    }

    fn gui_hide(&self) -> Result<()> {
        Ok(())
    }

    fn gui_destroy(&mut self) {}
}

/// 1 buffer の間に鳴り終わったノート (`NoteEnd` として host へ返す)。確保しない。
pub struct EndedNotes {
    notes: [TimedNoteEvent; MAX_EVENTS],
    len: usize,
}

impl EndedNotes {
    pub const fn new() -> Self {
        Self { notes: [TimedNoteEvent { time: 0, event: NoteTransition::End { note_id: 0, key: 0 } }; MAX_EVENTS], len: 0 }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// 入り切らない分は捨てる。
    pub fn push(&mut self, time: usize, note_id: u32, key: u8) {
        if let Some(slot) = self.notes.get_mut(self.len) {
            *slot = TimedNoteEvent { time: time as u32, event: NoteTransition::End { note_id, key } };
            self.len += 1;
        }
    }

    pub fn as_slice(&self) -> &[TimedNoteEvent] {
        &self.notes[..self.len]
    }

    /// `out` の空きに入るだけ写す。
    pub fn copy_into(&self, out: &mut Vec<TimedNoteEvent>) {
        let room = out.capacity() - out.len();
        out.extend(self.as_slice().iter().take(room).copied());
    }
}
