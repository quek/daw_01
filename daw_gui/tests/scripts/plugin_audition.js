// プラグイン自身のプリセットを試聴する (`tests/launch/odd_plugins.rs`)。見本は warm で 0.5、cold で 0.25、bass で
// 低い音のときだけ 0.125 を出し、hush は鳴らず、crash で落ちる。
const look = () => JSON.parse(daw.browserJson());
function waitFor(what, ms, done) {
  for (const started = Date.now(); !done(); daw.sleepMs(20)) {
    if (Date.now() - started > ms) throw new Error(`${what}: ${daw.browserJson()}`);
  }
}
const near = (a, b) => Math.abs(a - b) < 0.01;
function heard(name, peak) {
  daw.browserEvent("clickRow", name);
  waitFor(`${name} が鳴らない`, 20000, () => look().preview?.state === "playing" && near(look().preview.peak, peak));
  if (look().preview.of !== "test.synth のプリセット") throw new Error(daw.browserJson());
}

daw.appRescanPlugins();
daw.browserEvent("toggle");
daw.browserEvent("showPresets");
waitFor("プラグインが出ない", 20000, () => look().rows.includes("test.synth"));
daw.browserEvent("clickRow", "test.synth");
daw.browserEvent("clickRow", "Factory");

heard("Warm Pad", 0.5);

// 「自動」を切ると、▶ を押すまでは作りもしない。
daw.browserEvent("setAuto", false);
daw.browserEvent("clickRow", "Cold Pad");
daw.sleepMs(500);
if (look().preview.state !== "stopped" || look().preview.peak !== 0) throw new Error(daw.browserJson());
daw.browserEvent("togglePreview");
waitFor("▶ で鳴らない", 20000, () => look().preview.state === "playing" && near(look().preview.peak, 0.25));
daw.browserEvent("setAuto", true);

// 落ちたら理由を出す。その後も、まだ作っていない音が鳴る。音の出ないプリセット (5 秒鳴らし直す) の後でも、待たずに鳴る。
daw.browserEvent("clickRow", "Broken");
waitFor("落ちたことが出ない", 20000, () => look().preview?.error?.includes("落ちました"));
daw.browserEvent("clickRow", "Hush");
daw.sleepMs(500);
const started = Date.now();
heard("Low Bass", 0.125);
if (Date.now() - started > 3000) throw new Error("前の音に待たされた");

// process() から戻らないプラグインの後でも、別のプラグインの音は待たずに作る (Hush は 5 秒で、鳴らないと分かる)。
daw.browserEvent("clickRow", "test.synth");
daw.browserEvent("clickRow", "test.stuck");
daw.browserEvent("clickRow", "Factory");
daw.browserEvent("clickRow", "Warm Pad");
if (look().preview.of !== "test.stuck のプリセット") throw new Error(daw.browserJson());
daw.sleepMs(1000);
daw.browserEvent("clickRow", "test.stuck");
daw.browserEvent("clickRow", "test.synth");
daw.browserEvent("clickRow", "Hush");
waitFor("固まったプラグインに待たされた", 15000, () => look().preview.error?.includes("1 音では"));

const devices = JSON.parse(daw.inspectSongJson()).tracks.flatMap((t) => t.devices ?? []);
if (devices.some((d) => d.plugin_id === "test.synth")) throw new Error("曲に入った");
