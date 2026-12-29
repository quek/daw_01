// 鳴らした直後・再生中に焼いても、音源の余韻が焼いた音に入らないことを測る (Bounce 2 種と Glue)。
// harness: daw_gui/tests/launch/fm4_smoke.rs (書き出した WAV の比較はそちら)。
//
// 焼いた結果を <output>.<焼き方>.<始め方>.wav へ書き出す。始め方は
//   clean    読み込んだだけで、まだ鳴らしていない
//   ringing  鳴らして止めた直後 (余韻が残っている)
//   playing  再生中 (ノートが押さえられている)

function fail(msg) {
  throw new Error("bake_clean_start.js: " + msg);
}

function waitFor(label, done) {
  for (let elapsed = 0; elapsed < 30000; elapsed += 20) {
    const value = done();
    if (value) return value;
    daw.sleepMs(20);
  }
  fail(label + " が終わらない");
}

const song = () => JSON.parse(daw.inspectSongJson());
const contentOf = (s, clip) => s.clip_contents[clip.content_id];
const FM4 = "builtin://daw_01.fm4";
const KEY = JSON.stringify({ track_id: 1, clip_id: 1 });

// 焼くクリップ (1) は頭の半拍が無音なので、残った音はそこに出る。鳴らす用のクリップ (2) は後ろに置く。
daw.loadSongFromObject({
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
      clips: [
        { id: 1, name: "bake", start_beat: 0.0, length_beats: 2.0, content_id: 1 },
        { id: 2, name: "ring", start_beat: 8.0, length_beats: 8.0, content_id: 2 },
      ],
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
  clip_contents: {
    1: { notes: [{ start_beat: 0.5, duration_beats: 0.5, pitch: 60, velocity: 100 }] },
    2: { notes: [57, 64, 69].map((pitch) => ({ start_beat: 0.0, duration_beats: 8.0, pitch: pitch, velocity: 120 })) },
  },
  next_content_id: 3,
});
daw.setSlotPlugin(1, 0, "builtin", FM4, FM4);
daw.waitForPluginLoaded(1, 0, 30000);
daw.sleepMs(300);

// 音源は載せたまま (device id が同じ)、曲だけを焼く前に戻す。
const ORIGINAL = daw.inspectSongJson();
function load() {
  daw.appLoadSongJson(ORIGINAL);
  daw.sleepMs(300);
}

const isAudio = (s, clip) => !!clip && (contentOf(s, clip).events || []).length > 0;
const bakes = {
  with_fx: () => {
    daw.setTimeSelection(0.0, 2.0, JSON.stringify([1]));
    daw.dispatchBounceWithFx(KEY);
    waitFor("Bounce (with FX)", () => song().tracks.length === 2);
  },
  in_place: () => {
    daw.setTimeSelection(0.0, 2.0, JSON.stringify([1]));
    daw.dispatchBounceInPlace(KEY);
    waitFor("Bounce In Place", () => { const s = song(); return isAudio(s, s.tracks[0].clips[0]); });
  },
  glue: () => {
    const before = song().tracks[0].clips[0].content_id;
    daw.setTimeSelection(0.0, 2.0, JSON.stringify([1]));
    daw.dispatchGlue();
    waitFor("Glue", () => song().tracks[0].clips[0].content_id !== before);
  },
};

const starts = {
  clean: () => {},
  ringing: () => {
    daw.appSeek(8.0);
    daw.play();
    waitFor("再生", () => daw.trackPeak(1, 50) > 0.01);
    daw.sleepMs(300);
    daw.stop();
  },
  playing: () => {
    daw.appSeek(8.0);
    daw.play();
    waitFor("再生", () => daw.trackPeak(1, 50) > 0.01);
    daw.sleepMs(300);
  },
};

for (const how of Object.keys(bakes)) {
  for (const start of Object.keys(starts)) {
    load();
    if (how === "glue") bakes.in_place(); // Glue が焼くのは音声のクリップ。音源は同じトラックに残っている。
    starts[start]();
    bakes[how]();
    // 焼いている間だけ止まり、焼き終えたら続きから鳴る。
    if (start === "playing") {
      const beat = daw.transportState().beat;
      waitFor(how + ": 焼いた後に再生が進まない", () => daw.transportState().beat > beat);
    }
    daw.stop();
    daw.sleepMs(300);
    daw.reinitForExport(30000);
    daw.exportWavRange(daw.scriptArgs.output + "." + how + "." + start + ".wav", 0, 2, 60000);
  }
}
