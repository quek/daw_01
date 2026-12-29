// 発音中の楽器をバイパスし、その間にノートが終わってから戻す。鳴りっぱなしにならない。
// harness: daw_gui/tests/launch/fm4_smoke.rs

function fail(msg) {
  throw new Error("bypass_stuck_note.js: " + msg);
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
  clip_contents: { 1: { notes: [{ start_beat: 0.0, duration_beats: 2.0, pitch: 60, velocity: 100 }] } },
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
// 押している間は減らない音にする。
const sustain = params.find((p) => p.name === "OP1 Sustain") || fail("OP1 Sustain が無い: " + params.map((p) => p.name));
daw.appSetPluginParam(1, 0, sustain.id, 100);
daw.sleepMs(300);

const device = JSON.parse(daw.inspectSongJson()).tracks[0].devices[0].id;
const bypass = (on) => daw.setDevicesBypassed(JSON.stringify([device]), on);
daw.play();
const playing = daw.trackPeak(1, 300);
bypass(true);
daw.sleepMs(1200); // ノートは 1 秒目に終わる
const bypassed = daw.trackPeak(1, 200);
bypass(false);
daw.sleepMs(500);
const back = daw.trackPeak(1, 500);
daw.stop();
daw.log("peaks " + JSON.stringify({ playing: playing, bypassed: bypassed, back: back }));
if (!(playing > 0.01)) fail("鳴っていない: " + playing);
if (bypassed > 0.001) fail("バイパス中に鳴っている: " + bypassed);
if (back > 0.001) fail("戻した後も鳴りっぱなし: " + back);
