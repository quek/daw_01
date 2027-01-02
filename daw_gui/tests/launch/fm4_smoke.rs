//! 内蔵 FM シンセを DAW の全経路 (daw_gui → plugin_host → daw_audio → 書き出し) で鳴らす。
//! 発音部そのものの検査は `daw_plugin_host/src/builtin/fm4/tests.rs`。

use crate::{script, wav};

#[test]
fn fm4_sounds_in_export_and_follows_knob_and_undo() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("out.wav");
    script::run_to("fm4_smoke.js", &out, &[]);
    let read = |suffix: &str| {
        let mut path = out.clone().into_os_string();
        path.push(suffix);
        wav::read_export(std::path::Path::new(&path))
    };
    let (default, edited, undone) = (read(""), read(".edit.wav"), read(".undo.wav"));
    let peak = wav::peak(&default.0, 0..default.0.len());
    eprintln!("peak {peak:.4}, {} frames", default.0.len());
    assert!((0.03..1.0).contains(&peak), "既定の音の peak {peak}");
    assert!(default.0 == default.1, "左右は同じ音");
    assert!(edited != default, "つまみが音に効いていない");
    assert!(undone == default, "undo しても音が戻らない");
    let preset = read(".preset.wav");
    let preset_peak = wav::peak(&preset.0, 0..preset.0.len());
    assert!((0.03..1.0).contains(&preset_peak) && preset != default, "音色が音に効いていない (peak {preset_peak})");
    assert!(read(".back.wav") == default, "音色を undo しても音が戻らない");
}

/// 弱く弾いた音は小さく鳴る。再生を止めずに変えたベロシティも、次に鳴る音から効く (判定は script の中)。
#[test]
fn the_velocity_reaches_the_sound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("velocity.wav");
    script::run_to("fm4_velocity.js", &out, &[]);
    let (left, _) = wav::read_export(&out);
    // 120 BPM の 6 拍 = 3 秒ごとに 1 音。
    let (soft, loud) = (wav::peak(&left, 0..48_000), wav::peak(&left, 144_000..192_000));
    eprintln!("peak: 弱 {soft:.4} / 強 {loud:.4}");
    assert!(soft > 0.01 && loud > 3.0 * soft, "弱 {soft} / 強 {loud}");
}

/// 鳴っている中身が、host から画面へ共有メモリで届く (判定は script の中)。
#[test]
fn the_sounding_voices_reach_the_screen() {
    let dir = tempfile::tempdir().expect("tempdir");
    script::run_to("fm4_view.js", &dir.path().join("unused.wav"), &[]);
}

/// 発音中にバイパスし、その間に終わったノートは、戻したときに止まる (判定は script の中)。
#[test]
fn a_note_that_ended_while_bypassed_does_not_hang() {
    let dir = tempfile::tempdir().expect("tempdir");
    script::run_to("bypass_stuck_note.js", &dir.path().join("unused.wav"), &[]);
}

/// 鳴らした直後や再生中に焼いても、音源に残った音は焼いた音に入らない (書き出しと同じく、音源を初期化してから焼く)。
#[test]
fn baking_never_picks_up_what_was_still_sounding() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("bake");
    script::run_to("bake_clean_start.js", &out, &[]);
    let read = |how: &str, start: &str| wav::read_export(&dir.path().join(format!("bake.{how}.{start}.wav"))).0;
    let mut dirty = Vec::new();
    for how in ["with_fx", "in_place", "glue"] {
        let clean = read(how, "clean");
        assert!(wav::peak(&clean, 0..clean.len()) > 0.03, "{how}: 焼いた音が無い");
        for start in ["ringing", "playing"] {
            let baked = read(how, start);
            let diff: Vec<f32> = clean.iter().zip(&baked).map(|(a, b)| a - b).collect();
            let (lead, whole) = (wav::peak(&baked, 0..10_000), wav::peak(&diff, 0..diff.len()));
            eprintln!("{how} / {start}: 頭の無音の peak {lead:.6}, きれいに焼いた音との差 {whole:.6}");
            if baked != clean {
                dirty.push(format!("{how} / {start}"));
            }
        }
    }
    assert!(dirty.is_empty(), "残っていた音が焼き込まれた: {dirty:?}");
}
