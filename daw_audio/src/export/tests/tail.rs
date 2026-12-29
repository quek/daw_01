//! 書き出しの終わり: 間の空く響きも最後まで入る。本番と同じ書き出しの経路で描く。

use common::model::{DelayPattern, DelaySettings, Device, NativeDevice, NativeKind, NativeParams, PluginInstance};
use common::plugin_format::PluginFormat;
use common::port_config::PortConfig;
use common::protocol::TailLength;

use super::latency::host::Host;
use super::*;

/// 1 拍目から 1/16 拍だけ鳴り、そこで範囲が終わる曲 (120 BPM)。
fn short_sound(dir: &std::path::Path, device: Device) -> (Song, f64) {
    let (mut song, _) = bounce_source_song(dir, 1.0, 0.0, false);
    song.tracks[0].clips[0].length_beats = 0.25;
    song.tracks[0].devices.push(device);
    let end = song.tracks[0].clips[0].start_beat + 0.25;
    (song, end)
}

fn samples(beats: f64) -> usize {
    (beats * f64::from(BOUNCE_SR) / 2.0) as usize
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0, |m, v| m.max(v.abs()))
}

/// 合間が 0.5 秒より長い内蔵 Delay の繰り返しが、聞こえなくなるまで入る。
#[test]
fn every_repeat_of_a_slow_delay_is_rendered() {
    let dir = bounce_temp_dir("slow_delay");
    let mut delay = NativeDevice::new_added(NativeKind::Delay, 900, 2);
    delay.params = NativeParams::Delay(DelaySettings {
        sync: false,
        time_l_ms: 750.0,
        time_r_ms: 750.0,
        feedback_pct: 50.0,
        pattern: DelayPattern::Stereo,
        mod_depth_pct: 0.0,
        mix_pct: 50.0,
        ..DelaySettings::default()
    });
    let (song, end) = short_sound(&dir, Device::Native(delay));
    let project = ProjectShared::new(common::protocol::ProjectKey(1), 0);
    let span = RenderSpan::RangeCold { start_beat: 0.0, end_beat: end };
    let out = render_span(&EngineShared::new(), &project, &song, span, true);
    let (from, len, gap) = (samples(end - 0.25), samples(0.25), 36_000);
    for k in 1..=4 {
        let at = from + k * gap;
        assert!(peak(&out.l[at..at + len]) > 0.005, "{k} 回目の繰り返し");
    }
    let tail = &out.l[out.l.len() - 23_000..];
    assert!(peak(tail) < 0.001, "最後の音の後の無音だけが残る");
    assert!(out.l.len() < from + 14 * gap, "聞こえない分まで書いている: {}", out.l.len());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 1.25 秒後に音を返すプラグインの音が、長さを答えても答えなくても入る。0 と答えれば待たない。
#[test]
fn a_plugins_late_sound_is_rendered() {
    const LATE: u32 = 60_000;
    let dir = bounce_temp_dir("late_plugin");
    let ports = PortConfig { has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
    let plugin = PluginInstance { id: 901, ..PluginInstance::with_ports("test.late".into(), PluginFormat::Clap, ports) };
    let (song, end) = short_sound(&dir, Device::Plugin(plugin));
    let render = |tail| {
        let host = Host::start(&song, &[(901, LATE)].into());
        host.render_ringing(&song, end, [(901, tail)].into())
    };
    let sounds = samples(end - 0.25) + LATE as usize..samples(end) + LATE as usize;
    for tail in [TailLength::Frames(LATE), TailLength::Unknown] {
        let out = render(tail);
        assert!(peak(&out.l[sounds.clone()]) > 0.1, "{tail:?}");
        assert!((sounds.end + 23_000..=sounds.end + 24_000).contains(&out.l.len()), "{tail:?}: {}", out.l.len());
    }
    assert_eq!(render(TailLength::Frames(0)).l.len(), samples(end) + 24_000);
    std::fs::remove_dir_all(&dir).unwrap();
}
