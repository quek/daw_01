// プラグインを常駐の host に読ませ、頼まれた走査と probe を 1 度させる (判定は tests/launch/plugin_isolation.rs)。
const args = daw.scriptArgs;
daw.loadSongFromObject({
  bpm: 120, time_sig: [4, 4], length_beats: 4, next_track_id: 2, clip_contents: {}, next_content_id: 1,
  tracks: [{
    id: 1, name: "T", volume: 1, pan: 0, muted: false, solo: false, clips: [], next_clip_id: 1,
    devices: [{ plugin_id: args.id, format: "Clap", state: null, ports: { has_note_input: false, has_note_output: false, has_audio_input: true, has_audio_output: true } }],
  }],
});
daw.setSlotPlugin(1, 0, "clap", args.plugin, args.id);
// 見本のプラグインは読み込まれるだけで、作るのには失敗する。
try { daw.waitForPluginLoaded(1, 0, 2000); } catch (e) { daw.log(`load: ${e}`); }
daw.appRescanPlugins();
daw.sleepMs(3000);
