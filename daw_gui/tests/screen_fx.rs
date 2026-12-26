//! マスターの映像効果を DAW の画面にかける (`docs/plan_daw_screen_mv.md` §6) を、私設の sway headless の中で確かめる
//! (`make test-wayland`)。操作は `tests/scripts/screen_fx.js`。曲は、左に画像を 1 枚重ね、マスターか、
//! 画像のトラックをまとめたグループトラックに、映像効果を 1 つ挿したもの。
#![cfg(target_os = "linux")]

#[path = "../../editor_shell/tests/wl_support/mod.rs"]
mod wl_support;
mod screen_export_support;

use std::path::Path;
use std::time::Duration;

use common::model::{
    AutomationClip, AutomationContent, AutomationLane, AutomationPoint, AutomationTarget, Clip, ClipContent, Device, ImageContent, ImageEvent, ImageSource, ImageSourcePath, PluginInstance, Song, Track,
};
use common::plugin_format::PluginFormat;
use common::port_config::PortConfig;
use wl_support::{Proc, grab, screenshot};

const T: Duration = Duration::from_secs(40);

const INVERT: &str = "builtin.video.invert";

/// 効果を挿す所。
#[derive(Clone, Copy)]
enum At {
    Master,
    Group,
}

/// `effect` の 1 つ目の param は、8.5 拍で 0 から 1 へ跳ぶオートメーションを持つ (0〜8 拍はレーンの既定値の 1)。
fn write_song(dir: &Path, name: &str, effect: &str, at: At, bypassed: bool) {
    let png = dir.join("card.png");
    image::RgbImage::from_pixel(64, 64, image::Rgb([230, 60, 60])).save(&png).unwrap();
    let mut song = Song { video_resolution: (1920, 1080), ..Song::default() };
    song.media.image_sources.insert(
        1,
        ImageSource { path: ImageSourcePath::Absolute(png), name: "card".into(), width: 64, height: 64, format: "Png".into() },
    );
    let event = ImageEvent {
        source_id: 1,
        event_length_beats: 16.0,
        x: 0.0,
        y: 0.25,
        w: 0.25,
        h: 0.5,
        ..ImageEvent::default()
    };
    song.clip_contents.insert(1, ClipContent::Image(ImageContent { events: vec![event] }));
    song.tracks = vec![Track { id: 2, name: "Group".into(), ..Track::default() }, Track {
        id: 1,
        parent_group_id: Some(2),
        name: "MV".into(),
        clips: vec![Clip { id: 1, start_beat: 0.0, length_beats: 16.0, content_id: 1, ..Clip::default() }],
        ..Track::default()
    }];
    let ports = PortConfig { has_video_input: true, has_video_output: true, ..PortConfig::default() };
    let device = Device::Plugin(PluginInstance {
        id: 900,
        bypassed,
        ..PluginInstance::with_ports(effect.into(), PluginFormat::Builtin, ports)
    });
    match at {
        At::Master => song.master_fx_chain.push(device),
        At::Group => song.tracks[0].devices.push(device),
    }
    let point = |time_beat, value| AutomationPoint { time_beat, value, ..AutomationPoint::default() };
    let points = vec![point(0.0, 0.0), point(0.49, 0.0), point(0.5, 1.0), point(8.0, 1.0)];
    song.clip_contents.insert(2, ClipContent::Automation(AutomationContent { points, ..AutomationContent::default() }));
    let amount = AutomationTarget::PluginParam { device_id: 900, param_id: 0, legacy_device_index: None };
    let mut lane = AutomationLane::new(amount, 1.0);
    lane.id = 1;
    lane.clips = vec![AutomationClip { id: 1, start_beat: 8.0, length_beats: 8.0, content_id: 2, ..AutomationClip::default() }];
    match at {
        At::Master => song.song_lanes.push(lane),
        At::Group => song.tracks[0].automation_lanes.push(lane),
    }
    common::project::save(dir.join(format!("{name}.daw")), &song).unwrap();
}

