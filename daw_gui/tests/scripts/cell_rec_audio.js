// オーディオのセルへの録音を実プロセスで一周させる (`tests/launch/cell_rec_smoke.rs`)。デバイスは合成デバイスだけ。音は出ない。
//
// 引数: device=ramp|loopback (入力)、wav=<loopback で鳴らす WAV。2 秒>、dir=<保存先>
//   ramp      録りながら別の場所へ保存 → 小節の区切りでループ → 録ったセルが鳴る → 途中で止めた録音も、デバイスを替えた録音も
//             残る → 保存して開き直しても鳴る
//   loopback  鳴らしたクリックを録る (録れた位置は Rust 側が見る)

function check(cond, msg) {
  if (!cond) throw new Error("cell rec audio FAILED: " + msg);
}
const takes = () => JSON.parse(daw.cellTakesJson());
const song = () => JSON.parse(daw.inspectSongJson());
const cells = () => song().tracks[0].session_clips || [];

function tickUntil(cond, ms, what) {
  for (let t = 0; t < ms; t += 20) {
    daw.sleepMs(20);
    daw.appTick();
    if (cond()) return;
  }
  throw new Error("cell rec audio FAILED: " + what + " takes=" + daw.cellTakesJson() + " transport=" + JSON.stringify(daw.transportState()));
}

const saved = daw.scriptArgs.dir + "/proj/cell.daw";
function save() {
  daw.appSaveAs(saved);
  tickUntil(() => { const t = JSON.parse(daw.tabsJson()).find((t) => t.active); return t.path !== null && !t.dirty; }, 8000, "保存できない");
}

const loopback = daw.scriptArgs.device === "loopback";
const track = (id, name, clips) => ({ id: id, name: name, volume: 1.0, pan: 0.0, muted: false, solo: false, clips: clips, next_clip_id: clips.length + 1 });
const click = { source_id: 1, event_start_in_clip_beats: 0.0, event_length_beats: 4.0, source_start_frames: 0, source_end_frames: 96000, stretch_mode: "Raw",
  gain_db: 0.0, pan: 0.0, pitch_semitones: 0.0, formant_semitones: 0.0, fade_in_beats: 0.0, fade_out_beats: 0.0,
  fade_in_curve: "Linear", fade_out_curve: "Linear", reversed: false, muted: false };
const base = { bpm: 120.0, time_sig: [4, 4], length_beats: 64.0, tracks: [track(1, "Rec", [])], next_track_id: 3 };
if (loopback) {
  // 2 小節目で鳴らす。
  base.tracks.push(track(2, "Click", [{ id: 1, start_beat: 4.0, length_beats: 4.0, content_id: 1 }]));
  base.clip_contents = { "1": { events: [click] } };
  base.next_content_id = 2;
  base.audio_sources = { "1": { path: { Absolute: daw.scriptArgs.wav }, sample_rate: 48000, channels: 1, frames: 96000 } };
  base.next_audio_source_id = 2;
}

daw.sleepMs(1000);
const info = daw.setAudioDevice({ driver: "synthetic", device: daw.scriptArgs.device, sampleRate: 48000 });
check(info !== null && info.driver === "synthetic" && info.fallbackReason === null, "合成デバイス: " + JSON.stringify(info));
daw.appLoadSongJson(JSON.stringify(base));
daw.sleepMs(1000);
daw.setTrackInput(1, "stereo", 0);
// 入力を出力へ流さない (loopback で回り続けない。録ったセルの音だけが聞こえる)。
daw.setTrackMonitor(1, "off");
daw.toggleTrackArmed(1);
daw.sleepMs(300);

// 1 小節 = 2 秒。loopback は 2 小節目の頭から録る。
if (loopback) {
  daw.appPlay();
  tickUntil(() => daw.transportState().playing, 4000, "再生が始まらない");
  daw.sleepMs(500);
}
daw.pressSlot(1, 0);
check(takes().length === 1, "録音が始まらない: " + JSON.parse(daw.audioRecStateJson()).status);
tickUntil(() => takes()[0].phase === "Recording", 8000, "録り始めない");
if (!loopback) save();
daw.sleepMs(300);
daw.pressSlot(1, 0);
check(takes()[0].phase === "Finishing", "終わり待ちにならない: " + daw.cellTakesJson());
const bars = new Set();
tickUntil(() => { takes().forEach((t) => bars.add(t.bars)); return takes().length === 0; }, 8000, "ループに移らない");
check(JSON.stringify([...bars]) === "[1]", "終わりを待つ間に小節数が動く: " + JSON.stringify([...bars]));

const cell = cells()[0];
const status = JSON.parse(daw.audioRecStateJson()).status;
check(cell !== undefined && cell.clip.length_beats === 4, "セル: " + JSON.stringify(cells()) + " " + status);
const event = song().clip_contents[String(cell.clip.content_id)].events[0];
check(event.stretch_mode === "Stretch", "event: " + JSON.stringify(event));
check(JSON.stringify(song().tracks[0].launcher).includes(String(cell.clip.id)), "行を録ったセルが受け持たない");

if (!loopback) {
  // のこぎり波の振幅は 0.5 (-6 dBFS)。入力は流していないので、聞こえるのは録ったセルだけ。
  const loud = (db) => db !== null && Math.abs(db + 6.02) < 0.5;
  let db = daw.masterPeakDbfs(500);
  check(loud(db), "録ったセルが鳴らない: " + db);
  // 列 2 へ録っている途中で止めると、小節に伸ばして残る。
  daw.pressSlot(1, 1);
  tickUntil(() => takes().length === 1 && takes()[0].phase === "Recording", 8000, "2 本目が始まらない");
  daw.sleepMs(500);
  daw.appStop();
  tickUntil(() => takes().length === 0, 8000, "止めても終わらない");
  check(cells().length === 2 && cells()[1].clip.length_beats === 4, "止めたセル: " + JSON.stringify(cells()));
  // 列 3 へ録っている途中でデバイスを替える (daw_audio を起こし直す) と、ファイルに書けた所までが残る。
  daw.pressSlot(1, 2);
  tickUntil(() => takes().length === 1 && takes()[0].phase === "Recording", 8000, "3 本目が始まらない");
  daw.sleepMs(1500);
  const next = daw.setAudioDevice({ driver: "synthetic", device: "ramp", sampleRate: 44100 });
  check(next !== null && next.sampleRate === 44100, "デバイスを替えられない: " + JSON.stringify(next));
  tickUntil(() => takes().length === 0, 8000, "デバイスを替えても終わらない");
  check(cells().length === 3 && cells()[2].clip.length_beats === 4, "デバイスを替えたセル: " + JSON.stringify(cells()));
}

save();
if (!loopback) {
  daw.appOpenProject(saved);
  daw.sleepMs(1000);
  check(cells().length === 3, "開き直した曲: " + JSON.stringify(cells()));
  daw.pressSlot(1, 0);
  tickUntil(() => daw.transportState().playing, 4000, "セルを撃っても再生が始まらない");
  daw.sleepMs(500);
  const db = daw.masterPeakDbfs(500);
  check(db !== null && Math.abs(db + 6.02) < 0.5, "開き直すと鳴らない: " + db);
}
daw.log("cell rec audio OK");
