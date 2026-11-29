// Launchpad Pro MK3 でセッションを操作する (`docs/plan_midi_devices_launchpad.md`)。
// harness: daw_gui/tests/launchpad_session_smoke.rs (`daw_gui --script` で headless 実行、exit code 0 で pass)。
//
// 窓の無い起動は実機の MIDI 機器を開かないので、`midiAttachVirtualController` でつないだことにして、
// Launchpad の DAW ポートから届くのと同じバイト列を `midiControllerInput` で入れる。LED は送る代わりに
// `midiJson().launchpads[0].leds` に残る。
//
// 曲: トラック 10 本 (id 1..10)、シーン 10 本 (id 1..10)。
//   - トラック 2 / シーン 1: セル A (clip 1)
//   - トラック 1 / シーン 2: セル B (clip 2)
//   - トラック 10 / シーン 10: セル C (clip 3、ノートが格子からずれている)

function fail(msg) {
  throw new Error("launchpad_session: " + msg);
}
// キーの並びに依らずに比べる (`midiJson` の object はキーが辞書順で出る)。
function canon(v) {
  if (Array.isArray(v)) return v.map(canon);
  if (v && typeof v === "object") {
    const o = {};
    for (const k of Object.keys(v).sort()) o[k] = canon(v[k]);
    return o;
  }
  return v;
}
function expectEq(actual, expected, label) {
  if (JSON.stringify(canon(actual)) !== JSON.stringify(canon(expected))) {
    fail(label + ": expected " + JSON.stringify(expected) + " got " + JSON.stringify(actual));
  }
}

const LP = "MIDIIN3 (LPProMK3 MIDI)";
// パッドの番号 (上からの行, 左からの列) — 下の行から 11-18 … 81-88。
function pad(row, col) {
  return (8 - row) * 10 + col + 1;
}
function press(note) {
  daw.midiControllerInput(LP, [0x90, note, 100]);
  daw.midiControllerInput(LP, [0x90, note, 0]);
}
function button(cc, down) {
  daw.midiControllerInput(LP, [0xb0, cc, down ? 127 : 0]);
}
function tap(cc) {
  button(cc, true);
  button(cc, false);
}
const CC = { PLAY: 20, QUANTISE: 40, CLEAR: 60, DOWN: 70, UP: 80, SHIFT: 90, LEFT: 91, RIGHT: 92, SESSION: 93 };

function lp() {
  const m = JSON.parse(daw.midiJson());
  if (m.launchpads.length !== 1) fail("Launchpad が 1 台ではない: " + JSON.stringify(m));
  return m.launchpads[0];
}
function led(n) {
  return lp().leds[String(n)] || "off";
}
function song() {
  return JSON.parse(daw.inspectSongJson());
}
function track(id) {
  return song().tracks.find((t) => t.id === id);
}
// トラックの主導権 (`RowPlayback`)。既定 (アレンジ) は保存に出ないので "Arranger" と読む。
function playback(id) {
  const l = track(id).launcher;
  return l === undefined ? "Arranger" : l;
}

function midiCell(id, sceneId) {
  return { scene_id: sceneId, clip: { id: id, name: "c" + id, start_beat: 0.0, length_beats: 4.0, content_id: id } };
}
function note(id, start) {
  return { id: id, start_beat: start, duration_beats: 0.5, pitch: 60, velocity: 100 };
}
const tracks = [];
for (let i = 1; i <= 10; i++) {
  const cells = i === 2 ? [midiCell(1, 1)] : i === 1 ? [midiCell(2, 2)] : i === 10 ? [midiCell(3, 10)] : [];
  tracks.push({ id: i, name: "T" + i, volume: 1.0, pan: 0.0, muted: false, solo: false, clips: [], session_clips: cells, next_clip_id: 4 });
}
const scenes = [];
for (let i = 1; i <= 10; i++) scenes.push({ id: i });
daw.appLoadSongJson(
  JSON.stringify({
    bpm: 120.0,
    time_sig: [4, 4],
    length_beats: 32.0,
    tracks: tracks,
    next_track_id: 11,
    scenes: scenes,
    next_scene_id: 11,
    clip_contents: {
      "1": { notes: [note(1, 0.0)], next_note_id: 2 },
      "2": { notes: [note(1, 0.0)], next_note_id: 2 },
      "3": { notes: [note(1, 0.1), note(2, 1.6)], next_note_id: 3 },
    },
    next_content_id: 4,
  }),
);

