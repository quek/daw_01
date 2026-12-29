// 画面の書き出しで、内蔵シンセ FM4 の図が音に合わせて動く (`docs/plan_daw_screen_mv.md` §5.4)。
// `daw_gui --script <this> --gui --mute --arg out=<dir>` で実行 (窓が要る)。絵の検査は tests/wayland/screen_export_camera.rs。
const { out } = daw.scriptArgs;
const FM4 = "builtin://daw_01.fm4";
const ports = { has_note_input: true, has_note_output: false, has_audio_input: false, has_audio_output: true };
const clips = [{ id: 1, start_beat: 0, length_beats: 6, content_id: 1 }];
// 0.5〜1 秒だけ鍵盤を押す。
const notes = [{ start_beat: 1, duration_beats: 1, pitch: 60, velocity: 100 }];
daw.loadSongFromObject({
  bpm: 120, time_sig: [4, 4], length_beats: 6,
  tracks: [{
    id: 1, name: "FM4", volume: 1, pan: 0, muted: false, solo: false, clips, next_clip_id: 2,
    devices: [{ plugin_id: FM4, format: "Builtin", state: null, ports }],
  }],
  next_track_id: 2, clip_contents: { 1: { notes } }, next_content_id: 2,
});
daw.setSlotPlugin(1, 0, "builtin", FM4, FM4);
daw.waitForPluginLoaded(1, 0, 30000);
daw.appSetScreenLayout(JSON.stringify({ inspector: true, masterPanel: false, mixer: false, editor: false, track: 1, pars: true }));
daw.sleepMs(400);
daw.appPutShot(0, "off");
// 手元は別の画面にしておく (録る FM4 は、ショットから決まる)。
daw.appSetScreenLayout(JSON.stringify({ inspector: false, pars: false }));
daw.appExportVideo(`${out}/fm4.mp4`, 0, 6, 1600, 1100, 30, true);
let s;
for (let i = 0; i < 1200; i++) {
  daw.sleepMs(50);
  s = JSON.parse(daw.appExportStateJson());
  if (!s.running) break;
}
if (s.running) throw new Error(`screen_export_fm4 FAILED: 書き出しが終わらない — ${JSON.stringify(s)}`);
daw.log(s.status);
