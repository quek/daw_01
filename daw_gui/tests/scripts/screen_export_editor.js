// プラグインのエディタが映る画面の書き出し (`docs/plan_daw_screen_mv.md` §5.6)。絵の検査は
// tests/wayland/screen_export_editor.rs。`--arg out=<dir>`、`--arg plugin=<JSON: {format, path, id}>`、
// `--arg param=<4 拍で動かす param の名前>`、`--arg to=<その値>` (省くと最大)。
const { out, param, to } = daw.scriptArgs;
const plugin = JSON.parse(daw.scriptArgs.plugin);
function check(cond, msg, extra) {
  if (!cond) throw new Error(`screen_export_editor FAILED: ${msg} — ${JSON.stringify(extra)}`);
}
function load(automation) {
  const notes = [{ start_beat: 0, duration_beats: 8, pitch: 57, velocity: 100 }];
  const track = {
    id: 1, name: "T1", volume: 1, pan: 0, muted: false, solo: false, next_clip_id: 2,
    clips: [{ id: 1, start_beat: 0, length_beats: 8, content_id: 1 }],
    devices: [{ id: 1, plugin_id: plugin.id, format: plugin.format, path: plugin.path }],
    automation_lanes: automation ? [automation.lane] : [],
  };
  const clip_contents = { 1: { type: "Midi", notes } };
  if (automation) clip_contents[2] = automation.content;
  daw.appLoadSongJson(JSON.stringify({ bpm: 120, time_sig: [4, 4], length_beats: 8, tracks: [track], next_track_id: 2, clip_contents }));
  daw.setSlotPlugin(1, 0, plugin.format.toLowerCase(), plugin.path, plugin.id);
  daw.waitForPluginLoaded(1, 0, 15000);
}
load(null);
const params = JSON.parse(daw.pluginParamsJson(1, 0));
const p = params.find((q) => q.name === param);
check(p, "param が無い", params.map((q) => q.name));
daw.log(`param ${JSON.stringify(p)}`);
const [low, high] = [p.default, to === undefined ? p.max : Number(to)];
load({
  lane: {
    id: 1, target: { PluginParam: { device_id: 1, param_id: p.id } }, default_value: low, next_clip_id: 2,
    clips: [{ id: 1, start_beat: 0, length_beats: 8, content_id: 2 }],
  },
  content: { type: "Automation", points: [
    { time_beat: 0, value: low, curve: "Hold" },
    { time_beat: 4, value: high, curve: "Hold" },
  ] },
});
daw.sleepMs(500);
const state = () => JSON.parse(daw.editorsJson());
function exportScreen(name, a, b) {
  daw.appExportVideo(`${out}/${name}.mp4`, a, b, 1280, 720, 30, true);
  let s;
  for (let i = 0; i < 1600; i++) {
    daw.sleepMs(50);
    s = JSON.parse(daw.appExportStateJson());
    if (!s.running) break;
  }
  check(!s.running, "書き出しが終わらない", s);
  daw.log(`${name}: ${s.status}`);
}
// 別の窓に出したまま置いたショットにも、エディタが入る。
daw.setEditorInMain(1, 0, false);
daw.openSlotGui(1, 0);
daw.sleepMs(1500);
daw.appPutShot(0, "off");
daw.closeSlotGui(1, 0);
daw.sleepMs(500);
daw.appPutShot(6, "off");
check(state().open.length === 0, "閉じてある", state());
// 閉じたままでも、書き出しの間だけ開いて映る。
exportScreen("shots", 0, 8);
daw.sleepMs(500);
check(state().open.length === 0, "書き出しが終われば閉じる", state());
// 途中でキャンセルしても、エディタを閉じて、次の書き出しができる。
daw.appExportVideo(`${out}/cancelled.mp4`, 0, 8, 1280, 720, 30, true);
daw.sleepMs(1500);
daw.appCancelExport();
daw.sleepMs(1500);
check(!JSON.parse(daw.appExportStateJson()).running, "キャンセルで止まる");
check(state().open.length === 0, "キャンセルでも閉じる", state());
// カメラ ON の間も開いている。
daw.appToggleCamera();
daw.sleepMs(1500);
check(state().open.length === 1 && state().panels.length === 1, "カメラ ON で本体の中に出る", state());
// ON の間に閉じても、書き出しには映る。
daw.closeSlotGui(1, 0);
daw.sleepMs(500);
check(state().open.length === 0, "閉じたら、勝手に開き直さない", state());
exportScreen("tail", 3, 5);
daw.appToggleCamera();
daw.sleepMs(1000);
check(state().open.length === 0, "カメラ OFF で閉じる", state());
