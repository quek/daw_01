// 響きのある曲・無い曲・範囲を、映像だけと画面ごとで書き出す。
// `daw_gui --script <this> --gui --mute --arg out=<dir>` で実行 (窓が要る)。検査は tests/wayland/export_tail.rs。
const { out } = daw.scriptArgs;
for (const [song, name, from, to] of [["dry", "dry", 0, 4], ["ring", "ring", 0, 4], ["ring", "range", 1, 3], ["fade", "fade", 0, 4]]) {
  daw.loadSongFile(`${out}/${song}.daw`);
  daw.sleepMs(1200);
  for (const [kind, screen] of [["_screen", true], ["_video", false]]) {
    daw.appExportVideo(`${out}/${name}${kind}.mp4`, from, to, 960, 540, 20, screen);
    let s;
    for (let i = 0; i < 2400; i++) {
      daw.sleepMs(50);
      s = JSON.parse(daw.appExportStateJson());
      if (!s.running) break;
    }
    if (s.running) throw new Error(`export_tail FAILED: 書き出しが終わらない — ${JSON.stringify(s)}`);
    daw.log(`${name}${kind}: ${s.status}`);
  }
}
