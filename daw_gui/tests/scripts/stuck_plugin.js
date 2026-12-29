// プラグインの呼び出しが戻らなくなってから、保存する (`save`) か、「再読込」で起こし直す (`reload`)。判定の残りは
// tests/launch/odd_plugins.rs。
const args = daw.scriptArgs;
// script の起動がプラグインの一覧を持つのは、曲を開いた後。起こし直した host に戻すのに要る。
daw.appSaveAs(args.empty);
daw.loadSongFile(args.empty);
const track = (id, plugin) => ({
  id, name: plugin, volume: 1, pan: 0, muted: false, solo: false, clips: [], next_clip_id: 1,
  devices: [{ plugin_id: plugin, format: "Clap", state: null, ports: { has_note_input: false, has_note_output: false, has_audio_input: true, has_audio_output: true } }],
});
// `reload` では、固まる物を先に載せる (起こし直した host が番号を付け直すと、ほかの物が同じ番号になる)。
const order = args.act === "reload" ? ["odd", "good"] : ["good", "odd"];
daw.loadSongFromObject({
  bpm: 120, time_sig: [4, 4], length_beats: 64, next_track_id: 3, clip_contents: {}, next_content_id: 1,
  tracks: order.map((name, i) => track(i + 1, `test.${name}`)),
});
order.forEach((name, i) => {
  daw.setSlotPlugin(i + 1, 0, "clap", args[name], `test.${name}`);
  daw.waitForPluginLoaded(i + 1, 0, 5000);
});

const look = () => JSON.parse(daw.pluginTroubleJson());
const rows = () => {
  const { plugins } = look();
  return { good: plugins[order.indexOf("good")], odd: plugins[order.indexOf("odd")] };
};
const waitFor = (what, ms, done) => {
  const started = Date.now();
  while (!done()) {
    if (Date.now() - started > ms) throw new Error(`${what}: ${daw.pluginTroubleJson()}`);
    daw.appTick();
    daw.sleepMs(50);
  }
};
if (args.act === "save") {
  // 読み込んだ直後の設定を受け取ってから。
  daw.sleepMs(500);
  daw.appSaveAs(args.song);
}
waitFor("知らせが出ない", 15000, () => look().status.includes("test.odd が応答していません"));
const { good, odd } = rows();
if (good.trouble !== null || !odd.trouble) throw new Error(`固まった物だけの行に出す: ${daw.pluginTroubleJson()}`);

if (args.act === "save") {
  waitFor("保存が終わらない", 25000, () => JSON.parse(daw.tabsJson())[0].path === args.song);
  if (!look().status.includes("最後に受け取った設定で保存しました: test.odd")) throw new Error(look().status);
} else {
  daw.appReloadDevice(1, 0);
  waitFor("ほかのプラグインが戻らない", 10000, () => rows().good.loaded);
  daw.play();
  daw.sleepMs(1500);
  daw.appTick();
  const { good, odd } = rows();
  if (good.trouble !== null || odd.loaded || !odd.trouble) throw new Error(`固まった物は読まない: ${daw.pluginTroubleJson()}`);
}
