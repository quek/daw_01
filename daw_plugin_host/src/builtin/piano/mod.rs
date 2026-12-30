//! 内蔵の物理モデルのピアノ (`builtin://daw_01.piano`)。サンプルは使わず、全部計算で鳴らす。
//!
//! - パラメーター表は [`common::piano`]、鍵ごとの弦とハンマーの値は [`keys`]、弦とハンマーは [`string`]、響板は [`body`]、打鍵の
//!   衝撃は [`case`]、鍵とアクションの雑音は [`noise`]、弾いていない弦の共鳴は [`resonance`]、全体は [`engine`]。
//! - 値の持ち主は Song の device (`PluginInstance::param_values`。engine が毎 buffer 送ってくる)。ここは state を持たない。
//! - ペダルは持たない。

mod body;
mod case;
mod engine;
mod keys;
mod noise;
mod resonance;
mod string;

use anyhow::Result;
use common::plugin_db::BUILTIN_ID_PIANO;

use crate::builtin::synth::BuiltinSynth;
use crate::plugin_instance::{AudioProcessorHalf, AuxInputBuf, TimedNoteEvent, TimedParamEvent, TransportContext};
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
        self.synth.ended().copy_into(out);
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

pub fn new() -> BuiltinSynth {
    let half = PianoAudioHalf { synth: Synth::new(), out: [Vec::new(), Vec::new()] };
    BuiltinSynth::new(BUILTIN_ID_PIANO, "Piano (builtin)", common::piano::param_table(), Box::new(half))
}

#[cfg(test)]
mod tests;
