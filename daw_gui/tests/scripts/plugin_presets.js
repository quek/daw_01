// プラグイン自身のプリセットを、ブラウザから入れて、替えて、元に戻す (`tests/launch/odd_plugins.rs`)。見本の設定は、読み込んだ
// プリセットの名前だけなので、保存した設定で、プラグインの中の音が分かる。
const look = () => JSON.parse(daw.browserJson());
const devices = () => JSON.parse(daw.inspectSongJson()).tracks.flatMap((t) => t.devices ?? []).filter((d) => d.plugin_id === "test.synth");
function waitFor(what, ms, done) {
  for (const started = Date.now(); !done(); daw.sleepMs(30)) {
    if (Date.now() - started > ms) throw new Error(`${what}: ${daw.browserJson()} ${daw.pluginTroubleJson()} ${JSON.stringify(devices())}`);
  }
}
const loaded = () => JSON.parse(daw.pluginTroubleJson()).plugins.every((p) => p.loaded);
// 保存すると、いまの設定を host から受け取る。
function soundIs(base64) {
  waitFor("載らない", 5000, loaded);
  daw.appSave();
  waitFor(`設定が ${base64} にならない`, 5000, () => devices().length === 1 && devices()[0].state === base64);
}
const [warm, cold] = ["d2FybQ==", "Y29sZA=="];

daw.appSaveAs(daw.scriptArgs.song);
daw.appRescanPlugins();
daw.browserEvent("toggle");
daw.browserEvent("showPresets");
waitFor("プラグインが出ない", 20000, () => look().rows.includes("test.synth"));
daw.browserEvent("clickRow", "test.synth");
daw.browserEvent("clickRow", "Factory");
const rows = look().rows;
if (rows.slice(-7).join() !== "test.synth,Factory,Broken,Cold Pad,Hush,Low Bass,Warm Pad") throw new Error(`一覧: ${rows}`);

daw.browserEvent("clickRow", "Warm Pad");
daw.browserEvent("activateOnNewTrack");
waitFor("足されない", 5000, () => devices().length === 1);
const id = devices()[0].id;
soundIs(warm);

// 同じトラックへ入れると、足さずに音を替える。
daw.browserEvent("clickRow", "Cold Pad");
daw.browserEvent("activate");
waitFor("替わらない", 5000, () => devices()[0].state !== warm);
soundIs(cold);
if (devices()[0].id !== id) throw new Error("別の device になった");

daw.appUndo();
waitFor("戻らない", 5000, () => devices()[0].state === warm);
soundIs(warm);
daw.appRedo();
waitFor("やり直せない", 5000, () => devices()[0].state === cold);
soundIs(cold);
