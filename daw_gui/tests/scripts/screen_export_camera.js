// カメラのショットに従う画面の書き出し (`docs/plan_daw_screen_mv.md` §5、P9)。
// `daw_gui --script <this> --gui --mute --arg out=<dir>` で実行 (窓が要る)。絵の検査は tests/wayland/screen_export_camera.rs。
function check(cond, msg, extra) {
  if (!cond) throw new Error(`screen_export_camera FAILED: ${msg} — ${JSON.stringify(extra)}`);
}
const out = daw.scriptArgs.out;
const tracks = [];
const contents = {};
for (let t = 1; t <= 12; t++) {
  const clips = [];
  for (let c = 0; c < 8; c++) {
    const id = t * 100 + c;
    const notes = [];
    for (let n = 0; n < 8; n++) {
      notes.push({ start_beat: n * 0.5, duration_beats: 0.4, pitch: 48 + ((n * t + c) % 24), velocity: 100 });
    }
    contents[id] = { type: "Midi", notes };
    clips.push({ id: c + 1, start_beat: c * 8 + (t % 4), length_beats: 4, content_id: id });
  }
  tracks.push({ id: t, name: `T${t}`, volume: 1, pan: 0, muted: false, solo: false, clips, next_clip_id: 9 });
}
daw.appLoadSongJson(JSON.stringify({ bpm: 120, time_sig: [4, 4], length_beats: 64, tracks, next_track_id: 13, clip_contents: contents }));
daw.sleepMs(1500);
const camera = () => JSON.parse(daw.cameraJson());
function exportScreen(name, a, b, w, h) {
  daw.appExportVideo(`${out}/${name}.mp4`, a, b, w, h, 20, true);
  let s;
  let during = null;
  for (let i = 0; i < 1200; i++) {
    daw.sleepMs(50);
    s = JSON.parse(daw.appExportStateJson());
    if (!s.running) break;
    during = camera().view;
  }
  check(!s.running, "書き出しが終わらない", s);
  daw.log(`${name}: ${s.status}`);
  return during;
}

// 1 つ目 (0 拍、固定): インスペクタなし、Mixer あり。
daw.appSetScreenLayout(JSON.stringify({ inspector: false, masterPanel: false, mixer: true, editor: false, track: 2 }));
daw.appSetArrangeView(20, 0);
daw.sleepMs(400);
daw.appPutShot(0, "off");
// 2 つ目 (4 拍、ページ): インスペクタとマスターパネル、行を高くして下へ送る。
daw.appSetScreenLayout(JSON.stringify({ inspector: true, masterPanel: true, mixer: false, track: 9 }));
daw.sleepMs(400);
daw.appSetArrangeView(30, 3);
daw.appSetScreenLayout(JSON.stringify({ rowH: 90, trackTop: 480 }));
daw.sleepMs(400);
daw.appPutShot(4, "page");

// 手元はどちらのショットとも違う画面にしておく。
daw.appSetScreenLayout(JSON.stringify({ inspector: true, masterPanel: false, mixer: true, track: 1, rowH: 40, trackTop: 25 }));
daw.appSetArrangeView(33, 1.5);
daw.sleepMs(400);
const before = camera();
check(before.shots.length === 2, "ショットは 2 つ", before.shots);
const during = exportScreen("full", 0, 16, 1600, 900);
check(during !== null, "書き出し中を観測できた");
const after = camera();
check(JSON.stringify(after.view) === JSON.stringify(before.view), "元の見方へ戻る", { before: before.view, after: after.view });
// 途中から書き出しても、同じ時刻は同じ絵。
exportScreen("tail", 10, 16, 1600, 900);
// 解像度を変えても、同じ範囲が見える。
exportScreen("big", 0, 8, 1920, 1080);
// 手元の窓より小さく書き出しても、同じ画面が縮んで全部入る。
exportScreen("window", 0, 2, 1280, 720);
exportScreen("small", 0, 2, 384, 216);
check(JSON.stringify(camera().view) === JSON.stringify(before.view), "何回書き出しても元の見方", camera().view);
daw.appSaveAs(`${out}/song.daw`);
daw.sleepMs(1500);
