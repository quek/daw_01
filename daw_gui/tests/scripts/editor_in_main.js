// プラグインのエディタを 別の窓 ⇄ 本体の中 と行き来させる (`daw_gui/tests/wayland/editor_in_main.rs` が絵を見る)。
// `--arg plugins=<JSON: [{format, path, id}]>`。1 行出すごとに `hold` ms 待つ
// (`main1` の後だけは、検査が操作する `operate` ms)。`--arg fm4=1` で、最初のトラックに内蔵シンセ FM4 も挿す。
const args = daw.scriptArgs;
const plugins = JSON.parse(args.plugins);
const hold = Number(args.hold || 1500);
const fm4 = { id: plugins.length + 1, plugin_id: "builtin://daw_01.fm4", format: "Builtin" };
const tracks = plugins.map((p, i) => ({
  id: i + 1, name: `T${i + 1}`, volume: 1, pan: 0, muted: false, solo: false, clips: [], next_clip_id: 1,
  devices: [{ id: i + 1, plugin_id: p.id, format: p.format }, ...(args.fm4 && i === 0 ? [fm4] : [])],
}));
daw.appLoadSongJson(JSON.stringify({ bpm: 120, time_sig: [4, 4], length_beats: 16, tracks, next_track_id: tracks.length + 1, clip_contents: {} }));
plugins.forEach((p, i) => {
  daw.setSlotPlugin(i + 1, 0, p.format.toLowerCase(), p.path, p.id);
  daw.waitForPluginLoaded(i + 1, 0, 15000);
});
function step(name, f) {
  plugins.forEach((_, i) => f(i + 1));
  daw.sleepMs(hold);
  daw.log(`STEP ${name}`);
  daw.sleepMs(name === "main1" ? Number(args.operate || hold) : hold);
}
plugins.forEach((_, i) => daw.setEditorInMain(i + 1, 0, false));
step("window", (t) => daw.openSlotGui(t, 0));
for (let round = 1; round <= Number(args.rounds || 2); round++) {
  step(`main${round}`, (t) => daw.setEditorInMain(t, 0, true));
  step(`window${round}`, (t) => daw.setEditorInMain(t, 0, false));
}
step("closed", (t) => daw.closeSlotGui(t, 0));
