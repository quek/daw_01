//! 音色を 1 音だけ鳴らした WAV を作る (daw_gui のブラウザの試聴)。載っている FM4 とは関わらない。

use std::path::{Path, PathBuf};

use anyhow::Result;
use common::protocol::PluginEvent;
use tokio::sync::mpsc::UnboundedSender;

use super::engine::Synth;
use crate::plugin_instance::{NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent};

const SAMPLE_RATE: u32 = 48_000;
/// 押している長さと、余韻も入れた長さの上限。
const HELD: usize = SAMPLE_RATE as usize * 5 / 4;
const LONGEST: usize = SAMPLE_RATE as usize * 4;
const BLOCK: usize = 512;
/// 聞こえなくなったとみなす大きさ。
const SILENT: f32 = 2e-4;

/// 別スレッドで作り、済んだら [`PluginEvent::Fm4Rendered`]。
pub fn spawn(out: UnboundedSender<PluginEvent>, request: u64, values: Vec<(u32, f64)>, key: u8, path: PathBuf) {
    std::thread::spawn(move || {
        let error = render(request, &values, key, &path).err().map(|e| format!("{e:#}"));
        let _ = out.send(PluginEvent::Fm4Rendered { request, error });
    });
}

/// `request` は書きかけのファイルの名前に使う (同じ音を続けて頼まれても、2 本で 1 つのファイルへ書かない)。
fn render(request: u64, values: &[(u32, f64)], key: u8, path: &Path) -> Result<()> {
    let part = path.with_extension(format!("{request}.part"));
    write(values, key, &part)?;
    Ok(std::fs::rename(&part, path)?)
}

fn write(values: &[(u32, f64)], key: u8, path: &Path) -> Result<()> {
    let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut wav = hound::WavWriter::create(path, spec)?;
    for s in sound(values, key) {
        wav.write_sample(s)?;
    }
    Ok(wav.finalize()?)
}

fn sound(values: &[(u32, f64)], key: u8) -> Vec<f32> {
    let params: Vec<_> = values.iter().map(|&(id, v)| TimedParamEvent::global(0, id, v, ParamEventKind::Value)).collect();
    let note_id = 0;
    let mut synth = Synth::new();
    synth.set_sample_rate(SAMPLE_RATE as f32);
    let mut out = vec![0.0; LONGEST];
    for (i, block) in out.chunks_mut(BLOCK).enumerate() {
        let at = i * BLOCK;
        let event = if at == 0 {
            Some(NoteTransition::On { note_id, key, velocity: 0.8 })
        } else {
            (at..at + BLOCK).contains(&HELD).then_some(NoteTransition::Off { note_id, key })
        };
        let notes: Vec<_> = event.map(|event| TimedNoteEvent { time: 0, event }).into_iter().collect();
        synth.process(block, &notes, &params);
        if at > HELD && block.iter().all(|s| s.abs() < SILENT) {
            out.truncate(at);
            break;
        }
    }
    out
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
            let out = sound(&values, 60);
            assert!(out.iter().any(|s| s.abs() > 0.02) && out.iter().all(|s| s.abs() <= 1.0), "{}", p.name);
            ended += usize::from(out.len() < LONGEST);
        }
        assert!(ended > factory().len() / 2);
    }
}
