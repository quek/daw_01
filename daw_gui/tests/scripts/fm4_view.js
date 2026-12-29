// 鳴っている FM4 の中身 (ボイスごとのエンベロープと、最後に弾いた音の音色) が画面の側に届く。
// harness: daw_gui/tests/launch/fm4_smoke.rs

function fail(msg) {
  throw new Error("fm4_view.js: " + msg);
}

const FM4 = "builtin://daw_01.fm4";
daw.loadSongFromObject({
  bpm: 120.0,
  time_sig: [4, 4],
  length_beats: 64.0,
  tracks: [
    {
      id: 1,
      name: "FM4",
      volume: 1.0,
      pan: 0.0,
      muted: false,
      solo: false,
      clips: [{ id: 1, name: "notes", start_beat: 0.0, length_beats: 64.0, content_id: 1 }],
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
  clip_contents: { 1: { notes: [{ start_beat: 0.0, duration_beats: 2.0, pitch: 60, velocity: 100 }, { start_beat: 0.5, duration_beats: 1.5, pitch: 67, velocity: 100 }] } },
  next_content_id: 2,
});
daw.setSlotPlugin(1, 0, "builtin", FM4, FM4);
daw.waitForPluginLoaded(1, 0, 30000);

let params = [];
for (let waited = 0; params.length === 0; waited += 50) {
  if (waited > 10000) fail("param の一覧が届かない");
  params = JSON.parse(daw.pluginParamsJson(1, 0));
  daw.sleepMs(50);
}

const device = JSON.parse(daw.inspectSongJson()).tracks[0].devices[0].id;
const view = () => JSON.parse(daw.fm4ViewJson(device));
// 条件を満たす中身が届くまで待つ。
function until(what, ok) {
  let last = null;
  for (let waited = 0; waited < 8000; waited += 10) {
    last = view();
    if (ok(last)) return last;
    daw.sleepMs(10);
  }
  return fail(what + ": " + JSON.stringify(last));
}

if (view().voices.length !== 0) fail("鳴らす前から届いている");
daw.play();
const both = until("2 音とも届かない", (v) => v.voices.length === 2 && v.voices.every((x) => !x.released));
daw.log("both " + JSON.stringify(both));
if (!both.voices.every((x) => x.env[0] > 0 && x.env[0] <= 1)) fail("エンベロープが範囲の外");
if (Math.abs(both.ratio[3] - 14) > 1e-3) fail("OP4 の比: " + both.ratio);
const before = both.voices[0].env[0];
until("減衰が進まない", (v) => v.voices.length > 0 && v.voices[0].env[0] < before);
until("離したことが届かない", (v) => v.voices.length > 0 && v.voices.every((x) => x.released));
until("鳴り終わりが届かない", (v) => v.voices.length === 0);
daw.stop();
