//! 音色を 1 音だけ鳴らした WAV を作る (daw_gui のブラウザの試聴)。載っている FM4 とは関わらない。

use std::path::PathBuf;

use anyhow::Result;
use common::protocol::PluginEvent;
use tokio::sync::mpsc::UnboundedSender;

use super::engine::Synth;
use crate::audition::{Lengths, SAMPLE_RATE, record, save};
use crate::plugin_instance::{ParamEventKind, TimedParamEvent};

const LENGTHS: Lengths = Lengths { held: SAMPLE_RATE as usize * 5 / 4, longest: SAMPLE_RATE as usize * 4, quiet: 0 };

/// 別スレッドで作り、済んだら [`PluginEvent::Fm4Rendered`]。
pub fn spawn(out: UnboundedSender<PluginEvent>, request: u64, values: Vec<(u32, f64)>, key: u8, path: PathBuf) {
    std::thread::spawn(move || {
        let made = sound(&values, key).and_then(|sound| save(&path, request, 1, &sound));
        let _ = out.send(PluginEvent::Fm4Rendered { request, error: made.err().map(|e| format!("{e:#}")) });
    });
}

fn sound(values: &[(u32, f64)], key: u8) -> Result<Vec<f32>> {
    let params: Vec<_> = values.iter().map(|&(id, v)| TimedParamEvent::global(0, id, v, ParamEventKind::Value)).collect();
    let mut synth = Synth::new();
    synth.set_sample_rate(SAMPLE_RATE as f32);
    record(key, LENGTHS, 1, 0, |_, notes, out| {
        synth.process(out, notes, &params);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::fm4_presets::factory;

    #[test]
    fn 付属の音色は全部聞こえ_余韻が消えた所で終わる() {
        let mut ended = 0;
        for p in factory() {
            let values: Vec<_> = (0u32..).zip(p.values).map(|(id, v)| (id, f64::from(v))).collect();
            let out = sound(&values, 60).unwrap();
            assert!(out.iter().any(|s| s.abs() > 0.02) && out.iter().all(|s| s.abs() <= 1.0), "{}", p.name);
            ended += usize::from(out.len() < LENGTHS.longest);
        }
        assert!(ended > factory().len() / 2);
    }
}
