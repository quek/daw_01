---
name: debug-plugin-gui
description: |
  CLAP / VST3 / LV2 プラグインの GUI (エディタ) が期待どおり開かない・本体の後ろに出る・閉じない・
  リサイズしない・2 段メニューが開かない・真っ黒・キーや日本語入力やドロップが効かない等の症状を、
  エディタの構成 (daw_plugin_host の入れ子 compositor `editor_shell` + 私設の Xwayland。別の窓、または
  `editor_wire` で本体の中) に照らして切り分ける手順。
  「プラグイン GUI が表示されない」「エディタが裏に出る」「サブメニューが開かない」
  「✕ で閉じても状態が残る」「show が false を返す」「VST3 エディタが極小/出ない」等のとき発動。
allowed-tools: Read, Grep, Glob, Edit, Bash(cargo build *), Bash(direnv exec *), Bash(./target/debug/*)
---

# プラグイン GUI デバッグワークフロー

どの層で止まっているかを切り分ける。設計の正本は `docs/plan_wayland_native.md` (プラグインとの契約と CLAP の落とし穴は §19)、
本体の中に出す経路は `docs/plan_daw_screen_mv.md` §5.5。

## アーキテクチャ

プラグインの view は X11 の子窓。daw_plugin_host が私設の rootless Xwayland (`:N`) を立て、その中に容れ物の窓を作る。
`:N` の compositor と window manager は同じプロセスの `editor_shell` (wl-shell スレッド) で、絵を session の compositor か
daw_gui へ渡す。daw_gui は窓を作らず、開閉を `open_plugin_guis` で追跡するだけ。

```
daw_gui  open_slot_gui ── PluginCommand::OpenSlotGuiEmbedded { device, title, geometry, owner_foreign_handle, route, .. } ─▶
daw_plugin_host
  plugin-main  PluginHost::open_gui (editor_host.rs。手順は §19.1) ── 容れ物の窓 (editor_window.rs、X11 :N) ── プラグインの子窓
  wl-shell     editor_shell: xwm / input / focus / popup / dmabuf / shm / dnd / selection / ime
                 ├ 別の窓: xdg_toplevel (xdg-foreign v2 で daw_gui の本体窓の子)
                 └ 本体の中: mirror ── editor_wire (socket + fd) ─▶ daw_gui (view/device_windows.rs, view/editor_input.rs)
daw_gui  ◀─ PluginEvent::SlotGuiGeometry / SlotGuiClosed
```

- `--editor-shell nested` が通常。入れ子が落ちると daw_plugin_host ごと終わり、daw_gui が `--editor-shell none` で起こし直す
  (音は続くが、エディタは出せない)。
- **✕**: `xdg_toplevel.close` → X の `WM_DELETE_WINDOW` → `take_close_request` を plugin-main が poll → `close_slot_gui`
  (`gui_destroy` → 容れ物を破棄) → `SlotGuiClosed`。
- **リサイズ**: ホスト起点もプラグイン起点も plugin_host の中で完結する (§19.2 / §19.3)。
- エディタは `DeviceAddr` を key に `InstanceRecord.editor` が持つ (CLAUDE.md 不変条件 1)。

## まず分ける

1. **daw_gui 抜きで再現するか**: `daw_plugin_host --editor-shell nested --editor-selftest "<path>" [plugin_id] [秒]`。
   再現すれば plugin_host の側、しなければ daw_gui / IPC の側。
2. **窓をユーザーの画面に出さない**: 再現は `scripts/wl_headless.sh <command>` (私設の sway headless) の中で。撮影は `grim`。
   ただし compositor 固有の症状 (niri / GNOME / KDE) は headless では出ない。
3. **出し先を替えて比べる**: 別の窓では正常で本体の中だけ壊れるなら `editor_wire` / `mirror.rs` / daw_gui の側。
4. ログは `~/.local/share/daw_01/logs/daw_plugin_host.<日付>` と `daw_gui.<日付>` (`--script`・テストの起動は
   隣の `logs_check/`)。起動直後の `XWM started` があるか、`wl-shell exited` が無いかを先に見る。リサイズの詳細は `RUST_LOG=info,editor_resize=debug`。
5. 既存の検査は `make test-wayland`。

## 典型的な症状と切り分け

### ① ボタンを押しても何も起きない
- daw_gui: `toggle_slot_gui` → `open_slot_gui` (info。`caller` で自動 open と区別)。埋め込み GUI の無いプラグインは
  インスペクタの汎用 param パネルになる。無効トラックの device は開かない。
- plugin_host: `received command other=OpenSlotGuiEmbedded` が無ければ IPC。あって続きが無ければ次のどれか。
  - `editor shell is disabled; not opening the editor`: 入れ子が使えない。起動時のログで理由を見る (Xwayland が無い /
    session の compositor に繋げない / 落ちて起こし直された)。Xwayland の場所は `DAW01_XWAYLAND`。
  - `plugin does not support an embedded gui`: プラグインが X11 の埋め込みを持たない。
  - `plugin gui opened` まで出ているなら開けている。② / ③ / ⑨ へ。

### ② エディタが本体の後ろに出る / 本体に従属しない
- 従属は xdg-foreign v2 の親付け。`親の compositor が xdg-foreign を出さない` は compositor の制約 (WSLg など)。
- `opening plugin editor without an owner window` は、daw_gui が本体の handle を渡せていない。
- 開いたときの focus と、閉じた後の focus は compositor に任せている (§7.4)。窓のルール (niri の `open-floating` など) も疑う。

### ③ エディタが極小 / 見えない
- `attached` の前に 0x0 や仮の大きさを返す VST3 がある (Analog Lab)。`open_gui` は 0 なら 800x600 で作り、attach の後に
  取り直す。`plugin gui initial size` と `plugin gui opened` の大きさを比べる。

### ④ 2 段メニュー / サブメニューが開かない・すぐ閉じる (JUCE)
- JUCE は X の FocusIn / FocusOut で自分が前面かを決め、前面でないと判断するとメニューを閉じる。**X の focus が途中で外れて
  いないか**を `editor_shell/src/focus.rs` で追う。
- メニューは override-redirect の窓 → `xdg_popup` (`popup.rs`)。親子の木が崩れる、または親を先に壊すと、位置がずれるか接続が切れる (§6.4)。

### ⑤ `gui.show returned false`
- 警告に留めて壊さないのが正しい (§19.5)。本当に出ないなら、呼び出しの順序 (§19.1)、初回に `set_size` を呼んでいないか、
  `set_parent` と `show` の間の pump を確かめる。

### ⑥ ✕ で閉じても状態が残る / 次のクリックが効かない
- `close request picked up by the plugin-main poll` が出るか。出なければ wl-shell → X の `WM_DELETE_WINDOW` の間。
  出るのに残るなら `SlotGuiClosed` → daw_gui の `on_gui_closed` (`open_plugin_guis` から外す) の間。
- plugin_host が落ちた後に残るなら、respawn 時に `open_plugin_guis` を消す経路を見る。

### ⑦ プラグイン削除でエディタが閉じない
- daw_gui は `cleanup_slot_gui` (`CloseSlotGui`) → `RemoveSlotPlugin` の順に送り、plugin_host の `teardown_device` も窓を壊して
  `SlotGuiClosed` を返す (二重でも害は無い)。key の貼り替えで直そうとしない (不変条件 1)。

### ⑧ リサイズが反映されない / 一部しか見えない
- `canResize / can_resize probed` (target `editor_resize`、`phase` = pre-attach / post-attach) に申告の生の値が出る。CLAP の
  `can_resize()==false` は固定サイズ。VST3 は false でも枠を出して `checkSizeConstraint` に丸めさせる (§19.2)。
- プラグイン起点なら `plugin_requested_resize` が同じコールスタックで通知まで済ませているか (§19.3)。

### ⑨ 真っ黒 / 絵が止まる (GL・GPU)
- 絵は dmabuf の素通し (`dmabuf.rs`)。`親の compositor が dmabuf を受け付けなかった` は modifier / GPU の不一致、
  `親に dmabuf (v4) が無い: ソフト描画のまま` は compositor の制約。
- 途中で止まるなら frame callback が返っていない。Xwayland は callback が来るまで次の絵を出さない (`mirror.rs` / `parent.rs`)。
- 本体の中だけ黒いなら `本体の中のエディタの口に繋いだ / 繋げない` と、daw_gui 側の import を見る。

### ⑩ キー・日本語入力・ドロップ
- **ショートカット**: 登録済みの chord はホストが passive key grab で先に取る (`editor_keys.rs`)。プラグインに渡したいときは
  そのデバイスの「全キーをプラグインへ」。文字キーが届かないなら X の focus (④) を疑う。
- **日本語入力**: 効くのは XIM を使うプラグインだけ (fcitx5 を `:N` へ橋渡しする。`ime.rs`)。JUCE / VSTGUI は XIM を使わない。
- **ドロップ**: `XdndAware` はプラグインの子窓に付くので、容れ物が中継する (`editor_dnd.rs`)。本体の中に出した
  エディタへは、daw_gui (`view/editor_input.rs` / `runner/os_file_drag.rs`) が `ToShell::Files*` を送り、`editor_shell` の
  `dnd.rs` (`panel_files_*`) が XDND にする。

### ⑪ プラグインが panic / 不正終了 / ハング
- main-thread 系の CLAP / VST3 呼び出しが **plugin-main で直列化**されているか (tokio に混ぜない)。`process()` だけは
  process_server の worker で走る。GUI の操作中に `process()` が重なって落ちるプラグインもある (再生を止めて比べる)。
- `clap_host_thread_check` は audio-thread の関数を呼んでいる間だけ audio thread、それ以外は main thread と答えるので、
  plugin-main 以外の非 audio スレッドからの呼び出しは検出できない。
- Xwayland が落ちると、プラグインの Xlib の IO error でプロセスが終わることがある (プラグインの crash に見える)。

## ログを足すとき
- 送信は daw_gui の `sending to plugin_host msg=...` (debug: `RUST_LOG=info,daw_gui=debug`)、受信は plugin_host の
  `received command other=...` (info)。`PluginEvent` は汎用にはログしないので、要るなら `daw_gui/src/handler/ipc.rs` の分岐に足す。
- プラグイン本体の stderr も見る (VCV Rack の `guiSetParent()` など)。
- 子プロセスの挙動を変えたら `make build` で 3 つの実行ファイルを揃える。

## 参考ファイル
- `daw_plugin_host/src/editor_host.rs` (開閉の手順) / `editor_window.rs` (容れ物の窓) / `shell_link.rs` (wl-shell との橋渡し) /
  `editor_keys.rs` / `editor_dnd.rs`
- `daw_plugin_host/src/clap_plugin.rs` / `vst3_plugin.rs` / `lv2/` (形式ごとの gui_*)、`clap_host.rs` (`clap_host_gui`)
- `editor_shell/src/`、`editor_wire/src/`
- `daw_gui/src/handler/devices.rs` (open / geometry / closed)
- CLAP の仕様: `clap/ext/gui.h` の先頭コメント
