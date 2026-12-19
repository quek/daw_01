// Video Preview を開いて閉じ、そのあと本体窓が描画を続けても落ちないかを見る。
// `daw_gui --script <this> --gui --mute` で実行 (窓が要る。headless では preview 窓を作らない)。exit 0 で pass。
// 2026-12: NVIDIA (Wayland) で窓ごとの wgpu Instance を捨てると本体が SIGSEGV した回帰の確認用。
for (let round = 1; round <= 3; round++) {
  daw.appSetPreviewWindowVisible(true);
  daw.sleepMs(1500);
  daw.log("round " + round + ": closing preview");
  daw.appSetPreviewWindowVisible(false);
  daw.sleepMs(2000);
  daw.log("round " + round + ": main survived 2s after close");
}
