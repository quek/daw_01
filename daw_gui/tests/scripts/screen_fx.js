// マスターの映像効果を DAW の画面にかける (`docs/plan_daw_screen_mv.md` §6)。`daw_gui/tests/wayland/screen_fx.rs` が曲を作り、絵を見る。
// `--arg out=<dir> --arg export=off,master,group` = その曲を画面ごとと、映像だけで書き出す / `--arg out=<dir> --arg live=1` = 手元の画面。
const args = daw.scriptArgs;
function open(name) {
  daw.appOpenProject(`${args.out}/${name}.daw`);
  daw.sleepMs(1200);
}
// 先に全部開く: タブの帯の高さで UI の配置が変わるので、どの曲も同じタブの数で書き出す。
// 手元の表示を ON にしておいても、書き出しの絵は変わらない。
if (args.export) daw.appSetScreenFxView(true);
const names = (args.export || "").split(",").filter(Boolean);
names.forEach(open);
for (const name of names) {
  const tab = JSON.parse(daw.tabsJson()).find((t) => t.path && t.path.endsWith(`/${name}.daw`));
  daw.switchTab(tab.index);
  daw.sleepMs(300);
  for (const [kind, screen] of [["", true], ["_video", false]]) {
    daw.appExportVideo(`${args.out}/${name}${kind}.mp4`, 8, 9, 960, 540, 10, screen);
    let s;
    for (let i = 0; i < 600; i++) {
      daw.sleepMs(50);
      s = JSON.parse(daw.appExportStateJson());
      if (!s.running) break;
    }
    if (s.running) throw new Error(`書き出しが終わらない: ${JSON.stringify(s)}`);
    daw.log(`${name}${kind}: ${s.status}`);
  }
}
if (args.live) {
  open("master");
  daw.appSetScreenOverlayVisible(true);
  // 重ねる絵は再生位置が決まってから出る。
  daw.appPlay();
  daw.sleepMs(300);
  daw.appStop();
  const step = (name) => {
    daw.sleepMs(800);
    daw.log(`STEP ${name}`);
    daw.sleepMs(1000);
  };
  for (const [name, on] of [["before", false], ["on", true], ["after", false]]) {
    daw.appSetScreenFxView(on);
    step(name);
  }
  // 停止中に Mixer を閉じる。残像があれば、閉じた後も跡が残る。
  open("echo");
  daw.appSetScreenLayout(JSON.stringify({ mixer: true }));
  daw.appSetScreenFxView(true);
  step("mixer");
  daw.appSetScreenLayout(JSON.stringify({ mixer: false }));
  step("trail");
  daw.appSetScreenFxView(false);
  step("clean");
}
