// 内蔵のピアノ (builtin://daw_01.piano) を DAW の全経路で鳴らす。daw_gui --script で headless 実行。
// harness: daw_gui/tests/launch/piano_smoke.rs (書き出した WAV の判定はそちら)。
//
//   <output>           既定の音
//   <output>.edit.wav  つまみ (Hardness) を 100 にした音
//   <output>.undo.wav  そのつまみ操作を undo した音 (= 既定の音に戻るはず)

const PIANO = "builtin://daw_01.piano";
const n = (start, len, pitch, velocity) => ({ start_beat: start, duration_beats: len, pitch: pitch, velocity: velocity });
// [左手 2 音, 右手 8 分音符 8 つ] を 4 小節。強さは小節ごとに上げる。
const bars = [
  [[45, 52], [64, 69, 72, 76, 72, 69, 71, 72]],
  [[41, 48], [65, 69, 72, 77, 76, 72, 69, 67]],
  [[36, 43], [64, 67, 72, 79, 76, 72, 74, 76]],
  [[43, 50], [62, 67, 71, 74, 83, 79, 74, 71]],
];
const notes = [];
bars.forEach(function (bar, i) {
  bar[0].forEach((p, k) => notes.push(n(i * 4 + k * 0.03, 3.9, p, 62 + i * 14)));
  bar[1].forEach((p, k) => notes.push(n(i * 4 + k * 0.5, 0.95, p, 58 + i * 14 + (k % 4 === 0 ? 10 : 0))));
});
[33, 45, 57, 60, 64, 69, 76, 81].forEach((p, k) => notes.push(n(16 + k * 0.04, 6, p, 104)));

daw.loadSongFromObject({
  bpm: 88.0,
  time_sig: [4, 4],
  length_beats: 24.0,
  tracks: [
    {
      id: 1,
      name: "Piano",
      volume: 1.0,
      pan: 0.0,
      muted: false,
      solo: false,
      clips: [{ id: 1, name: "notes", start_beat: 0.0, length_beats: 24.0, content_id: 1 }],
      next_clip_id: 2,
      devices: [
        {
          plugin_id: PIANO,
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
daw.setSlotPlugin(1, 0, "builtin", PIANO, PIANO);
daw.waitForPluginLoaded(1, 0, 30000);

let hardness = null;
for (let waited = 0; hardness === null; waited += 50) {
  if (waited > 10000) throw new Error("piano_smoke.js: param の一覧が届かない");
  hardness = JSON.parse(daw.pluginParamsJson(1, 0)).find((p) => p.name === "Hardness") || null;
  daw.sleepMs(50);
}

// 画面からの書き出しと同じく、前の余韻 (弾いていない弦の響き) を消してから書き出す。
function exportClean(path) {
  daw.reinitForExport();
  daw.exportWav(path, 60000);
}

exportClean(daw.scriptArgs.output);
daw.appSetPluginParam(1, 0, hardness.id, 100);
daw.sleepMs(300);
exportClean(daw.scriptArgs.output + ".edit.wav");
daw.appUndo();
daw.sleepMs(300);
exportClean(daw.scriptArgs.output + ".undo.wav");
