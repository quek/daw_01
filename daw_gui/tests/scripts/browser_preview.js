// ブラウザの試聴を実プロセスで鳴らす (`tests/launch/browser_smoke.rs`)。出力が入力へ戻る合成デバイス (loopback) を開き、
// 戻りを聴くトラックのメーターで、試聴の音が本当に出力へ出たかを見る。
//
// 引数: dir=<tone.wav (1.5 秒) と broken.wav の入ったフォルダ>、output=<何も鳴らない曲の書き出し>

function check(cond, msg) {
  if (!cond) throw new Error("browser preview FAILED: " + msg + " " + daw.browserJson());
}
const state = () => JSON.parse(daw.browserJson());
function waitFor(cond, ms, what) {
  for (let t = 0; t < ms; t += 20) {
    if (cond(state())) return;
    daw.sleepMs(20);
  }
  check(false, what);
}
const dir = daw.scriptArgs.dir;
const [tone, broken] = [dir + "/tone.wav", dir + "/broken.wav"];

daw.sleepMs(500);
const info = daw.setAudioDevice({ driver: "synthetic", device: "loopback", sampleRate: 48000 });
check(info !== null && info.driver === "synthetic", "合成デバイス: " + JSON.stringify(info));
// 戻りは小さくして回り込みを消す (volume < 1)。
daw.appLoadSongJson(JSON.stringify({
  bpm: 120.0, time_sig: [4, 4], length_beats: 8.0, next_track_id: 2,
  tracks: [{ id: 1, name: "戻り", volume: 0.25, pan: 0.0, muted: false, solo: false, clips: [], next_clip_id: 1 }],
}));
daw.sleepMs(500);
daw.setTrackInput(1, "stereo", 0);
daw.setTrackMonitor(1, "on");

daw.browserEvent("toggle");
daw.browserEvent("addPlace", dir);
waitFor((s) => !s.scanning, 10000, "走査が終わらない");
daw.browserEvent("showPlace", dir);
check(state().rows.join() === "broken.wav,Click Loop 120bpm.wav,tone.wav", "一覧");
check(daw.trackPeak(1, 200) === 0, "試聴の前に鳴っている");

// 押すだけで鳴り、終わりまで行くと自分で止まる。
daw.browserEvent("click", tone);
waitFor((s) => s.preview.state === "playing", 5000, "鳴り始めない");
const peak = daw.trackPeak(1, 500);
daw.log("試聴のピーク: " + peak);
check(peak > 0.02, "音が出力に出ていない: " + peak);
check(state().preview.state === "playing", "途中で止まった");
waitFor((s) => s.preview.state === "stopped", 4000, "終わりが届かない");

// 続けて頭出しし直しても、前の音の終わりで止まらない。
for (const at of [1.45, 1.45, 0.0]) {
  daw.browserEvent("seek", at);
  daw.sleepMs(30);
}
daw.sleepMs(500);
check(state().preview.state === "playing", "前の音の終わりで、次の音まで止まった");
daw.browserEvent("togglePreview");
check(state().preview.state === "stopped", "止まらない");
daw.sleepMs(300);
check(daw.trackPeak(1, 200) < 1e-4, "止めたのに鳴っている");

// 読めないファイルは理由を出して止まる。
daw.browserEvent("click", broken);
waitFor((s) => s.preview.state === "stopped" && s.preview.error !== null, 5000, "読めない理由が出ない");

// 曲を再生中のループ (2 秒) は、小節の頭 (120 BPM で 2 秒ごと) を待って鳴り、曲が止まるまで繰り返す。
daw.browserEvent("click", dir + "/Click Loop 120bpm.wav");
waitFor((s) => s.preview.state === "playing", 5000, "止まっている曲では、すぐ鳴る");
waitFor((s) => s.preview.state === "stopped", 5000, "止まっている曲では、1 度で終わる");
daw.play();
daw.sleepMs(300);
daw.browserEvent("togglePreview");
daw.sleepMs(300);
check(state().preview.state === "starting", "小節の頭を待たずに鳴った");
waitFor((s) => s.preview.state === "playing", 4000, "小節の頭で鳴らない");
daw.sleepMs(3000);
check(state().preview.state === "playing", "繰り返さない");
daw.stop();
waitFor((s) => s.preview.state === "stopped", 5000, "曲を止めても終わらない");

// FM シンセの音色も、選ぶだけで 1 音鳴る。
daw.browserEvent("showPresets");
daw.browserEvent("clickRow", "FM シンセ");
daw.browserEvent("clickRow", state().rows[1]); // 種類の見出しを開く
const sound = state().rows[2];
daw.browserEvent("clickRow", sound);
waitFor((s) => s.preview.state === "playing", 5000, "音色が鳴らない: " + sound);
const soundPeak = daw.trackPeak(1, 300);
check(soundPeak > 0.005, "音色の音が出ていない: " + soundPeak);
waitFor((s) => s.preview.state === "stopped", 6000, "音色が終わらない");
daw.browserEvent("showPlace", dir);

// 試聴したまま書き出しても混ざらない。
daw.setTrackMonitor(1, "off");
daw.browserEvent("click", tone);
waitFor((s) => s.preview.state === "playing", 5000, "鳴り始めない");
daw.exportWav(daw.scriptArgs.output, 60000);
