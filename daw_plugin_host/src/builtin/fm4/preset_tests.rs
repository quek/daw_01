//! 付属音色を実際に鳴らす検査: 割れない・無音でない・大きさが揃っている・低音から高音まで使える。

use common::fm4_presets::{FactoryPreset, factory};
use common::meter::compute_block_peak as peak;

use super::engine::Synth;
use crate::plugin_instance::{NoteTransition, ParamEventKind, TimedNoteEvent, TimedParamEvent};

const SR: f32 = 48_000.0;

fn play(p: &FactoryPreset, keys: &[u8], velocity: f64, len: usize) -> Vec<f32> {
    let params: Vec<_> =
        (0u32..).zip(p.values).map(|(id, v)| TimedParamEvent::global(0, id, f64::from(v), ParamEventKind::Value)).collect();
    let notes: Vec<_> = (0u32..)
        .zip(keys)
        .map(|(note_id, &key)| TimedNoteEvent { time: 0, event: NoteTransition::On { note_id, key, velocity } })
        .collect();
    let mut s = Synth::new();
    s.set_sample_rate(SR);
    let mut out = vec![0.0; len];
    for (i, b) in out.chunks_mut(512).enumerate() {
        s.process(b, if i == 0 { &notes } else { &[] }, &params);
    }
    out
}

/// 一番大きい 200 ms の実効値 [dB] (4 つの高さの平均)。
fn loudness(p: &FactoryPreset, velocity: f64) -> f32 {
    let db = |key| {
        let out = play(p, &[key], velocity, 96_000);
        let rms = |w: &[f32]| (w.iter().map(|v| v * v).sum::<f32>() / w.len() as f32).sqrt();
        20.0 * out.windows(9_600).step_by(2_400).map(rms).fold(0.0, f32::max).log10()
    };
    [48, 55, 60, 67].map(db).iter().sum::<f32>() / 4.0
}

#[test]
fn factory_presets_sound_alike_in_level_and_never_clip() {
    let reference = loudness(&factory()[0], 0.8);
    let mut wrong = Vec::new();
    for p in factory() {
        let diff = loudness(p, 0.8) - reference;
        let chord = peak(&play(p, &[48, 60, 64, 67, 72], 0.8, 96_000));
        let volume = p.values[common::fm4::VOLUME as usize];
        println!("{:18} 差 {diff:+.1} dB  和音の peak {chord:.2}  揃う Volume {:.1}", p.name, volume - diff / 0.6);
        for key in [24, 36, 84, 100] {
            assert!(peak(&play(p, &[key], 0.8, 24_000)) > 0.01, "{}: 鍵 {key} が聞こえない", p.name);
        }
        // 短く減る音は、ピークの上限に当たるので実効値では揃わない。
        let peak_limited = diff < 0.0 && chord > 0.85;
        if diff.abs() > 1.0 && !peak_limited || chord > 0.95 {
            wrong.push(p.name);
        }
    }
    assert!(wrong.is_empty(), "大きさが揃っていない: {wrong:?}");
}

/// 叩く・弾く楽器は、弱く弾いたことが聞いて分かる (伸ばす音色とベースは、強さの違いを小さくしてある)。
#[test]
fn struck_and_plucked_presets_follow_the_velocity() {
    use common::fm4_presets::Category::{Bell, Drum, EPiano, Effect, Pluck};
    for p in factory().iter().filter(|p| matches!(p.category, EPiano | Bell | Pluck | Drum | Effect)) {
        let range = loudness(p, 100.0 / 127.0) - loudness(p, 40.0 / 127.0);
        println!("{:18} {range:.1} dB", p.name);
        // 変調の深い音は、弱いほど基音に寄るぶん、大きさの差が縮む (代わりに音色が変わる)。
        assert!(range > 4.0, "{}: ベロシティ 40 と 100 の差が {range:.1} dB しかない", p.name);
    }
}
