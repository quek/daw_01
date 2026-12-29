// LV2 の音源 (MDA ePiano) を MIDI トラックに挿し、書き出しに鳴るかを見る。
// daw_gui --script で headless 実行。harness: daw_gui/tests/real/lv2_real.rs (bundle / uri を --arg で渡し、
// 書き出した WAV の判定もそちらが持つ)。
//
// 通る経路: song の device (format Lv2) → plugin_host の LV2 ホスト (lilv で instantiate) → daw_audio の
// note → plugin の atom (MIDI) ポート → 出力 → 書き出し。

function fail(msg) {
  throw new Error("lv2_instrument_export.js: " + msg);
}

const args = daw.scriptArgs;
if (!args.bundle || !args.uri) fail("--arg bundle=<.lv2 のディレクトリ> uri=<plugin の URI> が要る");

// 1 小節目の頭から 4 分音符で 4 つ (C4 E4 G4 C5)。2 小節ぶん書き出す (余韻込み)。
const notes = [60, 64, 67, 72].map(function (pitch, i) {
  return { start_beat: i * 1.0, duration_beats: 0.9, pitch: pitch, velocity: 100 };
});

const song = {
  bpm: 120.0,
  time_sig: [4, 4],
  length_beats: 8.0,
  tracks: [
    {
      id: 1,
      name: "LV2 ePiano",
      volume: 1.0,
      pan: 0.0,
      muted: false,
      solo: false,
      clips: [{ id: 1, name: "notes", start_beat: 0.0, length_beats: 4.0, content_id: 1 }],
      next_clip_id: 2,
      devices: [
        {
          plugin_id: args.uri,
          format: "Lv2",
          state: null,
          ports: { has_note_input: true, has_note_output: false, has_audio_input: false, has_audio_output: true },
        },
      ],
    },
  ],
  next_track_id: 2,
  clip_contents: { 1: { notes: notes } },
  next_content_id: 2,
};
daw.loadSongFromObject(song);

daw.setSlotPlugin(1, 0, "lv2", args.bundle, args.uri);
daw.waitForPluginLoaded(1, 0, 30000);

daw.exportWav(args.output, 60000);
