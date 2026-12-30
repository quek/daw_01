//! 内蔵の物理モデルのピアノ (`builtin://daw_01.piano`)。サンプルは使わず、全部計算で鳴らす。
//!
//! - パラメーター表は [`common::piano`]、鍵ごとの弦とハンマーの値は [`keys`]、弦とハンマーは [`string`]、響板は [`body`]、鍵とアクションの
//!   雑音は [`noise`]、弾いていない弦の共鳴は [`resonance`]、
//!   全体は [`engine`]。
//! - 値の持ち主は Song の device (`PluginInstance::param_values`。engine が毎 buffer 送ってくる)。ここは state を持たない。
//! - ペダルは持たない。

mod body;
mod engine;
mod keys;
mod noise;
mod resonance;
mod string;

use std::sync::Arc;

use anyhow::{Result, bail};
use common::plugin_db::BUILTIN_ID_PIANO;
use common::protocol::{PluginParamInfo, RenderMode, TailLength};

use crate::plugin_instance::{
    AudioHalf, AudioProcessorHalf, AuxInputBuf, LoadedPlugin, TimedNoteEvent, TimedParamEvent, TransportContext,
};
use engine::Synth;

struct PianoAudioHalf {
    synth: Synth,
    out: [Vec<f32>; 2],
}

impl AudioProcessorHalf for PianoAudioHalf {
    fn process(
        &mut self,
        frames: u32,
        events: &[TimedNoteEvent],
        param_events: &[TimedParamEvent],
        _input_audio: &[&[f32]],
        _aux_inputs: &[AuxInputBuf<'_>],
        _transport: &TransportContext,
    ) -> Result<bool> {
        let [left, right] = &mut self.out;
        let n = (frames as usize).min(left.len());
        self.synth.process(&mut left[..n], &mut right[..n], events, param_events);
        Ok(true)
    }

    fn output_buffer(&self, channel: usize) -> Option<&[f32]> {
        self.out.get(channel).map(Vec::as_slice)
    }

    fn drain_out_notes_into(&mut self, out: &mut Vec<TimedNoteEvent>) {
        let room = out.capacity() - out.len();
        out.extend(self.synth.ended().iter().take(room).copied());
    }

    fn on_activate(&mut self, sample_rate: f64, max_frames: u32) {
        self.synth.set_sample_rate(sample_rate as f32);
        for out in &mut self.out {
            out.clear();
            out.resize(max_frames as usize, 0.0);
        }
    }

    fn rest(&mut self) {
        self.synth.reset();
    }
}

pub struct Piano {
    audio: Arc<AudioHalf>,
    /// 最後に activate した (sample rate, 最大 frame 数)。
    format: Option<(f64, u32)>,
}

impl Piano {
    pub fn new() -> Self {
        let half = PianoAudioHalf { synth: Synth::new(), out: [Vec::new(), Vec::new()] };
        Self { audio: AudioHalf::new(Box::new(half)), format: None }
    }
}

impl LoadedPlugin for Piano {
    fn id(&self) -> &str {
        BUILTIN_ID_PIANO
    }

    fn name(&self) -> &str {
        "Piano (builtin)"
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
        common::piano::param_table().to_vec()
    }

    fn state_save(&self) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn state_load(&mut self, _data: &[u8]) -> Result<()> {
        Ok(())
    }

    // --- 埋め込み GUI は無い (Par パネルは daw_gui が描く) ---------------------
    fn gui_is_embed_supported(&self) -> bool {
        false
    }

    fn gui_create_embedded(&mut self) -> Result<()> {
        bail!("Piano builtin has no GUI")
    }

    fn gui_get_size(&self) -> Option<(u32, u32)> {
        None
    }

    fn gui_set_scale(&mut self, _scale: f64) -> Result<bool> {
        Ok(false)
    }

    fn gui_set_parent(&mut self, _window: u64) -> Result<()> {
        bail!("Piano builtin has no GUI")
    }

    fn gui_show(&mut self) -> Result<bool> {
        Ok(false)
    }

    fn gui_hide(&self) -> Result<()> {
        Ok(())
    }

    fn gui_destroy(&mut self) {}
}

#[cfg(test)]
mod tests;
