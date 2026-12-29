//! MIDI のセルへの録音を実プロセスで一周させる (`tests/scripts/cell_rec_midi.js`)。

use crate::script;

#[test]
fn a_midi_cell_recording_loops_and_can_be_undone() {
    script::run("cell_rec_midi.js", &[]);
}
