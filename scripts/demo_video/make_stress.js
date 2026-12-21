// run.sh が前に STRESS_SONG (stress_song.js) と OUT (保存先) を置く。曲を読み込んで保存するだけ。
function wait(ms) { const end = Date.now() + ms; while (Date.now() < end) { daw.appTick(); daw.sleepMs(20); } }
wait(1500);
daw.appLoadSongJson(JSON.stringify(STRESS_SONG));
wait(1000);
daw.appSaveAs(OUT);
wait(4000);