/// 書き出し (8〜9 拍): マスターの効果は UI だけ、グループトラックの効果は重ねた画像だけに、オートメーションの値で効く。
/// 手元の表示が ON でも二重にはかからない (Invert を 2 回かけると元に戻る)。映像だけの書き出しには、マスターの効果は
/// かからない。
#[test]
#[ignore = "make test-wayland"]
fn an_exported_master_effect_changes_the_ui_and_not_the_overlay() {
    wl_support::write_empty_plugin_db();
    let tmp = tempfile::tempdir().unwrap();
    let out = screen_export_support::out_dir(tmp.path());
    for (name, at, bypassed) in [("off", At::Master, true), ("master", At::Master, false), ("group", At::Group, false)] {
        write_song(&out, name, INVERT, at, bypassed);
    }
    screen_export_support::run_script("screen_fx.js", &[format!("out={}", out.display()), "export=off,master,group".into()], tmp.path());
    // 960x540 の中の矩形で、効果の無い絵と違う画素の割合を (跳ぶ前, 跳んだ後) で。`kind` = 画面ごと / 映像だけ。
    let diff = |name: &str, kind: &str, (x, y, w, h): (usize, usize, usize, usize)| {
        let frames = |name: &str| {
            let all = screen_export_support::frames(&out.join(format!("{name}{kind}.mp4")), &format!("crop={w}:{h}:{x}:{y}"), w * h);
            assert_eq!(all.len(), 5, "{name}{kind}");
            all
        };
        let (off, on) = (frames("off"), frames(name));
        [0, 4].map(|n| screen_export_support::changed(&off[n], &on[n]) as f64 / (w * h) as f64)
    };
    // 画像の内側と、画像の掛からない右側の UI。
    let (card, ui) = ((20, 150, 200, 240), (400, 40, 540, 460));
    let jumps = |d: [f64; 2]| d[0] < 0.01 && d[1] > 0.9;
    let spared = |d: [f64; 2]| d.iter().all(|d| *d < 0.01);
    let (on_ui, on_card) = (diff("master", "", ui), diff("master", "", card));
    assert!(jumps(on_ui) && spared(on_card), "マスターは UI だけ: UI {on_ui:?} / 画像 {on_card:?}");
    let video_only = diff("master", "_video", card);
    assert!(spared(video_only), "映像だけの書き出しにはかからない: {video_only:?}");
    for kind in ["", "_video"] {
        let on_card = diff("group", kind, card);
        assert!(jumps(on_card), "グループの効果は中の画像にかかる{kind}: {on_card:?}");
    }
}

/// 手元の画面: 既定ではかからず、ON の間だけ UI にかかり、OFF で元に戻る。重ねた画像はどちらでも同じ。残像の効果は、
/// 停止中に操作しても前の画面を残さない。
#[test]
#[ignore = "make test-wayland"]
fn the_window_shows_screen_effects_only_while_turned_on() {
    wl_support::write_empty_plugin_db();
    let tmp = tempfile::tempdir().unwrap();
    write_song(tmp.path(), "master", INVERT, At::Master, false);
    write_song(tmp.path(), "echo", "builtin.video.echo_trails", At::Master, false);
    let args = [format!("out={}", tmp.path().display()), "live=1".into()];
    let mut p = Proc::spawn(&mut screen_export_support::script_command("screen_fx.js", &args, tmp.path()));
    // 1280x720 の窓の中の、画像の内側と、UI (メーターや状態の文が動く端は避ける)。
    let mut shot = |step: &str| {
        p.expect(&format!("STEP {step}"), T);
        screenshot(&format!("screen_fx_{step}"));
        (grab((30, 200, 260, 320)), grab((420, 350, 500, 100)), grab((370, 480, 600, 200)))
    };
    let (before, on, after) = (shot("before"), shot("on"), shot("after"));
    let (mixer, trail, clean) = (shot("mixer"), shot("trail"), shot("clean"));
    // 違う画素の割合。
    let diff = |a: &[[u8; 3]], b: &[[u8; 3]]| screen_export_support::changed(a.as_flattened(), b.as_flattened()) as f64 / (a.len() * 3) as f64;
    assert!(before.0.iter().all(|c| c[0] > 200 && c[1] < 90), "画像が重なっている: {:?}", before.0[0]);
    assert!(diff(&before.0, &on.0) < 0.01, "重ねた画像にはかからない");
    let (shown, restored) = (diff(&before.1, &on.1), diff(&before.1, &after.1));
    assert!(shown > 0.9, "UI にかかる: {shown}");
    assert!(restored < 0.01, "OFF で戻る: {restored}");
    let (moved, left) = (diff(&mixer.2, &trail.2), diff(&trail.2, &clean.2));
    assert!(moved > 0.01, "Mixer を閉じて画面が変わった: {moved}");
    assert!(left < 0.001, "閉じた Mixer の跡が残っていない: {left}");
    assert_eq!(p.wait_exit(T), Some(0));
}
