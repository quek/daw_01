//! FM4: 内蔵の 4 オペレーター FM シンセ (`builtin://daw_01.fm4`)。
//!
//! - パラメーター表は [`common::fm4`]、発音部は [`engine`]、ボイスごとのフィルターは [`filter`]、8 ボイス並列の演算は [`crate::builtin::simd`]。
//! - 値の持ち主は Song の device (`PluginInstance::param_values`。engine が毎 buffer 送ってくる)。ここは state を持たない。
//! - LFO は持たない: Level / Fine / Pitch 等が DAW の変調をノートごとに受ける。

mod engine;
mod filter;

use std::sync::Arc;

use anyhow::{Result, bail};
use common::plugin_db::BUILTIN_ID_FM4;
use common::protocol::{PluginParamInfo, RenderMode, TailLength};

use crate::plugin_instance::{
    AudioHalf, AudioProcessorHalf, AuxInputBuf, Fm4ViewOut, LoadedPlugin, TimedNoteEvent, TimedParamEvent, TransportContext,
};
use engine::Synth;

struct Fm4AudioHalf {
    synth: Synth,
    /// モノラル (左右に同じ音を出す)。
    out: Vec<f32>,
    view: Fm4ViewOut,
}

impl AudioProcessorHalf for Fm4AudioHalf {
    fn process(
        &mut self,
        frames: u32,
        events: &[TimedNoteEvent],
        param_events: &[TimedParamEvent],
        _input_audio: &[&[f32]],
        _aux_inputs: &[AuxInputBuf<'_>],
        _transport: &TransportContext,
    ) -> Result<bool> {
        let n = (frames as usize).min(self.out.len());
        self.synth.process(&mut self.out[..n], events, param_events);
        if let Some((bridge, device)) = &self.view {
            bridge.publish(device.project, device.device_id, || self.synth.view());
        }
        Ok(true)
    }

    fn output_buffer(&self, channel: usize) -> Option<&[f32]> {
        (channel < 2).then_some(&self.out)
    }

    fn drain_out_notes_into(&mut self, out: &mut Vec<TimedNoteEvent>) {
        let room = out.capacity() - out.len();
        out.extend(self.synth.ended().iter().take(room).copied());
    }

    fn on_activate(&mut self, sample_rate: f64, max_frames: u32) {
        self.synth.set_sample_rate(sample_rate as f32);
        self.out.clear();
        self.out.resize(max_frames as usize, 0.0);
    }

    fn rest(&mut self) {
        self.synth.reset();
    }
}

pub struct Fm4 {
    audio: Arc<AudioHalf>,
    /// 最後に activate した (sample rate, 最大 frame 数)。
    format: Option<(f64, u32)>,
}

impl Fm4 {
    pub fn new(view: Fm4ViewOut) -> Self {
        let half = Fm4AudioHalf { synth: Synth::new(), out: Vec::new(), view };
        Self { audio: AudioHalf::new(Box::new(half)), format: None }
    }
}

impl LoadedPlugin for Fm4 {
    fn id(&self) -> &str {
        BUILTIN_ID_FM4
    }

    fn name(&self) -> &str {
        "FM4 (builtin)"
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
        common::fm4::param_infos()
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
        bail!("FM4 builtin has no GUI")
    }

    fn gui_get_size(&self) -> Option<(u32, u32)> {
        None
    }

    fn gui_set_scale(&mut self, _scale: f64) -> Result<bool> {
        Ok(false)
    }

    fn gui_set_parent(&mut self, _window: u64) -> Result<()> {
        bail!("FM4 builtin has no GUI")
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
#[cfg(test)]
mod preset_tests;
