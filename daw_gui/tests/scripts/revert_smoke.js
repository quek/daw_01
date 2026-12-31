// File メニューの「保存した時点に戻す」を実プロセスで検証する (判定は script の中)。
//
// 曲は内蔵 FM シンセを 1 つ載せて保存したもの。戻すとタブを開き直すので、engine の slot と plugin も
// 載せ替わる — 戻した後の書き出しが、保存した時点の音と同じことは
// harness (daw_gui/tests/launch/project_tabs_smoke.rs) が WAV で見る。
//
//   <output>             保存した時点の音
//   <output>.edit.wav    つまみ (OP2 Level) を 0 にした音
//   <output>.revert.wav  再生中に戻した後の音

function check(cond, msg, extra) {
  if (!cond) throw new Error("revert_smoke.js: " + msg + " — " + JSON.stringify(extra));
}

const FM4 = "builtin://daw_01.fm4";
const tabs = () => JSON.parse(daw.tabsJson());

function op2Level() {
  for (let waited = 0; waited < 10000; waited += 50) {
    const level = JSON.parse(daw.pluginParamsJson(1, 0)).find((p) => p.name === "OP2 Level");
    if (level) return level;
    daw.sleepMs(50);
  }
  throw new Error("revert_smoke.js: param の一覧が届かない");
}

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
      clips: [{ id: 1, name: "notes", start_beat: 0.0, length_beats: 4.0, content_id: 1 }],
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
  clip_contents: { 1: { notes: [{ start_beat: 0, duration_beats: 3, pitch: 57, velocity: 100 }] } },
  next_content_id: 2,
});
daw.setSlotPlugin(1, 0, "builtin", FM4, FM4);
daw.waitForPluginLoaded(1, 0, 30000);
op2Level();

const project = daw.scriptArgs.dir + "/proj/revert.daw";
daw.appSaveAs(project);
for (let waited = 0; tabs()[0].path === null || tabs()[0].dirty; waited += 50) {
  check(waited < 10000, "保存できていない", tabs());
  daw.sleepMs(50);
}
// 開き直す (戻すときに plugin を引く DB は、`loadSongFile` が用意する)。
daw.loadSongFile(project);
daw.waitForPluginLoaded(1, 0, 30000);
op2Level();
const saved = tabs()[0];
daw.exportWav(daw.scriptArgs.output, 60000);

daw.appSetPluginParam(1, 0, op2Level().id, 0);
daw.sleepMs(300);
daw.exportWav(daw.scriptArgs.output + ".edit.wav", 60000);
check(tabs()[0].dirty, "つまみの変更が未保存になっていない", tabs());

daw.appPlay();
daw.sleepMs(300);
daw.appRevert();
daw.waitForPluginLoaded(1, 0, 30000);
op2Level();
daw.sleepMs(300);
const after = tabs();
check(
  after.length === 1 && after[0].path === saved.path && after[0].key !== saved.key && !after[0].dirty && !after[0].playing,
  "保存した時点に戻っていない",
  after,
);
daw.exportWav(daw.scriptArgs.output + ".revert.wav", 60000);