// ---- つなぐと全 LED が届く ------------------------------------------------------
daw.midiAttachVirtualController(LP);
expectEq(lp().ring, { track: 0, scene: 0 }, "最初の受け持ちは左上");
if (!led(pad(0, 1)).startsWith("rgb ")) fail("セル A (トラック 2 / シーン 1) が色で点いていない: " + led(pad(0, 1)));
if (!led(pad(1, 0)).startsWith("rgb ")) fail("セル B (トラック 1 / シーン 2) が色で点いていない");
expectEq(led(pad(0, 0)), "off", "空のセルは消えている");
for (let row = 0; row < 8; row++) {
  if (!led((8 - row) * 10 + 9).startsWith("rgb ")) fail("シーンのボタン " + row + " が点いていない");
}
expectEq([led(CC.UP), led(CC.LEFT)], ["off", "off"], "左上では上 / 左へ動けない");
if (led(CC.DOWN) === "off" || led(CC.RIGHT) === "off") fail("下 / 右へ動ける矢印が点いていない");

// ---- パッドでセルを撃つ / 空のパッドで行を止める ---------------------------------------
press(pad(0, 1));
expectEq(playback(2), { Launcher: { clip_id: 1 } }, "セル A を撃った");
expectEq(led(pad(0, 1)), "pulse 21", "鳴っているセルは緑の脈動");
press(pad(1, 0));
expectEq(playback(1), { Launcher: { clip_id: 2 } }, "セル B を撃った");
press(pad(0, 0));
expectEq(playback(1), "LauncherStopped", "トラック 1 の空のパッドでトラック 1 が止まる");

// ---- 矢印で受け持ちを動かす (8 つ分が埋まる位置で止まる) -------------------------------
tap(CC.RIGHT);
tap(CC.RIGHT);
tap(CC.RIGHT);
expectEq(lp().ring.track, 2, "トラック 10 本なら右へは 2 まで");
tap(CC.DOWN);
tap(CC.DOWN);
expectEq(lp().ring, { track: 2, scene: 2 }, "下へも 2 まで");
expectEq(led(CC.RIGHT), "off", "右端では右の矢印が消える");
if (!led(pad(7, 7)).startsWith("rgb ")) fail("右下のパッド = セル C が点いていない");

// ---- Quantise + パッド: セル C のノートを 1/16 へ ----------------------------------
button(CC.QUANTISE, true);
press(pad(7, 7));
button(CC.QUANTISE, false);
const starts = song().clip_contents["3"].notes.map((n) => n.start_beat);
expectEq(starts, [0.0, 1.5], "セル C のノートが 16 分の格子に寄る");

// ---- Clear + パッド: セル C を消す ------------------------------------------------
button(CC.CLEAR, true);
press(pad(7, 7));
button(CC.CLEAR, false);
// 空の `session_clips` は保存に出ない。
expectEq((track(10).session_clips || []).length, 0, "セル C が消える");
expectEq(led(pad(7, 7)), "off", "消したセルのパッドは消える");

// ---- Session 長押しで俯瞰: 1 パッド = 8×8 の塊。押すとそこへ移る -----------------------
button(CC.SESSION, true);
expectEq(led(pad(0, 0)), "rgb 80 48 20", "いまの塊は薄い茶");
if (led(pad(0, 1)) === "off") fail("トラック 9-10 の塊 (右隣) が点いていない");
expectEq(led(pad(0, 2)), "off", "トラックの無い塊は消えている");
press(pad(0, 0));
button(CC.SESSION, false);
expectEq(lp().ring, { track: 0, scene: 0 }, "俯瞰で押した塊へ移る");

// ---- Play (Space と同じ `PlayToggle`) ----------------------------------------------
// 止める側は見ない: トグルの向きは GUI の poller が engine から写す再生状態で決まり、窓の無い起動には poller が無い。
tap(CC.PLAY);
daw.sleepMs(300);
if (!daw.transportState().playing) fail("Play で再生が始まらない");
daw.appStop();

