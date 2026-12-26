// カメラ ON の画面 (`docs/plan_daw_screen_mv.md` §5.3): ショットに従う / 手で動かすと外れる / シークと再生で戻る /
// OFF で元の画面へ戻る。`daw_gui --script <this> --gui --mute` で実行 (窓が要る)。
function check(cond, msg, extra) {
  if (!cond) throw new Error(`camera_live FAILED: ${msg} — ${JSON.stringify(extra)}`);
}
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
const layout = (l) => daw.appSetScreenLayout(JSON.stringify(l));
/// 条件が成り立つまで待つ (描画のフレームに依る)。
function until(cond, msg) {
  let c;
  for (let i = 0; i < 100; i++) {
    c = camera();
    if (cond(c)) return c;
    daw.sleepMs(50);
  }
  check(false, msg, { mode: c.mode, applied: c.applied, view: c.view });
}
/// 状態がこのまま変わらないこと (勝手に外れる / 揺れるのを捕まえる)。
function steady(msg) {
  const a = JSON.stringify([camera().mode, camera().view]);
  for (let i = 0; i < 10; i++) {
    daw.sleepMs(50);
    const b = JSON.stringify([camera().mode, camera().view]);
    check(a === b, msg, { a, b });
  }
}

// A (0 拍): Mixer あり。B (8 拍): インスペクタとエディタ、ページ追従。
layout({ inspector: false, masterPanel: false, mixer: true, editor: false, track: 2 });
daw.appSetArrangeView(20, 0);
daw.sleepMs(400);
daw.appPutShot(0, "off");
layout({ inspector: true, masterPanel: true, mixer: false, editor: true, track: 9, rowH: 60, trackTop: 200 });
daw.setTimeSelection(8, 16, "[9]");
daw.appSetArrangeView(30, 7);
daw.sleepMs(400);
daw.appPutShot(8, "page");
const [a, b] = camera().shots.map((s) => s.id);
const lookB = camera().view;

// 手元の画面。
layout({ inspector: true, masterPanel: false, mixer: true, editor: false, track: 1, rowH: 40, trackTop: 25 });
daw.appSetArrangeView(33, 1.5);
daw.appSeek(1);
daw.sleepMs(400);
const mine = camera().view;

daw.appToggleCamera();
let c = until((c) => c.applied === a, "ON で 1 拍のショットが当たる");
check(!c.view.inspector && c.view.panels.mixer_open && c.view.tracks[0] === 2, "A の画面", c.view);
steady("A のまま落ち着く");
daw.appSeek(9);
c = until((c) => c.applied === b, "シークで B に替わる");
check(c.view.inspector && c.view.masterPanel && c.view.tracks[0] === 9, "B の画面", c.view);
check(Math.abs(c.view.zoom - lookB.zoom) < 0.5 && Math.abs(c.view.rowH - lookB.rowH) < 1, "B の寸法", { got: c.view, want: lookB });
check(Math.abs(c.view.trackTop - lookB.trackTop) < 2, "B の縦の位置", { got: c.view, want: lookB });
steady("B のまま落ち着く");

// 手で動かすと外れ、動かした画面のまま待つ。
layout({ mixer: true });
c = until((c) => c.mode === "Detached", "手で動かすと外れる");
steady("外れている間は動かさない");
check(camera().view.panels.mixer_open, "動かした画面のまま", camera().view);
daw.appSeek(2);
until((c) => c.mode === "Following" && c.applied === a, "シークで戻る");

// ショットの選択を消す Undo ではカメラは外れない。置き直しでも画面は動かない。
daw.appPutShot(2);
c = until((c) => c.applied !== null && c.applied !== a, "置いたショットが当たっている");
steady("置いても画面は動かない");
daw.appUndo();
until((c) => c.applied === a && c.mode === "Following", "Undo で A に戻る");

// 再生して 8 拍をまたぐ。
daw.appSeek(6.5);
daw.appPlay();
c = until((c) => c.applied === b, "再生で B に切り替わる");
check(c.mode === "Following", "再生中も外れない", c.mode);
daw.sleepMs(1500);
check(camera().mode === "Following", "ページ送りで外れない", camera().mode);
daw.appStop();
daw.sleepMs(300);

daw.appToggleCamera();
c = camera();
check(c.mode === "Off" && JSON.stringify(c.view) === JSON.stringify(mine), "OFF で元の画面", { got: c.view, want: mine });
steady("OFF の後も元の画面");
