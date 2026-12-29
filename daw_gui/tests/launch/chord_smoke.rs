//! r.md #157 (`docs/plan_chord_track.md`): コードトラックの AppData-driven JS smoke test。
//!
//! `tests/scripts/chord_smoke.js` を `daw_gui --script` で実行する (exit code 0 で pass)。
//! script → `AppEvent::Chord` / `ChordFollow` / `ChordTool` → handler → `edit_song` → Song の配線と、
//! 追従の評価を 1 本で通す。plugin 不要。

use crate::{script, wav};

#[test]
fn chord_smoke_via_script() {
    script::run("chord_smoke.js", &[]);
}

/// 「再生中も鳴らす」は、再生では試聴トラックで鳴り (判定は script の中)、書き出しには入らない。
#[test]
fn chords_sound_on_the_audition_track_while_playing_but_not_in_the_export() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path().join("out.wav");
    script::run_to("chord_playback_audition.js", &out, &[]);
    let (left, _) = wav::read_export(&out);
    assert!(!left.is_empty() && wav::peak(&left, 0..left.len()) == 0.0, "書き出しにコードの試聴が入った");
}