// ---- 下段のモード: Mute を選ぶと上段がミュートの切り替えになる -----------------------------
const TC = { RECORD_ARM: 1, MUTE: 2, SOLO: 3, VOLUME: 4, PAN: 5, STOP_CLIP: 8 };
const TRACK_SELECT = 101;
tap(TC.MUTE);
expectEq(lp().mode, "Mute", "Mute を短く押すとミュートのモード");
expectEq(led(TC.MUTE), "rgb 127 127 127", "選んでいるモードのボタンは白");
expectEq(led(TRACK_SELECT), "rgb 127 90 0", "ミュートしていないトラックは点いている");
tap(TRACK_SELECT);
expectEq(track(1).muted, true, "上段の 1 つ目でトラック 1 がミュートされる");
expectEq(led(TRACK_SELECT), "rgb 20 14 0", "ミュートしたトラックは暗くなる");
tap(TRACK_SELECT);
expectEq(track(1).muted, false, "もう一度でミュートが外れる");
tap(TC.MUTE);
expectEq(lp().mode, "Select", "同じモードをもう一度押すとトラック選択へ戻る");

// ---- Volume / Pan: 8×8 がフェーダーになり、動かすと音量 / パンが変わる --------------------------
tap(TC.VOLUME);
expectEq(lp().wantLayout, "Fader(0)", "Volume で音量のフェーダーの画面を頼む");
// 0 dB は上の方だが一番上ではない (画面のフェーダーと同じく +6 dB まで上がる)。
const unity = lp().faders[0][0];
if (!(unity > 64 && unity < 127)) fail("トラック 1 (0 dB) の音量フェーダーの位置がおかしい: " + unity);
// フェーダーを下までなぞる (CC が何通も続けて届く)。
for (const v of [100, 80, 60, 40, 20, 0]) daw.midiControllerInput(LP, [0xb4, 0x20, v]);
expectEq(track(1).volume, 0.0, "フェーダーを下まで下げると無音");
expectEq(lp().faders[0][0], 0, "動かした位置が本体へ返る");
// 1 回なぞった分は 1 回の Undo で戻る (CC 1 通ごとに Undo が積まれると、最後の 1 通しか戻らない)。
button(CC.SHIFT, true);
tap(TC.RECORD_ARM);
button(CC.SHIFT, false);
expectEq(track(1).volume, 1.0, "1 回なぞった音量が 1 回の Undo で戻る");
daw.midiControllerInput(LP, [0xb4, 0x20, 0]);
tap(TC.PAN);
expectEq(lp().wantLayout, "Fader(1)", "Pan でパンのフェーダーの画面を頼む");
daw.midiControllerInput(LP, [0xb4, 0x28, 127]);
expectEq(track(1).pan, 1.0, "パンを右いっぱいへ");
// 本体の Session を押して戻ったら、フェーダーのモードを降りる。
daw.midiControllerInput(LP, [0xf0, 0x00, 0x20, 0x29, 0x02, 0x0e, 0x00, 0x00, 0x00, 0x00, 0xf7]);
expectEq(lp().mode, "Select", "本体が Session に戻ったらフェーダーのモードを降りる");
expectEq(lp().wantLayout, "Session", "こちらが頼む画面も Session");

// ---- Shift + Record Arm = Undo ----------------------------------------------------
button(CC.SHIFT, true);
tap(TC.RECORD_ARM);
button(CC.SHIFT, false);
expectEq(track(1).pan, 0.0, "Shift + Record Arm でパンの変更が戻る");
expectEq(lp().mode, "Select", "Shift と一緒のときはモードを替えない");

// ---- 設定の ON / OFF は app_config に OFF だけ残る --------------------------------
daw.midiSetInputEnabled("ESI MIDIMATE eX", false);
expectEq(JSON.parse(daw.settingsJson()).saved.midi_inputs_off, ["ESI MIDIMATE eX"], "OFF にした入力が保存される");
daw.midiSetInputEnabled("ESI MIDIMATE eX", true);
expectEq(JSON.parse(daw.settingsJson()).saved.midi_inputs_off, undefined, "ON に戻すと保存から消える");

daw.log("launchpad_session: ok");
