// 困った振る舞いのプラグインを挿してから、別のプラグインを読み込み、曲を保存する (判定の残りは tests/launch/odd_plugins.rs)。
const args = daw.scriptArgs;
const track = (id, plugin) => ({
  id, name: plugin, volume: 1, pan: 0, muted: false, solo: false, clips: [], next_clip_id: 1,
  devices: [{ plugin_id: plugin, format: "Clap", state: null, ports: { has_note_input: false, has_note_output: false, has_audio_input: true, has_audio_output: true } }],
});
daw.loadSongFromObject({
  bpm: 120, time_sig: [4, 4], length_beats: 4, next_track_id: 3, clip_contents: {}, next_content_id: 1,
  tracks: [track(1, "test.odd"), track(2, "test.good")],
});
daw.setSlotPlugin(1, 0, "clap", args.odd, "test.odd");
daw.waitForPluginLoaded(1, 0, 5000);
// 処理が回り始め、見本のタイマー (100 ms) が何度も来るまで。
daw.sleepMs(1500);
daw.setSlotPlugin(2, 0, "clap", args.good, "test.good");
daw.waitForPluginLoaded(2, 0, 5000);
const started = Date.now();
daw.appSaveAs(args.song);
// 保存は、全プラグインの設定が揃ってから書く。
while (!JSON.parse(daw.tabsJson())[0].path) {
  if (Date.now() - started > 8000) throw new Error("保存が終わらない");
  daw.sleepMs(50);
}
