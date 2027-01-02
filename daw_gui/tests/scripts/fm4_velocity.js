// ベロシティが、曲から音まで届く。harness: daw_gui/tests/launch/fm4_smoke.rs (書き出した WAV の判定はそちら)。
//
//   <output>  弱い音 (ベロシティ 32、0 拍目) と強い音 (127、6 拍目)。どちらも付属の E.Piano
//
// そのあとセルを繰り返し鳴らし、止めずにベロシティを変えて、次に鳴る音から変わることを画面へ返る値で見る。

function fail(msg) {
  throw new Error("fm4_velocity.js: " + msg);
}

const FM4 = "builtin://daw_01.fm4";
const note = (id, start_beat, velocity) => ({ id, start_beat, duration_beats: 0.5, pitch: 60, velocity });
daw.appLoadSongJson(JSON.stringify({
  bpm: 120.0,
  time_sig: [4, 4],
  length_beats: 16.0,
  tracks: [
    {
      id: 1,
      name: "FM4",
      volume: 1.0,
      pan: 0.0,
      muted: false,
      solo: false,
      clips: [{ id: 1, name: "notes", start_beat: 0.0, length_beats: 12.0, content_id: 1 }],
      session_clips: [{ scene_id: 1, clip: { id: 2, start_beat: 0.0, length_beats: 2.0, content_id: 2 }, launch: { looping: true } }],
      next_clip_id: 3,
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
  scenes: [{ id: 1 }],
  next_scene_id: 2,
  clip_contents: {
    1: { type: "Midi", notes: [note(1, 0.0, 32), note(2, 6.0, 127)], next_note_id: 3 },
    2: { type: "Midi", notes: [note(1, 0.0, 127)], next_note_id: 2 },
  },
  next_content_id: 3,
}));
daw.setSlotPlugin(1, 0, "builtin", FM4, FM4);
daw.waitForPluginLoaded(1, 0, 30000);
daw.exportWav(daw.scriptArgs.output, 60000);

const device = JSON.parse(daw.inspectSongJson()).tracks[0].devices[0].id;
// 最後に弾いた音の、エンベロープを除いた OP1 と OP2 の大きさ (= Level とベロシティだけで決まる)。
const levels = () => {
  const v = JSON.parse(daw.fm4ViewJson(device));
  // 鳴っている音が 1 つのときだけ、音色とボイスの組が分かる。
  if (v.voices.length !== 1) return null;
  return [0, 1].map((op) => v.amp[op] / v.voices[0].env[op]);
};
// `ok` な値になるまで待つ。
function until(what, ok) {
  let last = null;
  for (let waited = 0; waited < 8000; waited += 10) {
    last = levels() || last;
    if (last && ok(last)) return last;
    daw.sleepMs(10);
  }
  return fail(what + ": " + JSON.stringify(last));
}
daw.pressSlot(1, 0);
const loud = until("強い音が鳴らない", (l) => l[0] > 0.99);
daw.setNoteVelocity(1, 2, 1, 32);
const soft = until("再生中に下げたベロシティが届かない", (l) => l[0] < 0.9 * loud[0] && l[1] < 0.9 * loud[1]);
daw.log("loud " + JSON.stringify(loud) + " soft " + JSON.stringify(soft));
daw.setNoteVelocity(1, 2, 1, 127);
until("再生中に上げたベロシティが届かない", (l) => l[0] > 0.99);
daw.stop();
