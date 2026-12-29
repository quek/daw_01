//! 再生中のバイパス: 解いたときに、止めた時の続きが鳴らない (`graph::bypass`)。

use super::*;
use common::model::{ClipContent, Device, MidiContent, Note, PluginInstance};
use common::plugin_format::PluginFormat;
use common::port_config::PortConfig;
use common::process_data::{RUN_FRESH, RUN_REST};

const FX: PortConfig = PortConfig {
    has_note_input: false,
    has_note_output: false,
    has_audio_output: true,
    has_audio_input: true,
    has_video_input: false,
    has_video_output: false,
};
const SYNTH: PortConfig = PortConfig { has_note_input: true, has_audio_input: false, ..FX };
const ID: u64 = 700;
/// 偽のプラグインが音を溜めておく長さ (1 秒。遅れとしては知らせない = ディレイ)。
const DELAY: u32 = SR;
const BLOCKS_PER_SEC: usize = (SR as usize).div_ceil(N);

/// 1 つのトラックに `ports` のプラグインを挿した曲。
fn with_plugin(mut song: Song, ports: PortConfig) -> Song {
    song.tracks.truncate(1);
    let plugin = PluginInstance { id: ID, ..PluginInstance::with_ports("test.delay".into(), PluginFormat::Clap, ports) };
    song.tracks[0].devices = vec![Device::Plugin(plugin)];
    song.enforce_edit_invariants();
    song
}

/// クリップを頭の 1 つだけにする。
fn keep_one_clip(song: &mut Song) {
    song.tracks[0].clips.truncate(1);
    song.tracks[0].clips[0].start_beat = 0.0;
}

fn bypass(p: &mut Player, song: &Song, on: bool) {
    let mut song = song.clone();
    song.for_each_plugin_mut(&mut |p| p.bypassed = on);
    (p.send)(AudioCommand::LoadSong { project: KEY, song });
}

fn peak(heard: &[(f32, f32)]) -> f32 {
    heard.iter().fold(0.0, |m, (l, r)| m.max(l.abs()).max(r.abs()))
}

/// 頭にだけ音のある曲を、1 秒のディレイを通して 0.5 秒鳴らした所。
fn half_a_second_in(tag: &str, dir: &std::path::Path, clears: bool) -> (Player, Host, Song) {
    let mut song = bar_song(dir, 120.0, &[], false);
    keep_one_clip(&mut song);
    let song = with_plugin(song, FX);
    let host = Host::start(&song, &[(ID, DELAY)].into());
    host.set_clears(clears);
    let mut p = player_with(tag, dir, &song, &DeviceLatencies::new(), None, Some(&host));
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    p.listen(BLOCKS_PER_SEC / 2);
    (p, host, song)
}

/// 鳴り止む前に解いたら、溜めた音を捨てさせてから鳴らす。
#[test]
fn 鳴り止む前にバイパスを解いても_古い繰り返しは鳴らない() {
    let dir = bounce_temp_dir("bypass_early");
    let (mut p, _host, _) = half_a_second_in("bypass_control", &dir, true);
    assert!(peak(&p.listen(BLOCKS_PER_SEC)) > 0.05, "前提: 何もしなければ、溜めた音がこの後に鳴る");

    let (mut p, host, song) = half_a_second_in("bypass_early", &dir, true);
    bypass(&mut p, &song, true);
    p.listen(BLOCKS_PER_SEC / 4);
    // 曲の音のもう無い所へ飛んでから解く。
    p.shared.pending_seek.store(u64::from(SR) * 6, Ordering::Release);
    p.listen(4);
    assert!(host.asked(ID).is_empty(), "回したまま");
    bypass(&mut p, &song, false);
    assert_eq!(peak(&p.listen(BLOCKS_PER_SEC * 3 / 2)), 0.0);
    assert_eq!(host.asked(ID), [RUN_FRESH], "捨てさせるのは解いた回だけ");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 捨てさせても捨てないプラグイン (LV2 も) でも、鳴り止むまで回してから休ませるので、古い音は残らない。
#[test]
fn 鳴り止んだら休ませ_解いても古い音は鳴らない() {
    let dir = bounce_temp_dir("bypass_long");
    let (mut p, host, song) = half_a_second_in("bypass_long", &dir, false);
    bypass(&mut p, &song, true);
    p.shared.pending_seek.store(u64::from(SR) * 4, Ordering::Release);
    p.listen(BLOCKS_PER_SEC * 8);
    assert_eq!(host.asked(ID), [RUN_REST]);
    let ran = host.seen(ID).len();
    p.listen(BLOCKS_PER_SEC);
    assert_eq!(host.seen(ID).len(), ran, "休んだら回さない");
    bypass(&mut p, &song, false);
    assert_eq!(peak(&p.listen(BLOCKS_PER_SEC * 3 / 2)), 0.0);
    assert_eq!(host.asked(ID), [RUN_REST], "もう捨てる物は無い");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 押したままのノートは、バイパスの間も鳴り続けている。解いたら、そのまま続ける。
#[test]
fn 押したままのノートはバイパスを解いても続く() {
    let dir = bounce_temp_dir("bypass_held");
    let mut song = bar_song(&dir, 120.0, &[], false);
    let mut midi = MidiContent::default();
    let id = midi.alloc_note_id();
    midi.notes.push(Note {
        id,
        start_beat: 0.0,
        duration_beats: 1.5,
        pitch: 60,
        velocity: 100,
        muted: false,
        probability: common::model::FULL_NOTE_PROBABILITY,
    });
    let content = song.alloc_content(ClipContent::Midi(midi), String::new());
    keep_one_clip(&mut song);
    song.tracks[0].clips[0].content_id = content;
    let song = with_plugin(song, SYNTH);
    let host = Host::start(&song, &DeviceLatencies::new());
    let mut p = player_with("bypass_held", &dir, &song, &DeviceLatencies::new(), None, Some(&host));
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    let quarter = BLOCKS_PER_SEC / 4;
    assert!(peak(&p.listen(quarter)) > 0.05, "前提: ノートが届いた");
    // 0.25 秒から 0.5 秒: 押したまま。
    bypass(&mut p, &song, true);
    p.listen(quarter);
    bypass(&mut p, &song, false);
    p.listen(quarter / 2);
    assert!(host.asked(ID).is_empty());
    // 0.625 秒から: 離した後 (0.75 秒) に解く。
    bypass(&mut p, &song, true);
    p.listen(quarter);
    bypass(&mut p, &song, false);
    p.listen(2);
    assert_eq!(host.asked(ID), [RUN_FRESH]);
    let _ = std::fs::remove_dir_all(&dir);
}
