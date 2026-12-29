// MIDI のセルへの録音を実プロセスで一周させる (`tests/launch/cell_rec_smoke.rs`)。
// 押す → 小節の頭で録り始める → 弾く → 押す → 小節の区切りでループ → 止める → 取り消す。

function check(cond, msg) {
  if (!cond) throw new Error("cell rec FAILED: " + msg);
}
const takes = () => JSON.parse(daw.cellTakesJson());
const song = () => JSON.parse(daw.inspectSongJson());
const cells = (i) => song().tracks[i].session_clips || [];

function tickUntil(cond, ms, what) {
  for (let t = 0; t < ms; t += 20) {
    daw.sleepMs(20);
    daw.appTick();
    if (cond()) return;
  }
  throw new Error("cell rec FAILED: " + what + " takes=" + daw.cellTakesJson() + " transport=" + JSON.stringify(daw.transportState()));
}

const track = (id) => ({ id: id, name: "T" + id, volume: 1.0, pan: 0.0, muted: false, solo: false, clips: [], next_clip_id: 1 });
daw.sleepMs(500);
daw.appLoadSongJson(JSON.stringify({ bpm: 240.0, time_sig: [4, 4], length_beats: 64.0, tracks: [track(1), track(2)], next_track_id: 3 }));
daw.toggleTrackArmed(1);
daw.toggleTrackArmed(2);

// 1 小節 = 1 秒。止まっているので再生も始まる。
daw.pressSlot(1, 1);
check(takes().length === 1 && takes()[0].phase === "Waiting", "始まり待ちにならない: " + daw.cellTakesJson());
check((song().scenes || []).length === 0, "録っている間に列ができた");
tickUntil(() => takes()[0].phase === "Recording", 8000, "録音が始まらない");
daw.sleepMs(200);
daw.midiNote(60, true);
daw.sleepMs(250);
daw.midiNote(60, false);
tickUntil(() => takes()[0].bars === 2, 4000, "2 小節目にならない");
daw.pressSlot(1, 1);
check(takes()[0].phase === "Finishing", "終わり待ちにならない: " + daw.cellTakesJson());
const clip = takes()[0].clip;
const bars = new Set();
tickUntil(() => { takes().forEach((t) => bars.add(t.bars)); return takes().length === 0; }, 4000, "ループに移らない");
check(JSON.stringify([...bars]) === "[2]", "終わりを待つ間に小節数が動く: " + JSON.stringify([...bars]));

const made = cells(0);
check(made.length === 1 && made[0].clip.id === clip && made[0].clip.length_beats === 8, "セル: " + JSON.stringify(made));
check(song().scenes.length === 2, "列: " + JSON.stringify(song().scenes));
const notes = song().clip_contents[made[0].clip.content_id].notes;
check(notes.length === 1 && notes[0].pitch === 60, "ノート: " + JSON.stringify(notes));
// 200 ms 後に 250 ms 弾いた (240 BPM で 0.8 拍・1 拍)。始まりの観測は tick の刻みと出力の遅れだけ前後する。
check(notes[0].start_beat > 0.3 && notes[0].start_beat < 1.6, "ノートの頭: " + notes[0].start_beat);
check(Math.abs(notes[0].duration_beats - 1.0) < 0.3, "ノートの長さ: " + notes[0].duration_beats);
check(JSON.stringify(song().tracks[0].launcher).includes(String(clip)), "行を録ったセルが受け持たない: " + JSON.stringify(song().tracks[0].launcher));

// 録っている途中で止めると、小節に伸ばして残る。始まる前に止めた録音は残らない。
daw.pressSlot(2, 0);
tickUntil(() => takes().length === 1 && takes()[0].phase === "Recording", 4000, "2 本目が始まらない");
daw.sleepMs(300);
daw.appStop();
tickUntil(() => takes().length === 0, 4000, "止めても終わらない");
check(cells(1).length === 1 && cells(1)[0].clip.length_beats === 4, "止めたセル: " + JSON.stringify(cells(1)));

daw.appUndo();
check(cells(1).length === 0 && cells(0).length === 1, "取り消しで 1 本だけ消える");
daw.appUndo();
check(cells(0).length === 0 && (song().scenes || []).length === 0, "列ごと消える: " + JSON.stringify(song().scenes));
daw.log("cell rec OK");
