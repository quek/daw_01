// daw_audio を起こし直しても (オーディオデバイスの切り替え)、読み込んだままの plugin の遅れの報告が新しい engine へ届き直す。
// 届かないと、遅れの補正 (PDC) が切り替えた後だけ効かない。daw_gui --script で headless 実行。
// harness: daw_gui/tests/launch/audio_device_smoke.rs

const FM4 = "builtin://daw_01.fm4";
const ports = { has_note_input: true, has_note_output: false, has_audio_input: false, has_audio_output: true };

// device id `id` の FM4 を 1 つ持つ曲を、今のタブに載せる (報告は id で見分けるので、タブごとに違う id にする)。
function load(id) {
  daw.loadSongFromObject({
    bpm: 120.0,
    time_sig: [4, 4],
    length_beats: 8.0,
    tracks: [
      {
        id: 1,
        name: "FM4",
        volume: 1.0,
        pan: 0.0,
        muted: false,
        solo: false,
        clips: [],
        next_clip_id: 1,
        devices: [{ id: id, plugin_id: FM4, format: "Builtin", state: null, ports: ports }],
      },
    ],
    next_track_id: 2,
  });
  daw.setSlotPlugin(1, 0, "builtin", FM4, FM4);
  daw.waitForPluginLoaded(1, 0, 30000);
  daw.waitForPluginLatency(1, 0, 10000);
}

load(11);
// ファイルから開き直す: script の app は、ここで初めて plugin の一覧 (復元が plugin を引く所) を持つ。
const project = daw.scriptArgs.output + ".daw";
daw.appSaveAs(project);
for (let i = 0; JSON.parse(daw.tabsJson())[0].path !== project; i++) {
  if (i > 500) throw new Error("保存が終わらない: " + daw.tabsJson());
  daw.sleepMs(20);
}
daw.loadSongFile(project);
daw.waitForPluginLoaded(1, 0, 30000);
daw.waitForPluginLatency(1, 0, 10000);
daw.newTab();
load(22);

// 切り替えた後、両方のタブの報告が届く (host はタブの順に答える)。
function switchTo(step, config) {
  const info = daw.setAudioDevice(config);
  daw.log(`[${step}] ${JSON.stringify(info)}`);
  for (const tab of [0, 1]) {
    daw.switchTab(tab);
    try {
      daw.waitForPluginLatency(1, 0, 5000);
    } catch (e) {
      throw new Error(`${step}: タブ ${tab} の遅れの報告が届かない (${e})`);
    }
  }
}

const rate = daw.audioDeviceInfo().sampleRate;
switchTo("同じレート", { driver: "synthetic", device: "ramp", sampleRate: rate });
daw.reinitForExport(30000);
daw.exportWav(daw.scriptArgs.output, 60000);
switchTo("書き出しの後", { driver: "synthetic", device: "loopback", sampleRate: rate });
switchTo("違うレート", { driver: "synthetic", device: "ramp", sampleRate: rate === 44100 ? 48000 : 44100 });
