// 録画中の daw_gui に渡すスクリプト。操作は外 (vinput) から入るので、ここは出力先とプロジェクトの用意と
// テーマの切り替えだけ。run.sh が前に SNOW_DAW / STRESS_DAW (と rehearse では MUTE) を置く。
function wait(ms) { const end = Date.now() + ms; while (Date.now() < end) { daw.appTick(); daw.sleepMs(20); } }
function settingsOpen() { return JSON.parse(daw.settingsJson()).open; }
if (typeof MUTE === "undefined") daw.setAudioDevice({ id: "pipewire:daw_demo_sink", bufferFrames: 256 });
daw.appOpenProject(SNOW_DAW);
wait(7500);
daw.appOpenProject(STRESS_DAW);
wait(7500);
daw.switchTab(0);
wait(2500);
daw.log("STEP ready");
const deadline = Date.now() + 600000;
while (!settingsOpen() && Date.now() < deadline) wait(50);
wait(700);
daw.appSetSettingsCategory("theme");
wait(1000);
daw.appSetTheme("light");
daw.log("STEP themed");
while (settingsOpen() && Date.now() < deadline) wait(50);
daw.log("STEP closed");
wait(7500);
