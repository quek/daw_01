//! FM4: 内蔵の 4 オペレーター FM シンセ (`builtin://daw_01.fm4`)。
//!
//! - パラメーター表は [`common::fm4`]、発音部は [`engine`]、ボイスごとのフィルターは [`filter`]、8 ボイス並列の演算は [`crate::builtin::simd`]。
//! - 値の持ち主は Song の device (`PluginInstance::param_values`。engine が毎 buffer 送ってくる)。ここは state を持たない。
//! - LFO は持たない: Level / Fine / Pitch 等が DAW の変調をノートごとに受ける。

pub mod audition;
mod engine;
mod filter;

use anyhow::Result;
use common::plugin_db::BUILTIN_ID_FM4;

use crate::builtin::synth::BuiltinSynth;
use crate::plugin_instance::{AudioProcessorHalf, AuxInputBuf, Fm4ViewOut, TimedNoteEvent, TimedParamEvent, TransportContext};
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
        self.synth.ended().copy_into(out);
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

pub fn new(view: Fm4ViewOut) -> BuiltinSynth {
    let half = Fm4AudioHalf { synth: Synth::new(), out: Vec::new(), view };
    BuiltinSynth::new(BUILTIN_ID_FM4, "FM4 (builtin)", common::fm4::param_table(), Box::new(half))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod preset_tests;
