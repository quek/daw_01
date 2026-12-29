// 内蔵 FM シンセ (builtin://daw_01.fm4) を DAW の全経路で鳴らす。daw_gui --script で headless 実行。
// harness: daw_gui/tests/launch/fm4_smoke.rs (書き出した WAV の判定はそちら)。
//
//   <output>          既定の音
//   <output>.edit.wav つまみ (OP2 Level = 変調の深さ) を 0 にした音
//   <output>.undo.wav そのつまみ操作を undo した音 (= 既定の音に戻るはず)
//   <output>.preset.wav 付属の別の音色へ送った音
//   <output>.back.wav   送ったのを undo した音 (= 既定の音に戻るはず)

function fail(msg) {
  throw new Error("fm4_smoke.js: " + msg);
}

const FM4 = "builtin://daw_01.fm4";
const notes = [57, 60, 64, 69].map(function (pitch, i) {
  return { start_beat: i * 0.5, duration_beats: 1.5, pitch: pitch, velocity: 100 };
});

daw.loadSongFromObject({
  bpm: 120.0,
  time_sig: [4, 4],
  length_beats: 8.0,
  tracks: [
    {
      id: 1,
      name: "FM4",
      volume: 1.0,
      pan: 0.0,
      muted: false,
      solo: false,
      clips: [{ id: 1, name: "notes", start_beat: 0.0, length_beats: 4.0, content_id: 1 }],
      next_clip_id: 2,
      devices: [
        {
          plugin_id: FM4,
          format: "Builtin",
          state: null,
          ports: { has_note_input: true, has_note_output: false, has_audio_input: false, has_audio_output: true },
        },
      ],
    },
  ],
  next_track_id: 2,
  clip_contents: { 1: { notes: notes } },
  next_content_id: 2,
});
daw.setSlotPlugin(1, 0, "builtin", FM4, FM4);
daw.waitForPluginLoaded(1, 0, 30000);

let level = null;
for (let waited = 0; level === null; waited += 50) {
  if (waited > 10000) fail("param の一覧が届かない");
  level = JSON.parse(daw.pluginParamsJson(1, 0)).find((p) => p.name === "OP2 Level") || null;
  daw.sleepMs(50);
}

daw.exportWav(daw.scriptArgs.output, 60000);
daw.appSetPluginParam(1, 0, level.id, 0);
daw.sleepMs(300);
daw.exportWav(daw.scriptArgs.output + ".edit.wav", 60000);
daw.appUndo();
daw.sleepMs(300);
daw.exportWav(daw.scriptArgs.output + ".undo.wav", 60000);
daw.appStepFm4Preset(1, 0, 5);
daw.sleepMs(300);
daw.exportWav(daw.scriptArgs.output + ".preset.wav", 60000);
daw.appUndo();
daw.sleepMs(300);
daw.exportWav(daw.scriptArgs.output + ".back.wav", 60000);
