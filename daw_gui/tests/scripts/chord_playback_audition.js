// 「再生中も鳴らす」(コードトラックを試聴トラックで鳴らす、docs/plan_chord_track.md §3.4) を実プロセスで確かめる。
// harness: daw_gui/tests/launch/chord_smoke.rs (書き出した WAV に入らないことはそちら)。

function fail(msg) {
  throw new Error("chord_playback_audition.js: " + msg);
}
const chordEvent = (ev) => daw.chordEvent(JSON.stringify(ev));
const FM4 = "builtin://daw_01.fm4";

daw.loadSongFromObject({
  bpm: 120.0, time_sig: [4, 4], length_beats: 16.0, next_track_id: 2,
  tracks: [{
    id: 1, name: "Inst", volume: 1.0, pan: 0.0, muted: false, solo: false, clips: [], next_clip_id: 1,
    devices: [{
      plugin_id: FM4, format: "Builtin", state: null,
      ports: { has_note_input: true, has_note_output: false, has_audio_input: false, has_audio_output: true },
    }],
  }],
});
daw.setSlotPlugin(1, 0, "builtin", FM4, FM4);
daw.waitForPluginLoaded(1, 0, 30000);
chordEvent({ Chord: { Place: { start: 0, len: 16, chord: JSON.parse(daw.parseChord("C")) } } });

function playPeak(label) {
  daw.appTick(); // 設定は on_tick で engine へ送る。
  daw.sleepMs(100);
  daw.appPlay();
  const peak = daw.trackPeak(1, 500);
  daw.appStop();
  daw.reinitForExport(30000); // 余韻を次へ持ち越さない。
  daw.log(`${label}: ${peak}`);
  return peak;
}

if (playPeak("試聴トラック未選択") > 0) fail("試聴トラックが無いのに鳴った");
chordEvent({ ChordTool: { SetAuditionTrack: 1 } });
chordEvent({ ChordTool: { SetAuditionWhilePlaying: true } });
if (playPeak("ON") < 0.01) fail("ON で鳴らない");
daw.exportWav(daw.scriptArgs.output, 60000);
chordEvent({ ChordTool: { SetAuditionWhilePlaying: false } });
if (playPeak("OFF") > 0) fail("OFF でも鳴った");
