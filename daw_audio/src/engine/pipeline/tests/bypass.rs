//! 再生中のバイパス: 解いたときに、止めた時の続きが鳴らない (`graph::bypass`)。処理できなかった回の音も見る。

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

/// `beats` 拍のノート 1 つを受ける楽器の曲。
fn one_note(dir: &std::path::Path, beats: f64) -> Song {
    let mut song = bar_song(dir, 120.0, &[], false);
    let mut midi = MidiContent::default();
    let id = midi.alloc_note_id();
    midi.notes.push(Note {
        id,
        start_beat: 0.0,
        duration_beats: beats,
        pitch: 60,
        velocity: 100,
        muted: false,
        probability: common::model::FULL_NOTE_PROBABILITY, feel: Default::default(),
    });
    let content = song.alloc_content(ClipContent::Midi(midi), String::new());
    keep_one_clip(&mut song);
    song.tracks[0].clips[0].content_id = content;
    song.tracks[0].clips[0].length_beats = 64.0;
    with_plugin(song, SYNTH)
}

/// 押したままのノートは、バイパスの間も鳴り続けている。解いたら、そのまま続ける。
#[test]
fn 押したままのノートはバイパスを解いても続く() {
    let dir = bounce_temp_dir("bypass_held");
    let song = one_note(&dir, 1.5);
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

/// 押したままのノートがある間は、音が出ていなくても休ませない (アルペジエータなど)。離してから数える。
#[test]
fn 押したままのノートがある間は_無音でも休ませない() {
    let dir = bounce_temp_dir("bypass_held_quiet");
    let song = one_note(&dir, 16.0);
    let host = Host::start(&song, &DeviceLatencies::new());
    let mut p = player_with("bypass_held_quiet", &dir, &song, &DeviceLatencies::new(), None, Some(&host));
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    p.listen(BLOCKS_PER_SEC / 4);
    bypass(&mut p, &song, true);
    // 偽の楽器が鳴るのは、ノートの頭と終わりの 1 サンプルだけ。離すのは 8 秒の所。
    assert_eq!(peak(&p.listen(BLOCKS_PER_SEC * 7)), 0.0, "前提: 無音");
    assert!(host.asked(ID).is_empty());
    p.listen(BLOCKS_PER_SEC * 5);
    assert!(host.asked(ID).is_empty(), "離してから 5 秒は待つ");
    p.listen(BLOCKS_PER_SEC * 2);
    assert_eq!(host.asked(ID), [RUN_REST]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// バイパス中に処理に失敗し続けるプラグインも、上限の長さで休ませる。
#[test]
fn 処理に失敗し続けても_上限で休ませる() {
    let dir = bounce_temp_dir("bypass_failing");
    let (mut p, host, song) = half_a_second_in("bypass_failing", &dir, true);
    bypass(&mut p, &song, true);
    host.set_away(true);
    p.listen(BLOCKS_PER_SEC * 31);
    host.set_away(false);
    let ran = host.seen(ID).len();
    p.listen(4);
    assert_eq!((host.asked(ID), host.seen(ID).len()), (vec![RUN_REST], ran));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 焼き込みの間は、ほかのトラックが曲から外れる。戻ってから解いても、溜めた音は捨てさせる。
#[test]
fn 曲から外れていた間も_溜めた音のことを忘れない() {
    let dir = bounce_temp_dir("bypass_isolated");
    let (mut p, host, song) = half_a_second_in("bypass_isolated", &dir, true);
    bypass(&mut p, &song, true);
    p.listen(4);
    let mut other = song.clone();
    other.tracks[0].id += 1;
    other.tracks[0].devices.clear();
    (p.send)(AudioCommand::LoadSong { project: KEY, song: other });
    p.listen(4);
    p.shared.pending_seek.store(u64::from(SR) * 6, Ordering::Release);
    bypass(&mut p, &song, true);
    p.listen(4);
    bypass(&mut p, &song, false);
    assert_eq!(peak(&p.listen(BLOCKS_PER_SEC * 3 / 2)), 0.0);
    assert_eq!(host.asked(ID), [RUN_FRESH]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 外れている (作り直しの間・作り直しに失敗した) プラグインは素通しで、音はプラグインの遅れの分だけ遅れて出る (他の道は、
/// その分遅らせてある)。
#[test]
fn 外れたプラグインの素通しは_遅れの分だけ遅れる() {
    let dir = bounce_temp_dir("away_dry");
    let mut song = bar_song(&dir, 120.0, &[], false);
    keep_one_clip(&mut song);
    let song = with_plugin(song, FX);
    let latencies: DeviceLatencies = [(ID, 5_000)].into();
    let play = |away_from: Option<usize>| {
        let host = Host::start(&song, &latencies);
        let mut p = player_with("away_dry", &dir, &song, &latencies, None, Some(&host));
        p.run(4);
        p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
        let mut heard = Vec::new();
        for block in 0..BLOCKS_PER_SEC / 2 {
            if away_from == Some(block) {
                host.set_away(true);
            }
            heard.extend(p.listen(1));
        }
        heard
    };
    let want = play(None);
    assert!(peak(&want) > 0.1, "前提: 鳴っている");
    // 偽のプラグインは届いた音を遅らせて返すだけなので、素通しと同じ音になる。
    assert!(play(Some(0)) == want, "初めから外れている");
    assert!(play(Some(2)) == want, "音を溜めている間に外れた");
    let _ = std::fs::remove_dir_all(&dir);
}

/// ほかのプラグインが応答しなくなって依頼口が塞がると、残りのプラグインにも頼めない。その器に残る、最後に鳴らしたパラアウトを
/// 繰り返さない。
#[test]
fn 依頼できなかったプラグインのパラアウトは黙る() {
    const KIT: u64 = ID + 1;
    let dir = bounce_temp_dir("away_aux");
    let mut song = bar_song(&dir, 120.0, &[], false);
    keep_one_clip(&mut song);
    let out = song.alloc_track_id();
    let mut song = with_plugin(song, FX);
    let Device::Plugin(first) = song.tracks[0].devices[0].clone() else { unreachable!() };
    let aux_outputs = vec![None, Some(common::model::AuxOutputRoute::to_track(out))];
    song.tracks[0].devices.push(Device::Plugin(PluginInstance { id: KIT, aux_outputs, ..first }));
    song.tracks[0].volume = 0.0;
    song.tracks.push(common::model::Track { id: out, ..Default::default() });
    song.enforce_edit_invariants();
    let host = Host::start(&song, &DeviceLatencies::new());
    let mut p = player_with("away_aux", &dir, &song, &DeviceLatencies::new(), None, Some(&host));
    p.run(4);
    p.shared.playback.store(PlaybackCommand::Play as u8, Ordering::Release);
    // 素材が鳴るのは頭のブロックだけ。その音が器に残っているうちに止める。
    assert!(peak(&p.listen(1)) > 0.01, "前提: パラアウトが鳴る");
    host.hang();
    // 先頭のプラグインが時間切れになり、後ろのプラグインには頼めない。
    assert_eq!(peak(&p.listen(8)), 0.0);
    let _ = std::fs::remove_dir_all(&dir);
}
