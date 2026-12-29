# plan: Linux を Wayland ネイティブにする (daw_gui の Wayland 化と、daw_plugin_host の入れ子 compositor によるエディタの受け入れ)

状態: 設計 (未着手。6 観点のレビューを反映済み §18)。§16 の決定はすべて確定 (2026-12-13。9 は 8 で不要)。確度の印:
**[verified]** = 一次情報 (ソース / spec / 実機の観測) で確かめた、**[likely]** = 一次情報から強く推せる、
**[inferred]** = 推論で、該当 phase の検証で確かめる。

## 0. 要約

- daw_gui を winit `=0.31.0-beta.5` に上げ、Wayland session では Wayland ネイティブの窓で動かす。
- プラグインのエディタは当面 X11 でしか描けない (§1.3)。そこで **daw_plugin_host の中に小さな入れ子の compositor
  (新 crate `editor_shell`、smithay が土台) を置き、私設の rootless Xwayland を立てて、その X11 窓の buffer を
  session の compositor (niri / mutter / KWin) へ素通しで出す**。X の toplevel 1 枚ごとに、session 側に xdg_toplevel を 1 枚作り、
  xdg-foreign で daw_gui の本体窓を親にする。
- こうすると契約「エディタは daw_plugin_host が作る top-level、owner は daw_gui の本体窓」が保たれ、
  **D&D はどの方向も xwayland-satellite を通らず、本物の compositor を経由する**。これが今回の不具合の根本解決になる。
- **Wayland 専用にする** (§16 の決定 8)。X11 の経路は、Wayland の経路がそろって既定を切り替える
  段階 (P8) で消す。それまでは今の X11 の経路で日常の作業ができる状態を保つ。
- 将来の Wayland ネイティブのプラグイン GUI (VST3 3.8 の Wayland、CLAP の Wayland draft) も、同じ仕組みで受ける (P9)。
- 規模は全体で約 1.2 万行 (P9 とテスト基盤を含む)。段階 P0〜P9 に分け、どの段階でも既定の動作は壊さない。
  最も危ない部品 (入れ子 compositor と popup、先例の無い D&D の bridge) を P1 / P2 で先に確かめる。

## 1. 背景と根本原因

### 1.1 症状

niri 上で、Wayland のアプリ (ファイラ) から daw_gui へファイルを D&D しても何も起きない。

### 1.2 原因

- daw_gui は X11 に固定している (`daw_gui/src/view/runner.rs:96-104` の `with_x11()`)。プラグインのエディタは
  X11 の窓にしか埋め込めず、エディタ窓を本体窓に `WM_TRANSIENT_FOR` で従属させるには、本体も同じ X server の窓である
  必要があるため。
- niri は X11 の窓の管理役 (XWM) を持たず、xwayland-satellite に任せる。satellite は 0.8.3 (nixpkgs の版) から main
  (d3b6293, 2026-12-12) まで、Wayland↔X11 の D&D をどちら向きにも中継しない。Wayland 側の data device の drag の callback は空で、
  XDND のコードが無い [verified: satellite `src/server/clientside.rs:440-486`、インストール済みの binary に `xdnd` の文字列 0 件、
  issue #133 open]。Wayland→X11 だけを実装した PR #534 は未 merge・未レビュー。
- GNOME (Mutter) と KDE (KWin) は compositor 自身が D&D を中継するので、この不具合は niri + satellite 固有。

### 1.3 X11 をやめるだけでは直らない理由

- winit 0.30.13 の Wayland backend には D&D が無い (`DroppedFile` / `HoveredFile` を出さない)
  [verified: winit-0.30.13 `src/platform_impl/linux/` を grep]。Wayland の D&D は PR #4571 (2026-07-16 merge) で 0.31.0-beta.3 から
  入った。0.30 への backport は maintainer が断った (#4810) [verified]。
- プラグインの GUI は X11 から出られない。CLAP の正式な仕様は Wayland について "embed is currently not supported, use floating
  windows" [verified: `clap/ext/gui.h`]。CLAP 作者の実験的な draft (`free-audio/clap-wayland-experiment`, 2026-10) があるだけ。
  VST3 SDK 3.8 (2025-10) の Wayland は preview で、ホストが入れ子の compositor になる前提。出荷済みの第三者プラグインでの採用は
  見つからない。JUCE の Wayland preview branch もプラグインの窓は X11 のまま [verified]。
- 本体だけ Wayland にしてエディタを親なしの X11 窓にする形 (Zrythm v2 / Carla / JUCE AudioPluginHost) は、エディタが本体に
  従属しなくなり (niri では新しい列として並ぶ)、daw_gui → エディタの素材ドラッグ (r.md #141) が Wayland→X11 になって satellite で
  途切れる。明確な後退なので採らない (§4)。
- CLAP の draft にも "a host which is an X11 client, even under XWayland, cannot use the Wayland window API" とある。将来 Wayland
  ネイティブのプラグイン GUI を受けるにも、本体の Wayland 化が前提になる。

### 1.4 ついでに見つかった既存のバグ

- **drop 位置**: winit 0.30 の X11 処理は `XdndPosition` の座標を捨て (`x11/event_processor.rs:473-492`)、
  `query_cursor_pos_in_window` は常に `None` (`ui/crates/platform/src/winit_backend.rs:549-552`)。カーソルが窓を出ると `PointerLeft` で
  `cur_pos = None` になり (`ui/crates/ui/src/input.rs:129-131`)、drop 位置は `(0,0)` に落ちる (`input.rs:250-253`)。アレンジは
  `take_file_drop_in_rect(canvas)` で捨てる [verified: コード。実測はまだ]。r.md #66 と同じ穴。P3 で直す。
- **HostNotify が plugin-main を起こさない**: 別スレッドから積んだ `HostNotify` (request_resize など) の後に `loop_wake` を叩いていない
  (`daw_plugin_host/src/main.rs:733-795`) [verified]。P0 で直す。
- **crash 後に `open_plugin_guis` が残る**: daw_plugin_host を respawn しても daw_gui の帳簿が消えず、GUI ボタンを 2 回押さないと
  開かない [verified]。P0 で直す。
- **plugin の倍率の comment の誤り**: `editor_window.rs:98-102` は set_scale に 1.0 を渡し、「JUCE 等は Xft.dpi を自分で読む」と
  書いているが、JUCE はプラグイン (standalone でないもの) の display scale を常に 1.0 にし、Xft.dpi も読まない
  [verified: JUCE 8.0.4 `juce_XWindowSystem_linux.cpp:2652-2653, 1130-1141`]。今の niri + satellite (scale 2) では、JUCE のエディタは
  くっきりしているが半分の大きさで出ている。§6.5 と決定 3 の前提。

## 2. 目標と非目標

**目標**
1. Wayland session (niri / GNOME / KDE) で daw_gui を Wayland ネイティブで動かす。
2. エディタは本体窓の従属窓として出る (浮く・本体の上・本体と同じ出力)。
3. D&D が全方向で通る: 外部アプリ ↔ daw_gui、daw_gui ↔ エディタ、外部アプリ ↔ エディタ、エディタ ↔ エディタ。
4. 契約 (§5) のすべてを Wayland でも満たす: リサイズの両方向、close、アクティブ判定 (r.md #49)、ジオメトリの保存 (r.md #65)、
   ホストのショートカット (r.md #36)、user_edit (r.md #160)、LV2 の X11UI。
5. 将来の Wayland ネイティブのプラグイン GUI を、同じ仕組みに足せる形にする。

**非目標**
- エディタを本体窓の中に埋め込む docking (§16 の決定 1 で浮く従属窓に決まった)。
- プラグインごとのプロセス分離。daw_plugin_host は今と同じく常駐 1 本。そのため、特定のプラグインだけを入れ子から外す手段は無い (§11)。
- X11 session (Xfce / i3 / MATE / xrdp / X 転送) での動作 (決定 8)。WSLg の Weston は動くが、text-input-v3 と xdg-foreign が無いので、
  歌詞の日本語入力ができず、エディタは本体に従属しない (§9.1)。
- 配布物 (flake の `packages` 出力、.desktop、アイコンの導入)。支える起動経路は `nix develop` + `make run` と
  `DAW01_XWAYLAND` (§13.3)。.desktop が無いので GNOME の dock での束ね方は保証しない (§17)。

## 3. 全体構成

```
                 session compositor (niri / mutter / KWin)
     ┌──────────────── 接続 A ───────────────┐      ┌──────── 接続 B ──────────────────┐
     │ (winit 0.31 Wayland)                  │      │ (editor_shell の親側, sctk 0.21)  │
┌────┴──────────────────────────────┐  IPC  ┌┴─────────────────────────────────────┴─────────┐
│ daw_gui                           │ pipe  │ daw_plugin_host (常駐 1 本, 今と同じ)             │
│ UI thread (winit):                │──────▶│ main thread: 起動時に Xwayland を立ててから        │
│  本体の xdg_toplevel (+preview 子)│Plugin │   DISPLAY=:N を決め、その後で他のスレッドを起こす  │
│  wl_data_device (winit: DnD+clip) │Command│ plugin-main thread (役割は不変):                   │
│  本体の export (ashpd)            │◀──────│  CLAP/VST3/LV2 の GUI 呼び出し, run loop, KeyRouter │
│  guest queue (接続 A の上, 新):   │Plugin │  x11rb 接続 C → 私設 :N (コンテナ窓, XGrabKey,     │
│   xdg_activation_v1 の activate   │Event  │   XI2 raw, root の _NET_ACTIVE_WINDOW 監視)        │
│   だけ                            │       │ wl-shell thread (新, プロセスと同じ寿命):           │
└───────────────────────────────────┘       │  親側: xdg_toplevel / xdg_popup / subsurface /     │
                                            │   viewport / zxdg_importer_v2 / wl_data_device /   │
                                            │   枠 (X の toplevel 1 枚に 1 組)                    │
                                            │  入れ子側: wayland_server::Display (global は        │
                                            │   whitelist) + smithay X11Wm (接続 D → :N)          │
                                            │   + XDND / selection の bridge                      │
                                            │ RT worker pool (不変、wl-shell と無関係)             │
                                            └───────────────┬────────────────────────────────────┘
                                         WAYLAND_SOCKET(socketpair) │ -wm fd │ -listenfd
                                            ┌───────────────▼──────────────┐
                                            │ 私設 rootless Xwayland :N     │ ← plugin_host の起動時に必ず立つ
                                            └──────────────────────────────┘   (エディタを開かなくても)
  プラグイン (daw_plugin_host 内) → XOpenDisplay(":N") → コンテナ窓に埋め込まれる X11 の子窓
```

### 3.1 所有 (誰が作り、誰が壊すか)

| 持ち主 | 持つもの |
|---|---|
| daw_gui | 本体の xdg_toplevel、preview 窓 (`with_parent_window` で本体の子)、winit の data device、本体の export (xdg-foreign。本体の寿命の間 1 個)、activate 専用の guest queue |
| plugin-main | X11 のコンテナ窓 (今の `editor_window.rs`。接続先が私設 :N に変わるだけ)、プラグインの子窓の埋め込み、`EditorSizer`、close / geometry / title の手順、**xid → `DeviceAddr` の対応表** |
| wl-shell | X の toplevel 1 枚ごとの親側の surface 一式、override-redirect 1 枚ごとの xdg_popup、import した foreign の object、親側の seat (pointer / keyboard / data device)、入れ子の Display、X11Wm、Xwayland のプロセス、**xid → owner の登録表** |

プロセス境界を越えるのは、安定 id の `DeviceAddr` と、handle / token の短い文字列だけ (不変条件 1 / 2 / 3)。

### 3.2 スレッドと文字列の規則

1. wl-shell と plugin-main は channel だけでつなぐ。plugin-main → wl-shell は `std::sync::mpsc::Sender<ShellCmd>` + calloop の `Ping`
   (calloop の channel ではなく素の mpsc にするのは、wl-shell が MapRequest の処理の途中でも `try_recv` で drain できるようにするため。R04)、
   wl-shell → plugin-main は `std::sync::mpsc` + 既存の `loop_wake` (eventfd)。eventfd の起こし方は今の `os_loop.rs:256-261`
   (poll の後で空にし、次の周の頭で queue を処理する) と同じ形にする [verified: 起こし漏れが出ない]。
2. **互いを待たない。例外は無い。** close 後の focus の戻し (§7.4) も、wl-shell が自分の手順の中で済ませる。
3. wl-shell は初期化の後、親へ roundtrip しない。すべて非同期の event で進める。
4. **wl-shell は外部の IPC (D-Bus) の返事や subprocess を同期で待たない** (§6.3、§7.2)。
5. daw_gui の UI thread は daw_plugin_host の応答を同期で待たない (今と同じ)。REAPER WDL #9 / #10 の deadlock の教訓。
6. RT の経路には一切触れない。
7. smithay の XWM は X の reply を同期で待つ。X server は client を待たず、Xwayland の Wayland への送信も non-blocking なので
   [verified: xserver `hw/xwayland/xwayland-screen.c:555-590`、smithay `xwm/mod.rs:1339`]、相互待ちにはならない。ただし wl-shell で
   長い処理をすると XWM と入出力の中継が全部止まるので、しない。
8. **X / IPC / socket から来て Wayland の request に渡る文字列は、必ず `editor_shell::wire_str` を通す**: NUL を除く → 不正な
   UTF-8 を置き換える → UTF-8 の境界で切る。上限は title / app_id が 1024 byte、mime / atom 名が 255 byte。wayland-client は
   文字列を `CString::new(..).unwrap()` で送るので NUL で panic し [verified: wayland-scanner-0.31.11 `src/common.rs:540-543`]、
   長すぎる message は libwayland の buffer の上限 (4096 byte) で接続を壊す (winit も title を 1024 byte で切る)。title は
   track 名・プロジェクト名 (保存された JSON) から作られ、プラグインの dialog も好きな `_NET_WM_NAME` (smithay は最大 8 KiB 読む) を
   付けられる。daw_gui の guest queue に渡る token にも同じ規則を当てる。

### 3.3 module の配置とサイズ budget

- 新 crate `editor_shell/` (workspace の `members` に追加。daw_plugin_host が依存する)。`common` に依存しない
  (= ドメイン知識を持たない)。これを機械で守るため、`scripts/arch_lint.sh` の `rs_dirs` に `editor_shell/src` を足し、
  `editor_shell/Cargo.toml` に `common` が現れないことを COMMON-DEPS と同じ形で検査する (P1)。1 ファイル 1,000 ncloc 以下に分ける:
  `lib.rs` (公開 API: `ShellStartup` / `ShellHandle`、`ShellCmd`、`ShellEvent`) / `startup.rs` (§13.4) / `thread.rs` / `wm.rs`
  (toplevel・transient・override-redirect の振り分け、hints → min/max、owner の登録表) / `parent.rs` (registry・xdg・foreign) /
  `surface.rs` (commit の素通し、frame / release の中継) / `shm.rs` / `dmabuf.rs` / `syncobj.rs` / `output.rs` (X monitor と
  XSETTINGS) / `input.rs` / `popup.rs` / `dnd.rs` / `selection.rs` / `decor.rs` / `ime.rs` / `wire_str.rs`。
- daw_plugin_host:
  - **`main.rs` は余裕が 7 行しか無い** (FILE-BUDGET の天井 1731 に対して実測 1724 ncloc)。P0 の最初に分割する: CLI のモード分岐と
    runtime の組み立てを `startup.rs` へ、`open_gui` / `close_slot_gui` / `poll_editor_*` / notify の処理を `editor_host.rs` へ出す。
    `handle_command` (FN-NESTING 7/13) と `poll_editor_close_requests` (7/12) にも天井があるので、足す分は子関数に出す。
  - `shell_link.rs` (新): `ShellEvent` を `PluginEvent` へ写し、xid → `DeviceAddr` を引く。
  - `editor_window.rs` (約 793 ncloc): `OwnerBinding::OwnedByForeign` と、MapWindow の前の owner 登録を足す (+30 行程度)。
    `OwnerBinding` は文字列を持つので `Copy` をやめる。
- daw_gui: `display_backend.rs` (probe と選択)、`wayland/{mod,activation,foreign}.rs`、`view/runner/{wake,dnd,wayland}.rs`
  (runner.rs は FILE-BUDGET の baseline に載っており、天井 1455 に対して実測 1432。増える分はこちらへ出す)。
- ui: `platform/src/event.rs` に中立の DnD event、`platform/src/winit_backend/dnd.rs`、clipboard の非同期化。
  **`ui/crates/ui/src/ui.rs` は余裕が 3 行しか無い** (天井 1438 / 実測 1435)。paste の保留中の状態は `ui/src/clipboard.rs` に置き、
  ui.rs を太らせない。

## 4. 主な決定と棄却した案

### 4.1 compositor を daw_plugin_host に置く

- 契約 (エディタは plugin_host の top-level、owner は daw_gui) を、owner の窓 id を xdg-foreign の handle に替えるだけで写せる。
- リサイズ (R09)、close、user_edit がプロセスの中で閉じる。plugin-main と wl-shell は X server を介してつながるが、プロセスを跨ぐ
  同期は生まれない。
- VST3 3.8 の `IWaylandHost::openWaylandConnection` は同じプロセスで `wl_display*` を渡す API なので、socketpair で受けられる。
- 引き換えに docking はできない (§16 の決定 1)。
- **棄却**: compositor を daw_gui に置き、エディタを本体の subsurface にする (WDL 976da96 型)。docking ができるだけで、
  リサイズ・close・user_edit がプロセスを跨ぐ同期になり、deadlock しやすい XWM が GUI のプロセスに入る。
- **棄却**: compositor を独立のプロセスにする。入れ子の compositor が死ねば Xwayland は Wayland の接続を失って終わり、プラグインの
  Xlib も IO error で終わるので、crash は隔離できず、IPC が 1 段増えるだけ。

### 4.2 画素は buffer の素通しで出す

- Xwayland の `wl_buffer` (shm の fd / dmabuf の plane) を、コピーも GPU 合成もせずに親の接続で作り直し、親の surface に attach する。
  satellite・sommelier・WDL 976da96 の delegate と同じ方式 [verified: satellite `src/server/dispatch.rs`]。damage と frame callback が本物の
  まま通り、遅延は今の satellite 経由と同じ段数。
- **棄却**: smithay の GlesRenderer で自前の surface に合成する。GPU の合成が 1 回増え、遅れも 0〜1 frame 増える。枠の外へ出る popup には
  結局別の surface が要る。
- **棄却**: XComposite + XDamage で画素をコピーし、入力を XTest で注入する (WDL c0f95c8)。作者自身が捨てた (NVIDIA で遅い、pixmap が
  古いまま残る、frame callback を timer で偽造する)。

### 4.3 土台は smithay (git rev 固定)

- smithay の XWM は XDND の bridge を両方向とも持つ (`src/xwayland/xwm/dnd.rs`) [verified]。crates.io の最新 (0.7.0、2026-12-13 時点) には
  無く、master にしか無い。そこで 40 桁の commit で固定する (niri と同じ)。
- **棄却**: xwayland-satellite を fork して in-process で使う。satellite は crates.io に無く、その lib は名前付き socket の xwls と
  WAYLAND_DISPLAY で Xwayland を起こす `main()` だけで、WM の方針を差し込む口が無い [verified]。約 9,300 行の MPL のコードを vendor して
  arch-lint とサイズ budget の外に置き、rebase を続けることになる。satellite のソースは**参照実装として読む** (shm / dmabuf の素通し、
  frame / release の中継、wl_drm、decoration、selection)。**popup の寿命は参照しない** (satellite の `unmap_window` は子孫の popup を先に
  壊していない。§6.4)。
- **棄却**: 素の wayland-server で全部を書く。XWM と XDND の bridge を作り直すことになる。

### 4.4 daw_gui は winit 0.31 (beta) に上げる

- winit 0.30 のまま guest 接続で自前の data device を張る形も**作れる** (pop-os の `dnd` crate / smithay-clipboard の dnd feature を
  libcosmic が出荷している。winit 0.30.13 の Wayland backend は data device を作らないので衝突もしない) [verified]。
- それでも 0.31 を選ぶ理由: D&D (受け取り・送り出し)、clipboard、preview の `xdg_toplevel.set_parent` を upstream が保守する実装に乗れる。
  0.30 の上に自前で書く DnD / clipboard は、0.31 が stable になれば捨てるコードになる。
- 代わりに、beta の breaking change と、P3 の移行のリスクを引き受ける (§17)。`=0.31.0-beta.5` で完全一致に固定し、
  changelog は実装と食い違う箇所があるので **tag のソースを正とする**。

### 4.5 その他の棄却

- daw_gui を X11 のまま、satellite の D&D 対応を待つ / パッチ版を使う。ユーザーの環境の修正にしかならず、Wayland ネイティブの
  プラグイン GUI への道も閉じたまま。
- エディタを Wayland ネイティブだけにする (Studio One 型)。第三者のプラグイン GUI が事実上すべて使えなくなる。
- X11 session も残し、daw_gui の backend を実行時に選ぶ (決定 8 で棄却)。X11 にしか無いコード (daw_gui に約 650 行、plugin_host の直接 X11 の
  経路) と、その回帰テスト (Xvfb) を持ち続けることになる。
- ポインタが本体窓の外へ出た時点で OS のドラッグに昇格させる。浮いたエディタは本体窓の内側に重なって出るので、エディタへの drop を
  検出できない。
- 別 client の toplevel に親を付ける protocol は xdg-foreign v2 だけ。xdg-dialog-v1 は modal の hint、xdg-toplevel-drag はタブの
  引き剥がし用で、どちらも代わりにならない [verified]。

## 5. エディタ窓の契約の写し方

今の契約を、この調査で 29 項目に洗い出した (番号はこの文書の中だけのもの。出典は §19 と
`daw_plugin_host/src/editor_window.rs`、`daw_gui/src/handler/devices.rs`)。下の表は Wayland での写し方。

| 契約 | Wayland での写し方 | 確度 |
|---|---|---|
| R01 窓の作り手 | plugin-main が私設 :N 上に X11 のコンテナを作る (今のコードのまま)。wl-shell が MapRequest を受け、親側の toplevel を作る。smithay の XWM はこのときコンテナを自分の frame 窓へ reparent する [verified: smithay 385347e `xwm/mod.rs:1651-1664`]。plugin-main の ConfigureNotify と座標の扱いが reparent の下でも変わらないことを P1 で確かめる。daw_gui は窓を作らない | verified (reparent) / inferred (影響) |
| R02 open の起点 | 呼び出し元は 3 つ: `toggle_slot_gui` (GUI ボタン)、ロード完了時の自動 open (`drain_pending_gui_opens`)、script の `openSlotGui`。どれも `open_slot_gui` に合流する。Wayland で増える待ちは「本体の export の handle が未着のとき」だけで、待ちの口は `open_slot_gui` の 1 か所 (§9.3) | verified |
| R03 wire の契約 | §10 | — |
| R04 open の手順 | 手順は今のまま。差分は 2 つ。(a) owner が Wayland のとき、plugin-main は `WM_TRANSIENT_FOR` を書かず、**MapWindow より前に** `ShellCmd::RegisterOwner{xid, owner}` を送る。wl-shell は MapRequest で未登録の xid に当たったら、まず command channel を非ブロッキングで drain してから引く (送信は MapWindow より前に済んでおり、MapRequest はその後でしか来ない)。それでも無ければ Standalone。X property は使わない (smithay の公開 API では任意の property の値を読めない [verified: `xwm/surface.rs:283-299, 1561-1617`])。`_NET_WM_WINDOW_TYPE_DIALOG` は `window_type()` で読めるので書く。(b) `show_and_focus` の `_NET_ACTIVE_WINDOW` 要求は smithay の `active_window_request` に届くが、token が無いので何もしない (§7.4) | verified (API) / inferred (順序) |
| R05 / R06 owner | daw_gui が本体を xdg-foreign v2 で export し、handle を `OpenSlotGuiEmbedded.owner` で送る。wl-shell は **`get_toplevel` の直後、最初の commit の前に** `zxdg_importer_v2.import_toplevel(handle).set_parent_of(surface)` を呼ぶ。この順序なら mutter の `is_valid_child` も満たす [verified: mutter `meta-wayland-xdg-foreign.c:280-295`]。niri は親付きの窓を floating にし、親の上に積む [verified: niri v26.04 `src/window/mod.rs:364-385`]。R25 で unmap した toplevel を再 map するときは、最初の commit の前に `set_parent_of` を呼び直す (mutter は子の unmap で parent_of を外す) [verified]。owner が無いときは Standalone (親なしの通常の窓)。不変条件「owner が無いのに taskbar から隠さない」も保つ。app_id は決定 11 | verified / likely (KWin) |
| R07 枠の方針 / サイズ制約 | `WM_NORMAL_HINTS` の min / max を `set_min_size` / `set_max_size` に写す。固定サイズなら枠の resize 辺を出さない。フォーマットごとの `should_offer_resize_frame` の方針は不変 | inferred |
| R08 ホスト起点のリサイズ | compositor の configure → XWM が X の configure → plugin-main が ConfigureNotify を受けて今の「矯正 → 窓が変わる → 通知」を通る → 確定したサイズの buffer で ack_configure と commit | inferred |
| R09 プラグイン起点のリサイズ | plugin-main がコンテナに ConfigureWindow → XWM が即座に許可 → 新しいサイズの buffer をそのまま commit (floating は client のサイズが優先される)。戻り値の写し方は今のまま | inferred |
| R10〜R11 寿命 / teardown | 不変。X の DestroyNotify → wl-shell が親側の surface 一式を壊す (§6.4 の popup の木の手順を通す) | inferred |
| R12 close の入口 | 親の `xdg_toplevel.close` と枠の ✕ → XWM がコンテナへ `WM_DELETE_WINDOW` → 今の `poll_editor_close_requests` → `close_slot_gui`。`zxdg_imported_v2.destroyed` は、**map の後**に来たものだけを close の入口へ流す。map の前 (import の直後) に来たもの (smithay は知らない handle に即 destroyed を返す [verified]) は Standalone に倒して warn する。接続 B の喪失も close の入口に合流させる (§11)。新しい close の入口は作らない | verified / inferred |
| R13 close 後に本体へ focus を戻す | **Wayland では写さない** (決定 6: compositor に任せる)。daw_01 は close の後に focus を動かさない (§7.4) | verified |
| R14 #49 アクティブ判定 | 親の `wl_keyboard.enter` / `leave` に合わせて、入れ子の keyboard focus を X11Surface / None にする → X の FocusIn / Out → smithay が root の `_NET_ACTIVE_WINDOW` を書く [verified: smithay `xwm/mod.rs:2433-2458`] → plugin-main の今の PropertyNotify 監視がそのまま働く | verified (smithay) / inferred (全体) |
| R15 表示 / フォーカス | `show_and_focus` (今は Map + `_NET_ACTIVE_WINDOW`) と、CLAP の `request_show` / `request_hide` → `HostNotify::Show` は今のまま。前面化は compositor の map 時の方針に任せる (§7.4)。子窓への focus の渡し直し (XSetInputFocus) は :N の中で閉じるので不変 | inferred |
| R16 #65 ジオメトリ | Wayland には global な位置が無い。plugin_host は位置 None とサイズだけを送る。daw_gui は「None は保存済みの位置を消さない」規則でまとめる。サイズの単位は §10.3 | verified |
| R17 タイトル | X の `_NET_WM_NAME` → `wire_str` → `xdg_toplevel.set_title` と枠の文字 | inferred |
| R18 #36 ショートカット | 私設 Xwayland 上でも passive `XGrabKey` が効く (wl-shell が中継したキーが X の KeyPress になり、grab が先に取る)。`EditorKey` → `inject_shortcut` は不変。プラグインの popup が出ている間は grab を外し、メニューのキー操作をプラグインへ通す (§16 の決定 7) | inferred |
| R19 #160 user_edit | XI2 の raw 入力は Xwayland が Wayland の入力から作るので、今のコードを使う。plugin-main は同じ印から `PluginEvent::EditorPointer` も送る (§7.5) | likely |
| R20 LV2 | 不変 (ui:X11UI をコンテナに埋め込む) | verified |
| R21〜R22 run loop / CLAP の落とし穴 | 不変。X11 の fd が :N への接続になるだけ。wl-shell は別スレッドで、plugin-main の poll 集合に入らない | inferred |
| R23 複数のエディタ | X の toplevel ごとに親側の toplevel を 1 つ持つ。親はすべて本体窓 | inferred |
| R24 削除 / 差し替え / unload / shutdown | 不変 (どれも `close_slot_gui` 経由) | inferred |
| R25 quarantine | X の unmap → §6.4 の手順で子孫の popup を先に壊してから、親側の toplevel に null buffer を attach。再 map では `set_parent_of` を呼び直す | inferred |
| R26 crash | §11 | verified (Xwayland の終了) |
| R27 modal ループ / DPI | Linux に modal ループは無い。DPI は §6.5 | — |
| R28 クリップをエディタへ drop (#141) | §8.1 | — |
| R29 診断の口 | `--editor-selftest` は `--editor-shell nested` と組み合わせて、daw_gui 抜きで入れ子の経路を回す (§9.4 の引数の文法、P1) | — |
| プラグインの dialog | `WM_TRANSIENT_FOR` がある窓は、その親の toplevel を xdg の親にする。無い窓は直近に入力を受けたエディタを親にする (WDL の教訓。PID は全部同じなので使えない)。プラグインが起こす子プロセスは決定 10 | likely |

## 6. 画素の経路

### 6.1 流れ

1. プラグインが X 窓に描く (ソフト描画なら MIT-SHM / XPutImage、GL なら glamor 経由の dmabuf)。
2. rootless の Xwayland が、X の toplevel 1 枚分 (frame、コンテナ、その中のプラグインの子窓) を 1 枚の `wl_buffer` にまとめる。
3. 入れ子の surface に commit されたら、wl-shell が `CompositorHandler::commit` で親の surface へ写す。
   - **shm**: 自前の `wl_shm` / `wl_shm_pool` を実装し、受けた pool の fd を親の `create_pool` に、`resize` もそのまま渡す (smithay の
     ShmState は fd を外へ出さないため)。wl-shell は pool を mmap しない (読まないので、縮められた pool での SIGBUS の危険を持たない)。
   - **dmabuf**: Xwayland の glamor は `create_immed` でしか buffer を作らない [verified: xserver `hw/xwayland/xwayland-glamor-gbm.c:594-607`]。
     smithay では create_immed は Infallible で、後から `failed()` を呼ぶと `INVALID_WL_BUFFER` で Xwayland が切断される [verified:
     smithay `dmabuf/dispatch.rs:329-360`、`mod.rs:955-965`]。そこで次のようにする。
     1. 入れ子の CreateImmed はその場で `wl_buffer` を作り、notifier はすぐ `successful()` にする。**`failed()` は決して呼ばない**。
     2. 親へは**非 immed の `create`** を送り、`created` が来るまで、その buffer を attach した入れ子の commit を親へ流さずに待たせる。
        Xwayland は pixmap ごとに wl_buffer を cache するので [verified: `:562-565`]、待つのはその buffer を初めて使うときだけ。
        roundtrip ではないので §3.2 の 3 とも矛盾しない。
     3. 親が `failed` を返したら、そのエディタだけを閉じ、1 回だけ通知する (`EditorNotice`、§10.2)。非 immed の create の失敗は event だけで
        済み、接続 B は切れない。親へ create_immed を素通しする satellite 方式は採らない: niri も mutter も import の失敗で接続を切るので
        [verified: niri `handlers/mod.rs:450-453`、mutter `meta-wayland-dma-buf.c:1210-1214`]、buffer 1 枚の失敗で全エディタが閉じる。
     4. 入れ子の feedback と format table には、親の default feedback のうち main device の tranche にある (format, modifier) だけを載せる。
     5. 入れ子の非 immed の `create` は Xwayland が使わないので protocol error にする。
   - **explicit sync**: 親が `wp_linux_drm_syncobj_manager_v1` を出しているときだけ入れ子にも出し、`import_timeline` の fd と
     `get_surface` / `set_acquire_point` / `set_release_point` を素通しで中継する (smithay の drm_syncobj は backend_drm の feature なので
     使わず、wl_shm と同じく自前で書く)。GNOME / KDE の今の Xwayland は explicit sync を使っており、NVIDIA の proprietary driver には
     implicit sync が無いので、これを出さないと GL のプラグインが今より悪くなる [likely]。niri 26.04 は出さない。
   - 中継するもの: attach、damage_buffer、frame callback、opaque / input region、release。接続 B を失ったら、まだ release していない
     入れ子の buffer をすべて release する。
4. session の compositor が合成する。隠れた窓には frame callback が来ないので、プラグインの描画も止まる。

### 6.2 入れ子の global (whitelist) と client の設定

- 出す global: `wl_compositor`、`wl_subcompositor`、`wl_shm`、`zwp_linux_dmabuf_v1` (親にあるときだけ)、
  `wp_linux_drm_syncobj_manager_v1` (親にあるときだけ)、`wl_seat`、`wl_output`、`zxdg_output_manager_v1`、`xwayland_shell_v1`、
  `wp_viewporter`、`zwp_pointer_constraints_v1`、`zwp_relative_pointer_manager_v1`、`zwp_xwayland_keyboard_grab_v1`。
- role の無い surface や map 前の surface の frame callback は、親の output の refresh 間隔で wl-shell が `done` を合成する。こうしないと
  Xwayland の present が詰まる [verified: WDL 976da96 `delegate.cpp:801-841`]。
- Xwayland の client には `set_client_max_buffer_size(1 MiB)` を当てる。既定の 4096 byte では、Xwayland が数秒止まっただけで送信 buffer が
  溢れ、wayland-backend が client を kill する (niri も 1 MiB に上げている) [verified: wayland-backend-0.3.15 `src/rs/mod.rs:11`、
  `socket.rs:239-255`、niri `src/main.rs:200`]。

### 6.3 枠

- 親が xdg-decoration で server-side を返したら (KWin、niri の `prefer-no-csd`) 自分では描かない。
- それ以外 (GNOME、niri の既定) は、wl-shell が**自前で titlebar を subsurface に描く** (tiny-skia。satellite の `decoration.rs` と同じ形)。
  sctk-adwaita は使わない: `AdwaitaFrame::new` は frame を作るたびに `dbus-send` (各 100ms の timeout) / `gsettings` / `fc-match` を
  同期で起こし、エディタを開くたびに wl-shell が 100〜400ms 止まる [verified: sctk-adwaita]。テーマ (明暗)、ボタンの並び、フォントは
  plugin_host の起動時に wl-shell の外で 1 回だけ取って保持する。✕ は `WM_DELETE_WINDOW` へつなぐ。
- 本体窓と preview 窓の枠は winit が決める (GNOME では adwaita の CSD、KWin では SSD)。§16 の決定 2 (compositor に合わせる) で確定。
  自前の titlebar は、高さ・ボタンの並び・明暗を winit の adwaita の CSD に寄せ、本体とエディタが同じ見た目になるようにする。

### 6.4 popup とメニュー

- override-redirect の窓 (JUCE のメニュー、combo box、tooltip) は、親側の `xdg_popup` にする (grab しない、slide_x / slide_y)。
- popup の親は「重なっている、一番上の同じ client の popup」、無ければ直近に hover / focus した toplevel。cascade は popup の鎖になる。
- **popup の木の規則** (`popup.rs` の責務。破ると接続 B の致命的なエラー = 全エディタが閉じる):
  1. X の unmap / destroy (override-redirect でも toplevel でも) を受けたら、まずその親側 surface の子孫 popup をすべて上から順に destroy
     する。まだ map されている子孫は、残っている一番上の popup か toplevel の下に作り直す。R25 の null buffer と toplevel の破棄もこの手順を
     通す。mutter は親 surface の unmap (toplevel への null buffer を含む) で、smithay / niri は子が生きているうちの親 popup の destroy で
     `not_the_topmost_popup` を出す [verified: xdg-shell.xml 1.50 `:1280-1287`、mutter `meta-wayland-xdg-shell.c:682-697, 1382-1385`、
     smithay `desktop/wayland/popup/manager.rs:422-433`]。
  2. compositor が configure で popup を動かしたら、X 窓もそこへ ConfigureWindow で動かし直す (satellite と同じ)。こうしないと hover の位置が
     ずれる。逆向き (X 側から override-redirect 窓が自分で動く / サイズを変える) は、新しい positioner の `xdg_popup.reposition` で写し、
     `repositioned` / configure を受けてから ack する (xdg_wm_base v3 以上。§9.1 の probe で確かめる)。
  3. anchor rect は親の window geometry の外に出せないので、親の中へ寄せ、残りの差分は `set_offset` で出す [verified: xdg-shell.xml `:173-178`]。
  4. 親がまだ map されていない override-redirect 窓は、親の map まで保留する (親は popup より先に map されている必要がある `:1268-1269`)。
- JUCE のメニューが閉じるかどうかは X の FocusIn / FocusOut で決まる [verified: JUCE `juce_XWindowSystem_linux.cpp:4032-4048`]。親の toplevel が
  keyboard focus を失ったら X の focus を外す (§7.3) ので、外をクリックすればメニューは閉じる。
- **P1 で最小の popup を、木の規則ごと作り、JUCE の 2 段メニューの位置を最初に確かめる** (最大の不確定要素の 1 つ。§17)。

### 6.5 スケール、X の座標系、:N の設定

- Xwayland の client scale は常に 1 にする (X の座標 = buffer の px)。
- 窓ごとの写像は `wp_viewporter` の destination で決める。モードは 2 つ:
  - **Upscale**: destination = X のサイズ。compositor が拡大する (大きさは正しいが少しぼやける)。
  - **Sharp**: X 窓を device の px で描かせ、destination = X のサイズ ÷ 倍率。プラグインには `gui_set_scale` (CLAP) /
    `IPlugViewContentScaleSupport` (VST3) で倍率を渡す。倍率を受けたプラグインはくっきり正しい大きさで描く。
  - どちらを既定にするかは §16 の決定 3。段階は §14 (Upscale を P6、Sharp を P9)。
- 入力の座標は、wl-shell が窓ごとの比で X の px に戻す。
- **:N の XSETTINGS / RESOURCE_MANAGER と env**: 私設の :N には XSETTINGS の manager も RESOURCE_MANAGER も無い。今の satellite は
  これらを出している [verified: satellite v0.8.3 `settings.rs:165-185`]。wl-shell は `X11Wm::set_xsettings` で `Xft/DPI`、
  `Gdk/WindowScalingFactor`、`Gdk/UnscaledDPI`、`Net/ThemeName`、`Gtk/CursorThemeName`、`Gtk/CursorThemeSize` を、RESOURCE_MANAGER に
  `Xft.dpi`、`Xcursor.theme`、`Xcursor.size` を書く (テーマとカーソルの値は session の `XCURSOR_*` / gsettings から、起動時に wl-shell の外で
  取る)。Upscale の窓のために、DPI は 96 / 倍率 1 を明示的に出す (二重拡大を防ぐ)。plugin_host の env からは `GDK_SCALE` /
  `GDK_DPI_SCALE` / `QT_SCALE_FACTOR` / `QT_SCREEN_SCALE_FACTORS` を外す。
- 親の output 1 つにつき、入れ子にも `wl_output` / `xdg_output` を 1 つ作り、X 上では左から右へ並べる。エディタの X 窓は、親の surface が
  enter した output に対応する X monitor の**中央**に置く。JUCE が monitor の矩形でメニューを切り詰める (clamp) ときの余裕が最大になる
  (WDL の place_container と同じ判断) [inferred]。ユーザーがエディタを別の output へ動かしたら (親の surface の enter)、X 窓をその X monitor の
  中へ ConfigureWindow で移す。popup が開いている間は動かさない (satellite も enter のたびに offset を更新している)。

## 7. 入力と focus

### 7.1 エディタへの入力 (wl-shell が中継する)

- **pointer**: 親の enter / motion / button / axis (v120) / frame を、入れ子の X11Surface に座標を変換して流す。押している間は親の
  implicit grab で範囲外の座標も届くので、そのまま渡す (knob をドラッグしたまま窓の外へ出ても値が動き続ける)。枠の上では `decor.rs` に配る。
- **cursor**: `SeatHandler::cursor_image` が Surface なら親の `set_cursor` へ素通し、Named なら `wp_cursor_shape_v1`。
- **pointer の lock / relative** (無限ドラッグの knob、プラグインの XWarpPointer): 入れ子に両方の global を出す。Xwayland はカーソルを
  隠した warp を lock + relative で真似る [likely]。入れ子の lock / confine を親の toplevel の lock / confine に写し、hint も渡す。
- **keyboard**: 親の keymap を `KeyboardHandle::set_keymap_from_string` に、repeat を `change_repeat_info` に渡す。
  `zwp_xwayland_keyboard_grab_v1` を出して、プラグインの keyboard grab を許す。

### 7.2 プラグインの text field の IME

- 私設の :N には session の fcitx5 / ibus の XIM が付かない。wl-shell は `XWaylandEvent::Ready` と `start_wm` の後に、fcitx5 の
  `org.fcitx.Fcitx.Controller1.OpenX11Connection(":N")` (object path `/controller`、signature `s`) を呼んで橋渡しする [verified: fcitx5
  `dbusmodule.cpp:553-566`]。
- **呼ぶのは wl-shell の thread の外** (短命の thread) で、zbus の `method_timeout` を 2 s 付ける。fcitx5 はこの method の中で
  `xcb_connect(":N")` を同期で呼ぶので [verified: `xcbconnection.cpp:101-110`]、Ready の前や wl-shell の thread で同期に呼ぶと、
  wl-shell → fcitx5 → Xwayland → wl-shell の循環で止まり、その間 fcitx5 の main loop (= session 全体の入力) も止まる。zbus の method の
  timeout の既定は無い [verified: zbus 5.14.0 `connection/builder.rs:514`]。
- ibus しか無ければ、Ready の後に `DISPLAY=:N ibus-x11` を子プロセスとして起こす [inferred]。どちらも無い・失敗・timeout は log と
  1 回だけの通知 (`EditorNotice`)。
- **効くのは XIM を使う X client だけ** (Xlib / Motif、XIM を使う GTK / Qt の xcb)。JUCE は `XLookupString` しか使わず
  (`XOpenIM` / `XCreateIC` / `XFilterEvent` が無い)、VSTGUI の X11 実装にも IME が無い [verified: JUCE 8.0.4]。JUCE と VSTGUI の
  プラグインでは、X11 session でもこの設計でも日本語入力はできない (プラグイン側の対応が要る)。

### 7.3 focus の規則

- 親の `wl_keyboard.enter(toplevel)` → 入れ子の `keyboard.set_focus(X11Surface)`。smithay がコンテナへ SetInputFocus か WM_TAKE_FOCUS を
  送り、root の `_NET_ACTIVE_WINDOW` を書く。
- 親の leave → `set_focus(None)`。X の FocusOut が出るので、JUCE は自分のメニューを閉じ、`isForegroundProcess` が false になる (JUCE の Linux
  の `isForegroundProcess` は X の FocusIn で立つ旗だけを見る [verified: `juce_Windowing_linux.cpp:808`])。**X の focus を正しく渡すことが
  cascade メニューの生命線**。
- popup は focus を取らない。
- wl-shell は「いまどのエディタの toplevel が親の keyboard focus を持っているか」を常に知っている。§8 の selection はこれを使う。

### 7.4 activation (誰が token を作り、誰が使うか)

| 場面 | 扱い |
|---|---|
| エディタを開く | **token を使わない**。親付けを最初の commit の前に済ませるので、各 compositor の map 時の方針でエディタが focus を取る: niri は token が無ければ `ActivateWindow::Smart` で、親付きの窓は「map の時点で親が active なら」activate する [verified: niri `handlers/compositor.rs:153-206`、`layout/workspace.rs:644-645`]。mutter は親の transient を通す [verified: `window.c:2020-2159`]。KWin は FSP が Low 以下なら map で activate する [verified: `activation.cpp:636-653`]。プラグインのロード中にユーザーが別のアプリへ移っていれば、エディタは focus を奪わない (望ましい挙動)。 |
| エディタを閉じる (R13) | **何もしない** (決定 6: compositor に任せる)。token は作らず、daw_gui も activate しない。niri は残っている別のエディタ (floating) へ focus を移す [verified: niri `layout/floating.rs:510-519`]。残りが無いときは tiling の側 (本体) へ戻る [inferred]。mutter は閉じた窓の祖先 (本体) へ移す [verified: `workspace.c:1593-1631`]。KWin は P5 で観察して記録する。focus が別のエディタへ移っても、ホストへ回す chord (daw_gui の `forwarded_editor_chords`) は決定 7 に従ってホストが取る (R18)。それ以外のキーはそのプラグインに届く。Windows は今のまま本体へ戻す |
| 2 つ目の起動で前面へ | session (launcher が設定する `XDG_ACTIVATION_TOKEN`)。2 つ目のプロセスが既存の socket で token を送り、1 つ目が activate する。token が無ければ `request_user_attention` |

- daw_gui の activate には guest queue が要る: winit 0.31 の Wayland の `focus_window` は no-op [verified: winit-wayland
  `window/common.rs:198`]。winit の `wl_display` の上に `Backend::from_foreign_display` で自分専用の EventQueue を持ち、
  `xdg_activation_v1` を bind して `activate(token, 本体の wl_surface)` を送るだけにする (`wl_seat` も serial の追跡も持たない)。FFI 境界
  なので null を検査し、winit の display より長生きさせない (§9.3 の寿命の規則)。
- 子プロセスを起こすときは `Command::env_remove("XDG_ACTIVATION_TOKEN")` / `"DESKTOP_STARTUP_ID"` を付ける (winit の
  `reset_activation_token_env` は `env::remove_var` で、マルチスレッドでは安全でないので使わない)。

### 7.5 ジェスチャ推定 (r.md #160) を QueryPointer から外す

- daw_gui は今、XWayland の QueryPointer で「エディタの上で押しているか」を推定している (`daw_gui/src/handler/ipc.rs:358-364`、
  `daw_gui/src/os_file_drag.rs`)。Wayland では本体の外のポインタを問えない。
- plugin_host は押下の印を XI2 で既に持っているが、今の `pointer_over_editor` は「表示中のどれかのエディタの上か」の bool で、
  `buttons_down` は X server 全体の押下数なので、device ごとの情報ではない [verified]。そこで新しく作る:
  - 押下の時点で device を決める。wl-shell が知っている親の pointer focus の toplevel の xid を、plugin-main が xid → `DeviceAddr` で引く
    (入れ子の Xwayland の XQueryPointer は、全エディタの外へ出た後も最後の位置を返すので頼らない)。
  - 押下中の device を記録し、解放はそれと対にして `PluginEvent::EditorPointer{device, pressed}` を edge で送る。
- daw_gui は「押下中の device の集合」で判定する。X11 の経路は、P8 で消えるまで今の QueryPointer のまま触らない。

### 7.6 daw_gui 自身の入力

- **IME**: winit 0.31 の text-input-v3 (歌詞入力)。deprecated の `set_ime_*` は `request_ime_update` に移す。
- **piano roll の Ableton 式 warp**: Wayland ではアプリはポインタを lock している間しか動かせない (winit-0.30.13
  `wayland/window/state.rs:944-961`)。`WindowBackend::set_cursor_position` の Wayland 版を「一瞬だけ lock する」状態機械にする:
  Locked を要求 → `set_cursor_position` (hint) → 次の present で commit → grab を None に戻す。niri は commit の時点で、sway は unlock の
  時点で hint を当てる [verified: niri `handlers/mod.rs:157-216`、sway `cursor.c:1273-1309`。mutter / KWin は likely]。
  - **当たったかどうかは同期では分からない**: winit は自分の状態が Locked かどうかだけを見て hint を積み、Ok を返す。locked / unlocked の
    event も公開 API に出ない [verified]。そこで `warp_cursor` は「要求を出したか」だけを返し、unlock の後の最初の `PointerMoved` の位置が
    目標から許容誤差内かで判定する。判定が出るまで piano roll は anchor を確定せず、外れたら anchor を press の位置に戻す。
  - niri は、lock が active で、かつ pointer の下の surface がその窓のときしか hint を当てない。ドラッグ中に窓の外へ出ていると warp は
    黙って無視される (§17)。
  - `wp_pointer_warp_v1` は winit v0.31.0-beta.5 に無い [verified]。winit に入ったら使う。

## 8. D&D

### 8.1 方向ごとの経路 (daw_gui = Wayland のとき)

| 方向 | 経路 | 確度 |
|---|---|---|
| 外部アプリ → daw_gui (今の不具合) | winit 0.31: `DragEntered{id, position}` の handler で、同期的に uri-list を持つか見て `set_valid_dnd_actions(Copy)`。`DragPosition` で位置を更新。`DragDropped` で `fetch_data_transfer(id, UriList)`。`DataTransferReceived` を path に戻し (file: で host が空 / localhost のものだけ)、中立の `FileDragDropped{paths, pos}` を出す。drop の位置は最後の `DragPosition` (物理 px) | verified (API) |
| daw_gui → 外部アプリ | audio source を持つクリップ / セルを動かして slop を超えた時点で `start_drag(paths を uri-list で)`。渡すのは今と同じく素材ファイルそのもの (`widgets/arrangement/xfer.rs:278-333`)。§16 の決定 5 | verified |
| daw_gui → 自分 (窓の中の移動) | §8.2 の `OwnDragSession` が、自窓の上の `DragPosition` を合成の `PointerMoved` に、自窓の `DragDropped` を確定に写す。arrangement の drag の session コードは変えない。`OutgoingDragDropped` だけが来たら外へ落ちたものとして窓の中の移動を取り消す (今の昇格と同じく、クリップは元の位置に残る) | likely |
| 外部アプリ / daw_gui → エディタ (#141) | niri が plugin_host の toplevel に `wl_data_device.enter` を送る。wl-shell は親の offer を smithay の `Source` として包み (`ParentOfferSource`)、入れ子の seat に合成の drag を置く (親の compositor が drag している間は入れ子に button event が来ないので、smithay の `DnDGrab` は開始データと release を合成するか、pub の `DndFocus` の enter / motion / drop を直に呼ぶ [verified: smithay `input/dnd/grab.rs:85-105, 369-376`、`input/dnd/mod.rs:102-136`])。親の motion / drop を入れ子へ流すと、`X11Surface: DndFocus` が XdndEnter / Position / Drop を送る。`ParentOfferSource` の写像: send = `offer.receive`、choose_action = `set_actions`、**finished = (offer の version ≥ 3、drop 済み、最後の accept が non-null、最後に受けた `wl_data_offer.action` が none 以外) のときだけ `offer.finish`、その後 destroy**、cancel = finish せずに destroy。条件を外れた finish は致命的なエラー (smithay の `InvalidFinish`) で接続 B ごと切れる [verified]。**穴**: X の `XdndStatus` が `Source::accepted` を呼ばない [verified: smithay `xwm/dnd.rs:303-345`]。smithay は accept bit と無関係に action を選ぶので、merge までは**事実上いつも accept する** (エディタのどこの上でも accept のカーソルが出る)。受け手の拒否は drop の時点で `cancel` として分かり、親の offer は finish せずに destroy する (ドラッグ元には `dnd_drop_performed` の後に `cancelled` が届く)。upstream に数行の patch を P2 で出す。**fallback** (合成の drag が成り立たなかったとき): drop の時点で親の offer を受け切り、その位置の X 窓へ wl-shell が X 側の source として XdndEnter / Position / Drop を一度に送る (途中の accept の表示は失われる) | verified (部品) / inferred (組み合わせ) |
| エディタ → daw_gui / 外部アプリ | X のプラグインが XdndSelection を持つと、smithay が入れ子の seat に `DnDGrab<XwmDndSource>` を作る。wl-shell の `PointerFocus` に `ParentHandoff` を足し、親の pointer が toplevel の外へ出たら focus をそこへ移す。`ParentHandoff::enter` で親の data source (mime + wl-shell の nonce) を作り、押したときの serial で親の `start_drag` を呼ぶ。親の `send(mime, fd)` は `XConvertSelection` へ流す。**先例が無い**ので、失敗したら WDL の catcher 方式 (受けた時点で uri-list / text をコピーし、自分の drag として出し直す) に倒す | inferred |
| エディタ A → エディタ B | 親の offer に wl-shell の nonce があれば自分の drag なので、元の `XwmDndSource` のまま入れ子の focus を B へ移す (X → X は smithay の中で閉じる) | inferred |
| エディタ → 同じエディタ | smithay の XWM の中で閉じる (今の X11 と同じ) | likely |

この表の先例の無い 2 行 (外 → エディタの合成の drag、エディタ → 外の `ParentHandoff`) は、入れ子の設計を選んだ理由 (#141、§1.3) の中心なので、
**P2 の D&D spike で最初に確かめる** (§14)。

### 8.2 自分が出したドラッグの見分け方

- **daw_gui は `OwnDragSession`** (`view/runner/dnd.rs`)。winit は「`start_drag` を呼んでから `OutgoingDragDropped` / `OutgoingDragCanceled`
  が来るまでの `DragEntered` は同じ drag とみなしてよい」と doc で保証している [verified: winit-core `event_loop/mod.rs:332-340`]。
  - `start_drag` で開き、最初に来た Outgoing* で閉じる。**閉じた後の Outgoing* は無視する**: winit の Wayland では、受け手が finish しない
    まま offer を destroy すると、`OutgoingDragDropped` の後に `OutgoingDragCanceled` が続く [verified]。2 つ目を新しい cancel と読むと、移動の
    取り消しが二重に走る。Dropped の後の Canceled は「受け手が受け取らなかった」として log にだけ残す。
  - 今の path の集合の比較 (`own_dragged_files`) はやめる。私用の mime を offer に入れる案は**作れない**: winit 0.31 の `TypeHint` は閉じた
    enum で、`MimeType` を作る公開 API が無い [verified: winit-wayland `data_transfer.rs:60-230, 1023`]。
  - **修飾キーは OS の drag の間も今まで通り途中で効かせる** (Ctrl = リンクコピー、Ctrl+Shift = 独立コピー、Alt = スナップを外す。決定 5)。
    窓の中の移動は、winit の `ModifiersChanged` が更新する daw-ui の修飾キーの状態をそのまま読む (arrangement の drag の
    `last_ctrl` / `last_shift` / `last_alt` の扱いは変えない)。compositor が DnD action を Ctrl / Shift で選んでも自窓の drop が拒まれない
    よう、自窓は copy | move を受け、drop の意味は daw_gui 自身の修飾キーの状態で決める (compositor の選んだ action は使わない)。
    - niri / KWin では drag の間も修飾キーが届く (§8.3) ので、X11 と同じ挙動になる。
    - **mutter は届かない**: drag の grab 中のキーを compositor が消費し (Shift / Ctrl / Alt は compositor の DnD action に使い、Esc は
      drag を取り消す) [verified: mutter 48.0 `meta-wayland-data-device.c:360-372, 631-684`]。daw_gui 側の状態は drag を始めた時点のまま
      止まるので、GNOME では結果として動かし始めの状態で決まる (特別扱いのコードは書かない)。mutter の action (Shift → move、Ctrl → copy、
      Alt → ask の優先順) から読み戻す案は、Ctrl+Shift と Shift を区別できず、Alt と Ctrl の組み合わせも失うので採らない。
    - **mutter の drag の後の古い修飾キー** [unverified]: 修飾キーが「次のキー event まで client に届かない」なら、drag 中に Ctrl を離して
      drop した直後のクリックが Ctrl+クリックとして扱われうる。P7 で mutter headless の上で確かめ、起きるなら drag の終わり
      (`OwnDragSession` が閉じた時点) に修飾キーの状態を捨てて、次の `ModifiersChanged` を待つ。
- X11 (今の `xdnd.rs`) は同期の loop なので、loop の前に開き、loop が返って buffer された event を drain した後の
  `about_to_wait` で閉じる。
- **wl-shell は nonce mime** (sctk を直接使うので作れる)。nonce はプロセス起動ごとの uuid。

### 8.3 位置と Esc

- daw_gui に届く位置はどれも窓の左上を基準にした物理 px。wl-shell は親の論理座標を、窓ごとの比で X の px に変換して `XdndPosition` に入れる。
- Esc の挙動は compositor で違う:
  - **GNOME (mutter) / KWin**: Esc は compositor が OS の drag そのものを取り消す → `OutgoingDragCanceled` → クリップは元の位置に戻る
    [verified: KWin master `src/input.cpp` の `DragAndDropInputFilter::keyboardKey` は Esc だけを取って `cancelDrag`、他のキーは client へ流す]。
  - **niri**: Esc は daw_gui に届く。winit 0.31 には drag を cancel する API が無いので、窓の中の移動を取り消し、自窓の actions を空に
    する。OS の drag は離すまで続く。winit に `cancel_drag` (data source を destroy する) を upstream PR として出す。
- 修飾キーが drag の間に client へ届くか: niri は届く (smithay の DnDGrab は pointer の grab だけで keyboard focus を変えない [verified:
  smithay `input/dnd/grab.rs` に keyboard の扱いが無い])。KWin も届く (Esc 以外のキーは `ForwardInputFilter` で client へ。DnD の action は
  compositor が Ctrl → copy、Shift → move で別に選ぶ [verified: KWin master `src/wayland/datadevice.cpp` の `chooseDndAction`])。mutter は
  届かない (§8.2)。mutter は修飾キーを DnD の action に写すだけ (Shift → move、Ctrl → copy、Alt → ask の優先順 [verified: mutter
  `meta-wayland-data-device.c:360-372`])。
- §16 の決定 5 はこの帰結ごと選んでもらう。

### 8.4 X11 の経路 (P8 まで)

- X11 (P8 で消す): 送り側は今の `os_file_drag/xdnd.rs` と `cursor_over_foreign_window` による昇格を凍結して残す。受け側は P3 で winit 0.31 の
  X11 DnD (位置付き) に乗り換わり、中立 event を通る (§1.4 の drop 位置のバグもこれで直る)。winit-x11 の受け側には `translate_coords` の `.expect`
  による panic がある [verified: winit-x11 `event_processor.rs:498-502`]。P3〜P8 の間に実機で panic を観測したら `[patch]` を当てる。

## 9. daw_gui の変更

### 9.1 起動時の検査と劣化 (`display_backend.rs`。P8 以降は Wayland だけ)

X11 へ倒す道は無いので (決定 8)、足りないものは**起動を止めるもの**と**通知して劣化させるもの**に分け、どちらも黙って進めない。P4〜P7 の
opt-in の間は `DAW01_WINDOW_BACKEND=wayland` のときだけこの検査を通し、P8 で env ごと消す。

- **起動を止める** (stderr とログに理由を出して終了): Wayland に接続できない (`WAYLAND_DISPLAY` が無い)、`xdg_wm_base` (version ≥ 3、popup の
  reposition のため) か `wl_data_device_manager` (version ≥ 3) が無い。
- **通知して劣化** (起動時に 1 回、何が使えないかを出す):
  - `zwp_text_input_manager_v3` が無い → 歌詞欄などの日本語入力ができない。
  - `zxdg_exporter_v2` / `zxdg_importer_v2` が無い → エディタは本体に従属しない (Standalone)。
  - `xdg_activation_v1` が無い → 2 つ目の起動で本体が前面に出ない。
  - `wl_subcompositor` / `wp_viewporter` が無い、または Xwayland の実行ファイルが解決できない (§13.3) → エディタを開けない (plugin_host は `none`
    で動き、DSP は動く。§11)。
  - `zwp_linux_dmabuf_v1` version ≥ 4 (default feedback) が無い → GL のプラグインはソフト描画になる。
- WSLg の Weston には text-input-v3 / xdg-activation / xdg-foreign が無い [verified: weston-mirror 7fbf6931 `protocol/meson.build`] ので、上の
  規則で「日本語入力なし・エディタは従属しない」状態で動く。
- **検査では IME の有無は分からない**: niri は text-input-v3 の global を無条件に出す [verified: niri `src/niri.rs:2326`]。KDE では Virtual
  keyboard の KCM で fcitx5 を選ばないと text-input が IME につながらない [verified: fcitx5 wiki]。今 X11 (XWayland + XIM) で日本語が打てている
  構成でも、Wayland では歌詞欄の IME が黙って効かなくなりうる。docs/linux.md に compositor ごとの IME の設定を書き、P8 の実機 checklist で
  確かめる。

### 9.2 winit 0.31 への移行 (P3。X11 の挙動は変えない)

- `winit = "=0.31.0-beta.5"`。workspace の x11rb を 0.14 に上げる (winit-x11 と smithay にそろえる。P1 で smithay と一緒に入る)。
  `[workspace.dependencies]` の x11rb / wayland-* / calloop には、winit と smithay が使う feature の和を宣言する (§13.1)。
- **user event の廃止**: `AppEventSender { tx: mpsc::Sender<AppEvent>, wake: EventLoopProxy }` に置き換える。method 名は `send_event` のまま。
  drain は `proxy_wake_up` と `about_to_wait` の両方。影響は約 13 ファイル、ほぼ型と import。
  `BackgroundDispatcher` の trait とテストは変えない。
- **ApplicationHandler**: `resumed` → `can_create_surfaces`。`exiting` は消えたので、窓の状態の保存と `session_end::uninstall` を `drive_shutdown` の
  exit 直前へ移す。`run_app` は `Box<dyn ApplicationHandler>` を取るので、結末は `Rc<Cell<Option<_>>>` で取り出す。**`run_app` が Err で戻ったとき**
  (compositor の crash、niri のログアウト) も、保持している `RunnerState` から窓の状態を保存する (winit 0.30 はこの経路でも `exiting` を呼んで
  いたので、今は保存されている)。
- **改名**: Pointer* / SurfaceResized / `surface_size` / `Arc<dyn Window>` / CursorIcon の path など。`WindowEvent` は non_exhaustive になったので
  wildcard の arm を足す。`PointerEntered` の後に `PointerMoved` は来ないので、Entered の位置を Moved として流す。
- **中立の DnD event**: `FileHovered(PathBuf)` / `FileHoverCancelled` / `FileDropped(PathBuf)` を `FileDragEntered{pos}` / `FileDragMoved{pos}` /
  `FileDragDropped{paths, pos}` / `FileDragLeft` に作り替える。`input.rs` は hover の位置を pointer と別に持つ。`take_file_drop_in_rect` の契約は
  保つので、drop 先 (arrangement / chord lane / audio editor) は変えない。
- **clipboard の非同期化** (P3 で入れる設計だったが、P4 で作らないと決めた — §14 P4):
  - 今の paste は、そのフレームの文脈と同期して読む前提になっている (`ui/crates/ui/src/ui.rs:706-715` の `get_text`、`:2045` の
    `take_clipboard_paste`)。winit 0.31 の clipboard は非同期で、結果は focus のある窓へ `DataTransferReceived` として届く [verified: winit-core
    `event_loop/mod.rs:258-280, 375-399`]。payload は最大で約 4 MiB (`daw_gui/src/clipboard.rs:45`) なので数フレームかかりうる。
  - `PasteRequest { id, origin: Shortcut | Menu | TextInput, target }` を**要求した時点で固める**。target は、面と `is_pianoroll_active`、
    text widget の id とキャレット、時間の貼り付け先。受け取ったらその target に当てる。target が消えた・focus が移った・timeout のときは捨てて
    status に出す。呼び口は 4 系統: root の paste (`view/root.rs:853-857`)、時間の貼り付けの shortcut (`clipboard_ops.rs:269-272`)、メニュー
    (`menu_bar.rs:238-244`)、`text_input.rs:292-297`。状態は `ui/src/clipboard.rs` に置く。
  - `ClipboardProvider` は `Send` を要求しているので、winit の clipboard (event loop に結び付く) は UI thread の handle を channel で包んで実装する。
  - backend は X11 / Wayland とも winit 0.31 の clipboard (X11 にも実装がある [verified: winit-x11 `event_loop.rs:972-978`])。
- module: `runner/wake.rs` と `runner/dnd.rs` を新設し、runner.rs を減らす。

### 9.3 Wayland で置き換える X11 の機能

| 機能 | 今 (X11) | Wayland |
|---|---|---|
| 受け側 D&D | winit 0.30 の XDND | winit 0.31 の DnD (§8.1) |
| 外へのドラッグ | 自前の XDND source + QueryPointer による昇格 | slop を超えたら `start_drag` (§8.1、決定 5)。daw-ui platform には汎用の `start_drag(offers)` だけを足す |
| ジェスチャ推定 | QueryPointer | `EditorPointer` (§7.5) |
| preview 窓の親 | x11rb で `WM_TRANSIENT_FOR` (`view/preview_window.rs:109-178`) | `with_parent_window(本体)` (`xdg_toplevel.set_parent`) と `with_name(APP_ID)`。Wayland の set_visible は no-op なので「隠して作ってから見せる」の手順は P8 で X11 の経路と一緒に消す |
| rfd の親 | `OsWindow` が Xlib の handle を組む (`os_window.rs:38-60`) | `OsWindow` を `enum { X11, Wayland{surface, display} }` にする。**Wayland の variant は Copy にしない**。rfd 0.15 の portal 経路で ashpd が xdg-foreign で export する [verified: ashpd 0.11.1 `window_identifier/wayland.rs`]。寿命の規則は下の「FFI の寿命」 |
| 本体の export (エディタの親) | — | ashpd の `WindowIdentifier::from_raw_handle` を使う (v2 優先、`"wayland:<handle>"` から handle を取る) [verified]。本体の窓を作った直後に要求する。本体は Wayland では unmap しない (set_visible は no-op) ので、handle は本体の寿命の間有効。handle が届く前の open は `open_slot_gui` で **Pending** にする: 帳簿の状態を `Pending{deadline} \| Sent{title}` にし、handle が届くか 1 s で送る。Pending の間に toggle が押されたら CloseSlotGui を送らずに取り消し、`sync_plugin_editors` の対象からも外す (実際に起きうるのは起動直後の 1 往復の間だけ) |
| FFI の寿命 | — | export の識別子と guest queue の proxy は `RunnerState` が持ち、Drop に任せず `drive_shutdown` の exit の直前 (窓の状態を保存するのと同じ場所) で明示的に drop / destroy する。開いている file dialog の thread は、終了の手順で待つ (dialog が本体より先に閉じる前提は、別プロセスの portal dialog では成り立たない)。winit の display を閉じた後に guest の object が 1 つも残っていないことを debug assert で確かめる。Send の根拠 (libwayland の proxy はスレッド安全で、使うのは別 queue) を SAFETY コメントに書く |
| 窓の位置とサイズの保存 | 位置もサイズも | Wayland には位置が無い。`WindowState.x/y` と `PreviewGeometry.x/y` を `Option<i32>` にし、サイズと maximized だけを保存・復元する。`preview_geometry_of` は `outer_position()?` で始めるのをやめる (今は Wayland でサイズまで失う)。Wayland では `with_position` と `place_attrs_on_screen` を呼ばない (X11 で保存した位置を Wayland のモニタ座標と突き合わせてサイズを誤って縮めうる)。決定 4 |
| 前面化 (single-instance) | `focus_window` | §7.4 の token の転送。socket の書式を拡張する |
| clipboard | arboard (X11) | winit 0.31 の clipboard (§9.2) |
| smoke test の撮影 | x11rb の GetImage (`smoke_test.rs:552` 以降) | **プロセスの外から撮る**: sway headless の中で daw_gui を `--smoke-test` で起こし、`grim -T` (sway 1.12 の ext-foreign-toplevel-image-capture-source) で窓を撮って同じ判定にかける。smoke test の存在理由は「画面に見えているもの」を測ることなので、wgpu の readback は使わない。niri 26.04 には toplevel の撮影が無いので、Linux の smoke test はこの sway headless の経路だけにし、`make smoke-test` (中で `scripts/wl_headless.sh` を使う) を Linux の入口にする。CLAUDE.md の smoke test の手順は P8 で Linux の行を足す。GetImage は P8 で消す |
| frame pacing | — | present の直前に `pre_present_notify` を必ず呼ぶ (daw-ui の `WindowBackend` に口を足し、renderer が present の直前に呼ぶ)。present mode は今の AutoVsync (FIFO) のまま。P0 の計測で、これだけで隠れた窓の present が UI thread を止めないと分かった (§14)。隠れている間は `RedrawRequested` が止まる / 間引かれるので、tick など描画以外の処理を描画に乗せていないことを P4 で確かめる |
| app_id / アイコン | `with_name` を呼んでいない | `with_name(APP_ID)` を本体と preview に付ける。文字列とエディタの扱いは決定 11 |
| piano roll の warp | `set_cursor_position` | §7.6 |

### 9.4 daw_plugin_host を起こすときの引数と env (Wayland backend のとき)

- **引数の文法**: 今の main は引数を位置で解釈している (`nth(1)` がモードか pipe 名、`--editor-selftest` は `nth(2..4)`)。
  `--editor-shell <nested|none|x11>` は `startup.rs` の冒頭で (スレッドを起こす前に) args のどこにあっても取り除き、残りを今の位置解釈へ渡す。
  例: `daw_plugin_host --editor-shell nested --editor-selftest <path> [id] [秒]`。
  - `nested`: 入れ子の compositor でエディタを受ける (P8 以降の Linux の既定)。
  - `none`: エディタを開かない (open の要求には `EditorHostStatus::Degraded` で答える)。DSP とプラグインの読み込みは今のまま。nested が使えない
    ときの行き先 (§11)。env は触らない (プラグインが読み込み時に X に繋いでも、窓は出さない)。
  - `x11`: 今の直接 X11 の経路。P8 まで (daw_gui が X11 の間) の既定で、P8 で消す。
- daw_gui 側の spawn は daw_audio と共用の `spawn_sibling` なので、「env の変更」を引数で渡せるようにする (spawn の経路は 1 つのまま)。
- env の変更:
  - 外す: `WAYLAND_DISPLAY` / `XDG_ACTIVATION_TOKEN` / `DESKTOP_STARTUP_ID` / `GDK_SCALE` / `GDK_DPI_SCALE` / `QT_SCALE_FACTOR` /
    `QT_SCREEN_SCALE_FACTORS`。
  - 付ける: `DAW01_PARENT_WAYLAND_DISPLAY=<元の値>`、`GDK_BACKEND=x11` / `QT_QPA_PLATFORM=xcb` / `SDL_VIDEODRIVER=x11` (プラグインが起こす
    GTK / Qt の dialog を私設 X に出して、親を付けるため)。変えた変数の元の値は `DAW01_SESSION_<名前>` に退避する (下の shim が使う)。
- **プラグインが起こす子プロセス** (決定 10): JUCE はヘルプやマニュアルの URL を、プラグインのプロセスから fork した
  `/bin/sh -c 'xdg-open URL || x-www-browser … || firefox …'` で開き、子は env をそのまま継ぐ [verified: JUCE 8.0.4 `juce_Files_linux.cpp:207-243`]。
  まだ動いていないブラウザや PDF ビューアは私設の :N に出て、plugin_host の crash / respawn と一緒に落ちる (動いているブラウザは既存の
  instance に URL を渡すので、普段は session で開く [likely])。決定 10 (C) により、`daw_plugin_host` を `argv[0] = xdg-open` で呼ぶと
  退避した session の env に戻して本物の xdg-open を exec する multi-call にし、plugin_host は起動時に専用の dir (0700) に `xdg-open` の symlink を
  置いて PATH の先頭に足す。dialog は私設の X、URL と文書は session、と分かれる。
  - **原則**: プラグインの操作の一部 (ファイル選択などの dialog、インストーラ) は、プラグインと一緒に消える。私設の :N に出るので、plugin_host が
    落ちると Xwayland ごと接続を失って終わる。URL と文書は「プラグインの付属物」ではなく、ユーザーのいつものアプリで開くので残る (既に動いている
    ブラウザのタブはどの方式でも閉じられない)。
- scan / probe の使い捨てプロセスは窓を出さないので、session の env のまま。

## 10. IPC と model の変更

### 10.1 PluginCommand

```rust
// 変更: OpenSlotGuiEmbedded (今: common/src/protocol.rs:1208)
OpenSlotGuiEmbedded {
    device: DeviceAddr,
    title: String,
    geometry: Option<EditorWindowGeometry>,
    owner: Option<EditorOwner>,          // 旧 owner_main_window: Option<PlatformWindowHandle>
}

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub enum EditorOwner {
    /// X11 の Window。今の PlatformWindowHandle のまま。P8 で消える。
    Native(PlatformWindowHandle),
    /// daw_gui 本体を xdg-foreign v2 で export した handle。保存しない。
    XdgForeign(XdgForeignHandle),
}
```

- `XdgForeignHandle(String)` は、decode の後に「256 byte 以下、ASCII の graphic 文字だけ」を検証する。短い識別子なので blob-less の不変条件 (2) は守られる。
- open 用の activation token は持たない (§7.4)。
- `PlatformWindowHandle` と `owner_main_window` は消した (2026-12-26)
  (`OwnerBinding::OwnedBy` の X11 の `WM_TRANSIENT_FOR` の経路も一緒に)。

### 10.2 PluginEvent (追加)

```rust
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub enum EditorHostStatus { Nested, Degraded(EditorHostFault) }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum EditorHostFault {
    XwaylandNotFound, XwaylandSpawnFailed, UpstreamConnectFailed, // set_var の前に分かる → none (§11)
    ReadyTimeout, XwaylandLost, ShellPanic,                       // 致命: plugin_host が終わり、none で起こし直す
    UpstreamLost,                                                 // 回復できる (次の map で接続し直す)
    Disabled,                                                     // none で起こされた (直前の致命の続き)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum EditorNoticeKind { DmabufRejected, ImeUnavailable }
```

- `EditorPointer { device: DeviceAddr, pressed: bool }`: §7.5。`project()` は `Some(device.project)`。
- `EditorHostStatus(EditorHostStatus)`: 起動時と変化したときに送る。`project()` は None。
- `EditorNotice { device: Option<DeviceAddr>, kind: EditorNoticeKind }`: 1 回だけの通知 (dmabuf を compositor が受け取れずエディタを閉じた /
  プラグインの IME が使えない)。

### 10.3 model

- `EditorWindowGeometry { x: i32, y: i32, width, height }` (`common/src/model.rs:455-473`) を次にする:
  `{ #[serde(default)] x: Option<i32>, #[serde(default)] y: Option<i32>, width, height, #[serde(default)] scale: Option<f64> }`。
  古い project はそのまま Some / None として読める (旧 JSON を読む test を 1 本足す)。
- **位置のまとめ方**: daw_gui は受け取った位置が None なら保存済みの位置を消さない (X11 で保存した位置を残す)。
  plugin_host は位置が Some で、かつ P8 までの X11 のときだけ当てる。
- **サイズの単位**: 今の width / height は物理 px で、どの倍率で測ったかを持たない。nested の Upscale では X の px は論理 px、Sharp では device px に
  なるので、X11 の HiDPI で保存したサイズを Upscale で当てると 2 倍の大きさで開く。保存時の px と倍率 (`scale`) を組で持ち、当てるときに
  論理 px を介して換算する。`scale` の無い古いデータは 1.0 とみなす。backend をまたいだ換算の単体テストを足す。

### 10.4 その他

- 変更はすべて既登録の `common/src/protocol.rs` と `model.rs` の中に収めるので、`WIRE_SOURCES` の追加は要らない。`EditorOwner` などを別ファイルへ
  切り出すなら `common/build.rs` の `WIRE_SOURCES` に必ず足す (不変条件 7)。fingerprint が変わるので `make build` で 3 exe をそろえる。
- wire に載せないもの: daw_plugin_host の CLI `--editor-shell nested|none|x11` (§9.4)。DISPLAY はプラグインを読み込む前に決まっている必要があるので、
  handshake では遅い。
- P9: plugin DB の `has_embedded_gui: bool` を `gui_apis: GuiApiSet` (X11Embed / ClapWaylandFloating / ClapWaylandEmbed / Vst3WaylandSurface) にする。
  plugin_db は wire ではないが、DB の schema の版を上げて再 scan させる。

## 11. 障害の扱い

壊れ方を少数の決まった形にまとめ、黙って劣化させない。X11 へ倒す道は無い (決定 8) ので、エディタを出せないときの行き先は `none`
(エディタだけを止め、プラグインの読み込みと DSP は動かす) にする。

| 起きること | 扱い |
|---|---|
| **set_var の前に分かる失敗** (Xwayland の実行ファイルが無い、全番号が埋まっている、接続 B が張れない / 必須の global が無い) | DISPLAY に触らず、同じプロセスのまま `none` で動く。`Degraded(fault)` を送り、daw_gui が 1 度だけ理由付きで通知する (例: 「Xwayland が見つからないのでプラグインの画面を開けません」)。次の respawn でも nested を試す (判定は安い) |
| **set_var の後、Ready の前の失敗** (Xwayland の即死、3 s 以内に Ready が来ない、`start_wm` の失敗) | もう session の env へは戻せない (Rust 2024 の `set_var` はスレッドが無いときしか安全でない)。`Degraded(ReadyTimeout \| XwaylandSpawnFailed)` を pipe へ flush → log の guard を drop → 固有の exit code で `_exit` (今の `terminate_wedged`、`plugin_thread.rs:110-128` と同じ形)。daw_gui は、直前に致命の `EditorHostStatus` を受けた切断では `note_crashed` をせず、crash-loop の記録にも数えず、すぐ `--editor-shell none` で respawn し、その session の間は none のままにする (同じ失敗で起動を繰り返さない)。通知には理由と「再起動で再び試す」旨を出す |
| **Ready の後の Xwayland の死 / wl-shell の panic** | wl-shell は `catch_unwind` で包み、panic と Xwayland の死を `ShellEvent::Fatal` で plugin-main へ送る。扱いは上の行と同じ (`XwaylandLost` / `ShellPanic`)。ただしプラグインの Xlib の IO error handler が先にプロセスを exit させうる。そのときは通常の crash 扱いになり、帰属が誤りうる (§17)。signal を block して起こすので (下の行)、この経路はバグか crash のときしか起きない |
| **接続 B の喪失** (session の compositor が居なくなった) | 本体の窓も失われていて、daw_gui は未保存の曲の控えを書いて終わる。plugin_host は窓もプラグインの fd / タイマーも止め、控えに入れる state の要求 (`RequestAllStates`) にだけ答え、daw_gui が終わるか上限 (`SESSION_LOST_LIMIT`) で `_exit` する。その間は私設の Xwayland を残す (止めると、プラグインの Xlib が `exit(1)` を呼ぶ)。protocol error で切られただけなら compositor は生きているので、上の Xwayland の死と同じ扱い |
| **dmabuf の親での import の失敗** | そのエディタだけ: 描画を止めて既存の close 経路で閉じ、`EditorNotice{DmabufRejected}` を 1 回送る。接続 B は残る (§6.1) |
| **ログアウトの SIGTERM** | plugin_host は今と同じく生き残る (r.md #61、`common/src/client.rs:17-23` の no-op handler)。私設の Xwayland は X server の流儀で SIGTERM / SIGINT に GiveUp、SIGHUP に AutoResetServer を入れる [verified: xserver `os/connection.c:296-299`] ので SIG_IGN を継承させても効かない。そこで **`XWayland::spawn` の直前に main thread で `pthread_sigmask(SIG_BLOCK, {SIGTERM, SIGINT, SIGHUP})` を掛け、spawn の直後に元へ戻す**。Xwayland は fork 時の mask を継承し、OsReleaseSignals も継承した mask へ戻すだけなので block されたままになる [verified: `os/utils.c:1225-1254`]。mask を戻すので、後でプラグインが起こす子プロセス (ブラウザなど) には影響しない。process group は変えない (job の group SIGKILL は届く) |
| **plugin_host の crash / kill -9** | 入れ子の socket が閉じ、Xwayland は Wayland の EOF で exit する [verified: xserver `hw/xwayland/xwayland-screen.c:71-84, 499-514` の `xwl_read_events` → `xwl_give_up`]。PDEATHSIG は使わない (`job.rs` に記録してあるとおり、親はスレッド単位で効く)。P1 で kill -9 テストする |
| **特定のプラグインが nested で壊れる** (yabridge は root の `_NET_ACTIVE_WINDOW` と XQueryPointer で辿る XDND proxy で focus と D&D を自前で処理し、Wine の子プロセスも DISPLAY=:N を継ぐ) | DISPLAY はプロセス全体に掛かるので、プラグイン単位の逃げ道は無く、X11 へ逃げる道も無い (決定 8)。nested の側を直す。P6 の実機 sign-off で yabridge を確かめ、壊れていれば P8 の前に直す (§17) |
| **古い lock** | smithay の `X11Lock::grab` が pid の生死を見て回収する [verified: smithay `x11_sockets.rs:52-116`]。自前では持たない |

`-terminate` 対策の keepalive 接続は入れない。Xwayland が終わるのは client が 0 になったときだけで、smithay の XWM の接続が数に入る
(smithay は XFixes の ClientDisconnectMode を設定しない) [verified: xserver `dix/dispatch.c:3536, 3567`]。

## 12. X11 の経路の方針

- Wayland 専用にする (決定 8)。P8 までは今の X11 の経路が日常の経路なので、P3 の移行で壊さない (P3 の実機 sign-off)。ただし
  X11 にだけ効く改良は足さない (ジェスチャ推定は QueryPointer のまま、送り側の xdnd.rs も凍結)。P8 で次を消す: daw_gui の `with_x11()`、
  `os_file_drag/xdnd.rs` (541 行) と `cursor_over_foreign_window`、preview の x11rb の transient、`OsWindow` の Xlib の variant、smoke test の
  GetImage、plugin_host の `--editor-shell x11` と `OwnerBinding::OwnedBy` の X11 の経路、`PlatformWindowHandle` の X11 の variant。winit は
  x11 の feature を外し (`default-features = false` で wayland の feature だけ)、daw_gui の依存から x11rb を外す (plugin_host は :N のコンテナに
  x11rb を使い続ける)。GNOME 50 と Plasma 6.8 も X11 session をやめる [likely]。Xfce / i3 / MATE / xrdp / X 転送の利用者は対象外になる。

## 13. 依存

### 13.1 追加 / 更新

| crate | 版 | 理由 | license |
|---|---|---|---|
| winit | `=0.31.0-beta.5`。P8 で x11 の feature を外す | §4.4、§12 | Apache-2.0 (今と同じ) |
| smithay | git、40 桁の rev で固定 (master、XDND bridge を含むもの)。`default-features = false`、`["wayland_frontend", "xwayland"]` | §4.3 | MIT [likely] |
| smithay-client-toolkit | winit-wayland と同じ 0.21 | 親側 | MIT [verified: 0.20 の Cargo.toml] |
| calloop | 0.14 | wl-shell の event loop | MIT [verified] |
| x11rb | 0.13 → 0.14 | winit-x11 と smithay にそろえる。arboard を外すまでは 0.13 も並ぶ | MIT OR Apache-2.0 [verified] |
| tiny-skia | 既存 (sctk-adwaita 経由で lock にある) | 自前の titlebar | BSD-3-Clause [verified] |
| zbus | 既存 (rfd 経由) | fcitx5 の橋渡し | MIT [verified] |
| ashpd | 既存 0.11.1 (rfd 経由) | 本体の export | MIT [verified] |

- feature の統一: smithay の `xwayland` は x11rb に `composite` / `randr` / `res` / `sync` を足し、wayland-protocols(-wlr) に `server`、rustix /
  getrandom / profiling / tracing にも feature を足す。`cargo build -p daw_gui` と `make build` (editor_shell を含む) で daw_gui の木の feature が
  ずれる [verified: P1 は 8 crate、2026-12-29 は 6 crate。`cargo tree --target x86_64-unknown-linux-gnu`]。cargo は実行ファイルを feature の
  hash ごとに別に残し、`target/debug/daw_gui` は hardlink を張り替えるだけなので、行き来するだけでは作り直さない。**ただしコードを変えると、
  どちらもビルドし直す**。だから `make run` は `cargo run -p daw_gui` を使わず、`make build` の exe をそのまま起動する。増えるのは
  smithay が使う分の口だけで、daw_gui の動きは変わらない。daw_gui に smithay の server 側の feature を背負わせて揃えることはしない。

### 13.2 供給元とライセンスの検査

- smithay の git 依存は daw_01 で初めて。今の `deny.toml` には `[sources]` が無く、`cargo deny check sources` はどこからも呼ばれていない
  [verified: Makefile:383, 407]。書くだけでは何も強制しないので、P1 で次をそろえる:
  - `deny.toml` に `[sources]`: `unknown-git = "deny"`、`allow-git = ["https://github.com/Smithay/smithay"]`。コメントに「何を / なぜ / どうなったら
    見直すか」を書く (見直すのは、crates.io に XDND の bridge 入りの smithay が出たとき)。
  - `make audit` に `cargo deny --all-features check sources` を足す (audit は cargo-deny を必須にしており、Cargo.lock を変えれば gates の監査スタンプ
    検査で必ず audit が走る)。
  - ネットワークも cargo-deny も要らない検査として、`scripts/lockfile_guard.py` に「Cargo.lock の `git+` の source は allowlist の URL に限り、fragment に
    40 桁の commit があること」を足す (gates で毎回走る)。
  - Cargo.toml では `rev = "<40 桁の sha>"` で固定し、branch は指定しない。rev を上げるのは phase の区切りだけ。
- ライセンス: 自前の `scripts/dep_licenses.py` と THIRD-PARTY-NOTICES.md は `x86_64-unknown-linux-gnu` の依存グラフを見る。

### 13.3 Xwayland の実行ファイル

- smithay は `Command::new("Xwayland")` で名前を決め打ちにし、env は PATH と XDG_RUNTIME_DIR だけを残して envs を最後に足す [verified: smithay
  `xserver.rs:224, 245-253`]。std の `Command` は、env で PATH を設定するとその PATH で探す。
- 解決の順: `DAW01_XWAYLAND` (Xwayland という名前の実行ファイルがある**ディレクトリ**。spawn の envs で PATH の先頭に足す) → PATH。どちらにも無ければ
  plugin_host は `none` で動き、エディタを開けない旨を理由付きで通知する (§11)。
- この機械では PATH に Xwayland が無い (xwayland-satellite の wrapper の中にしか無い) [verified]。flake の devShell に xwayland を足す (P1)。
  devShell の外から起動して見つからなければ、上の通知が出る。

### 13.4 起動の手順 (nested のとき、`startup.rs`)

DISPLAY はプラグインが読み込まれる前に決まっている必要があり、Rust 2024 の `set_var` はスレッドが無いときしか安全でない。smithay は lock の取得と
socket の bind を必ず自分で行い、外で確保したものを受け取る API を持たない [verified: smithay `xserver.rs:119-217`、`x11_sockets.rs:11-45`]。
`X11Wm::start_wm` が要る `XWaylandClientData` も spawn の中でしか作れない [verified: `xserver.rs:463-469`、`xwm/mod.rs:999`]。そこで
daw_plugin_host は `#[tokio::main]` をやめて同期の `fn main` にし、**main thread しか無い間に**次を順に行う:

1. 接続 B を張り、registry で必須の global を確かめる。失敗したら DISPLAY に触らず `none` へ (§11 の 1 行目)。
2. 入れ子の `Display::new()`。
3. `pthread_sigmask(SIG_BLOCK, {SIGTERM, SIGINT, SIGHUP})` → n = 32, 33, … について `XWayland::spawn(&dh, Some(n), envs, extra_args,
   open_abstract_socket = true, …)` を成功するまで呼ぶ → mask を元に戻す。
   - `AddrInUse` (lock が生きている、abstract 名を別ユーザーや kill -9 の後の古い Xwayland が持っている) なら次の n。x11rb / libxcb は abstract を
     先に試すので、`false` にすると他人の server へ接続を奪われうる [verified: x11rb-0.13.2 `rust_connection/stream.rs:170-181`]。
   - smithay の自動選択 (`None`) は 0..=32 しか探さないので使わない。
   - `NotFound` などそれ以外のエラーは `none` へ。
   - アクセス制御は Xwayland 自身が持つ: `-auth` なしのとき local の接続を自分の uid に限る (`LocalAccessScopeUser`)。別 uid の接続は abstract socket
     でも SO_PEERCRED で拒まれる [verified: xwayland-24.1.4 `hw/xwayland/xwayland.c:461`、`os/access.c:264-276, 349-361, 1548-1568`]。`-auth` /
     `XAUTHORITY` は足さない (足すと §7.2 の fcitx5 が繋げなくなる)。
4. `set_var("DISPLAY", ":n")`。debug build では、この時点でスレッドが 1 本しか無いこと (`/proc/self/task`) を assert する。
5. wl-shell の thread を起こし、Display / XWayland / Client / 接続 B を move する (`Send` であることは P1 の最初に compile で確かめる)。
6. その後で log、tokio の runtime、handshake、plugin-main を起こす。1〜5 で起きたことは buffer しておき、log の初期化の後に書く。
7. plugin-main は `ShellEvent::Ready` が来るまで :N に触らない (接続 C を作らず、GUI の open と `LoadSong` の読み込みを保留する)。Ready の前に :N へ
   繋ぐと X の handshake で止まる。3 s 以内に Ready が来なければ §11 の 2 行目。handshake (Hello) は Ready を待たない。

Xwayland は nested のプロセスでは起動時に必ず立つ (エディタを開かなくても)。`#[tokio::main]` の撤去は probe / scan / ara-selftest / editor-selftest /
load-bench を含む全モード・全 OS の起動に入る (§14 P1 の検証)。

## 14. 段階

各段階の終わりでアプリは動き、既定の動作 (X11) は P8 まで変えない。P8 で Wayland 専用に切り替え、X11 の経路を消す (決定 8)。見積もりは
実コード行。文書の更新は、変わる段階で行う (古い手順でデバッグを誤らせないため)。

### P0 下ごしらえ: 既存のバグ 2 件、main.rs の分割、frame pacing の計測 (約 100 + 移動)

- `daw_plugin_host/src/main.rs` を `startup.rs` / `editor_host.rs` に分割する (移動だけ。§3.3)。
- HostNotify の後に `loop_wake` を叩く。closure ごとに足さず、`main.rs:734` の `notify` helper が返す sender を「send したら起こす」型で包んで 1 か所で
  済ませる。
- ChildDisconnected で plugin_host を respawn するとき `open_plugin_guis` を clear する。
- **frame pacing の計測** (コードは書かない): daw-ui の example は今でも niri 上で Wayland ネイティブに出る (`winit_backend.rs:228` の `EventLoop::new()`、
  同じ renderer、AutoVsync)。niri + NVIDIA で、窓を画面外の列 / 別の workspace へ動かしたとき UI thread が present でどれだけ止まるかを測る。niri は
  画面外の surface にも約 1 秒ごとに frame callback を送る [verified: niri `src/niri.rs:189-192`]。同じものを pixman の sway + lavapipe でも回して
  §17 の未解決 3 に答え、WSI (NVIDIA / Mesa) の差を記録する。止まるなら、present の置き場 (別スレッド、または Mailbox + 自前の pacing) を P4 の設計に入れる。
- **計測の結果 (2026-12-13)**: wgpu 29.0.3 + winit 0.30.13 の小さな probe (AutoVsync、描き続ける) で、窓を別の workspace へ移して測った。

  | 環境 | `pre_present_notify` なし | あり |
  |---|---|---|
  | niri 26.04 + NVIDIA 620.85 (RTX 3070、60 Hz) | 隠れている間、present が毎回約 1,000 ms 止まる (niri の約 1 秒ごとの frame callback を待つ) | present は最大 7.5 ms。`RedrawRequested` が約 1 秒に 1 回に間引かれるが、UI thread は空く |
  | sway 1.12 headless (pixman) + lavapipe | 隠れている間ずっと present が止まる (12 s で 1 回の present が 12,008 ms) | present は最大 2.4 ms。隠れている間は `RedrawRequested` が来ない。戻すとすぐ 60 fps |

  結論: 別スレッドの present や自前の pacing は要らない。`pre_present_notify` を必ず呼ぶ (§9.3)。present mode はどちらも Mailbox を出すが、
  変えない (FIFO のままで止まらないため)。
- 検証: `cargo test -p daw_plugin_host --bin daw_plugin_host host_notify_wakes_plugin_main` (別スレッドから積み、poll が戻ること)、
  `cargo test -p daw_gui --lib child_disconnected_clears_open_guis`、`make arch-lint`。

### P1 editor_shell の spike: エディタ 1 枚 + 最小の popup + テスト基盤 (約 3,100: editor_shell 2,300、startup 200、基盤 600)

- 目的: 最も危ない部品を、daw_gui 抜きで端から端まで動かす。X11 のエディタ 1 枚を、私設 rootless Xwayland と smithay X11Wm 経由で Wayland の
  toplevel として出し、マウス・キーボードで操作でき、**JUCE の 2 段メニューが正しい位置に出る**ところまで。親付けはしない (Standalone)。niri は
  親なしでリサイズできる窓をタイルにするので、compositor の configure (R08) の最小の経路も P1 に含める。
- 作るもの: `editor_shell` (calloop のスレッド、§13.4 の起動手順、最小の XwmHandler、入れ子の global、`set_client_max_buffer_size`、shm の素通し、
  親側の toplevel と viewport、frame / release の中継、map 前の frame done の合成、pointer / keyboard の中継、focus → X focus、`WM_DELETE_WINDOW`、
  hints → min/max、override-redirect → xdg_popup の最小形を**木の規則ごと** (§6.4)、`wire_str`、`catch_unwind`)。daw_plugin_host の同期 `fn main`、
  `--editor-shell nested`、`shell_link.rs`。daw_gui からは届かない (`--editor-selftest` からしか使わない) が、`#[tokio::main]` の撤去は全モードに入る。
- 基盤 (§15): `scripts/wl_headless.sh` / `scripts/test_wayland.sh`、`make test-wayland`、試験用の X client、devShell の追加物。
- 依存の作業: smithay の git、sctk 0.21、calloop 0.14、x11rb 0.14 が Cargo.lock に入るのはこの段階なので、`make audit` / `make license-check`、`deny.toml` の `[sources]`、`lockfile_guard.py` の git の検査をここで済ませる (§13)。feature の和は揃えない (§13.1)。`TEST_PKG_NAMES` と `members` に editor_shell、`arch_lint.sh` の `rs_dirs` と
  common 依存の検査に editor_shell を足す。CLAUDE.md の Development Workflow に `make test-wayland` を 1 行足す。
- 自動の検証 (`make test-wayland`): 私設の sway headless の中で、試験用の X client (既知の色の 400x300 の窓) を出し、
  - toplevel が 1 枚あって app_id が正しい / `grim -T` の画素が正しい / 仮想ポインタのクリックが正しい座標で X に届く / ✕ で `WM_DELETE_WINDOW` が届く /
    override-redirect の窓が親の外まで描かれる、
  - **popup の寿命**: tooltip を出したままメニューを閉じる、popup を開いたままエディタを閉じる、で接続 B が切れない、
  - **文字列**: NUL を含む `_NET_WM_NAME` と 8 KiB の `_NET_WM_NAME` を付けた X 窓を出しても wl-shell が落ちず、title は切られる、
  - **signal と寿命**: plugin_host と Xwayland に SIGTERM を送っても両方残り、Shutdown で両方終わる。plugin_host を kill -9 すると 1 秒以内に Xwayland が消える、
  - reparent の下で plugin-main の ConfigureNotify と座標の扱いが変わらない。
- 回帰: `--probe-vst3` / `--probe-clap` / `--scan-plugins` / `--ara-selftest` / `--load-bench` と通常起動 (既存の起動系テスト 1 本)、`make arch-lint`。
- 実機: niri で `daw_plugin_host --editor-shell nested --editor-selftest <Surge XT>` / Vital を開き、2 段メニューも含めて目視で sign-off。
- **状態 (2026-12-13)**: 実装と自動の検証は済み、実機の sign-off 待ち (未 commit)。`make test-wayland` は editor_shell 3 本
  (画素・app_id・クリック座標・✕・親の外の override-redirect / popup の寿命 / NUL と 8 KiB の title)、daw_plugin_host 5 本 (SIGTERM に耐え
  kill -9 で Xwayland が 1 秒以内に消える / 普通の終了で両方終わる / 親に繋げないと none / reparent の下のホスト起点リサイズがプラグインに届く /
  Surge XT の 2 段メニューが 1 段目に接して出て compositor にずらされない) がすべて通る。エディタ役は x42 fil4 (LV2 の X11 UI) と Surge XT
  (devShell が `DAW01_TEST_LV2_X42` / `DAW01_TEST_CLAP_SURGE` で渡す)。回帰は `--probe-clap` / `--scan-plugins` / `--load-bench` と
  daw_gui の起動 (device_chain_smoke)、`make clippy` / `arch-lint` / `license-check` / `audit`
  (sources の canary で発火も確認)。`--ara-selftest` は手元に ARA のプラグインが無く、引数の解釈まで。

### P2 D&D の spike (約 900)

- 目的: 先例が無く、入れ子の設計を選んだ理由の中心でもある D&D の bridge を、P3 以降に積む前に確かめる。
- sway headless の上で 2 つの向き:
  - Wayland → X: GTK3 の dragon-drop を Wayland で起こして source にし、`ParentOfferSource` と合成の drag (または `DndFocus` を直に呼ぶ形) を通して、
    試験 X client が XdndDrop と uri-list を受ける。X の target が拒否したとき接続 B が切れない (finish の条件、§8.1)。
  - X → Wayland: 試験 X client の XDND source から `ParentHandoff` を通り、dragon-drop の target が受ける。
- 合否の基準: 両方向で path が届き、どちらの失敗でも接続 B が残ること。Wayland → X が成り立たなければ §8.1 の fallback (drop の時点で一度に送る) に、
  X → Wayland が成り立たなければ catcher 方式に切り替え、§8.1 を書き換える。
- `XdndStatus` → `Source::accepted` の upstream patch をここで出し、merge までの時間を稼ぐ。
- **状態 (2026-12-13、実装と自動の検証は済み)**: 両方向とも**合成の drag を使わず、`DndFocus` を直に呼ぶ形 / `DnDGrab` に Handoff の focus を渡す形**で成り立った
  (`editor_shell/src/dnd.rs` / `focus.rs`)。`make test-wayland` の 4 本: Wayland → X で uri-list が届く / 受け手が拒む・XDND を話さない窓・落とさずに
  外へ出る、のどれでも接続 B が切れず次の drag が通る / X → Wayland で path が届く / 外の何もない所で離しても接続が切れない。
  - Wayland → X: `ParentOfferSource` は §8.1 の通り。finish の条件を満たしたときだけ `offer.finish` する。XWM が `accepted` を呼ばない件は
    pin した rev でも同じ (`handle_status`) で、エディタのどこの上でも accept のカーソルが出る。受け手の拒否は drop の後の `cancel` で分かる
    (試験で確認)。**upstream への patch の提出はユーザーの操作が要るので未提出** (外部への公開になる)。
  - X → Wayland で**設計に無かった事実**: smithay の XWM の proxy は `Source::choose_action` が None のあいだ `XdndStatus` で「受けない」と返し、X の source は
    release で XdndDrop ではなく XdndLeave を送る (drag は成立せず cancel)。親へ drag を渡した後は X の grab に motion が届かず XdndStatus は最初の 1 回だけ
    なので、**渡す前に `choose_action(Copy)` を呼んでおく**必要がある (`handoff_enter`)。親の drag の release は入れ子へ来ないので、結末
    (dnd_dropped / cancelled) で入れ子の pointer に release を合成して `DnDGrab` と X の source を終わらせる。この間は親の pointer の leave で
    focus を外さない (外すと `DnDGrab` が offer を捨てて必ず cancel になる)。
  - 既知の穴: Handoff の判定は「button を押したまま、その toplevel の矩形の外」なので、popup (別の親 surface) の上は外と読む。JUCE の menu 項目を drag する
    ような操作は P6 で見直す。HiDPI の比は P6。
  - 試験の道具は dragon-drop (GTK3、nixpkgs)。`GDK_BACKEND=x11` を付けると X 側の source になる。

### P3 winit 0.31 へ移行 (挙動は変えない)、DnD の中立 event、clipboard の非同期化 (約 1,100)

**状態 (2026-12-13)**: 移行と DnD の中立 event は実装・自動検証済み (未 commit、branch `wayland-p3`)。clipboard の非同期化は **P4 へ移した**
(下の「P3 で入れなかったもの」)。実機 sign-off (niri の X11) 待ち。
- 入れたもの: `AppEventSender` (`daw_gui/src/app_event_sender.rs`、`runner/wake.rs`)、`ApplicationHandler` の移行 (`can_create_surfaces`、`exiting` を
  `save_state_on_exit` へ)、pointer 系の改名、`FileDragTracker` と中立の `FileDrag{Entered,Moved,Dropped,Left}` (位置つき)、IME は
  `request_ime_update`、examples の追随、`DAW01_WINDOW_BACKEND=wayland` の opt-in (Wayland backend は
  描画と入力の検証用)。flake に libXfixes / libXext (winit-x11 0.31 の dlopen)。
- 検証: `make check` / `clippy` / `arch-lint` / `audit` / `license-check` / `build`、`make test-wayland` 13 本
  (新規: `daw_gui/tests/wayland/wayland_dnd.rs` — 外のアプリ dragon-drop から daw_gui 本体の窓へ WAV を drop し、本体が受けて取り込むまで)。
  daw_gui を winit の Wayland backend で起こした画面 (私設 sway、描画・メニュー・取り込み) も目視した。
- **P3 で入れなかったもの**: (1) clipboard の非同期化: arboard が X11 で動き続け、Wayland backend は opt-in の間は arboard の経路で足りる。
  非同期の contract は、実際に非同期の backend (winit の clipboard) をつなぐ P4 で作るほうが、同期で完了する backend に対して作った contract を
  後で作り直すより確実 (§9.2 の設計はそのまま)。(2) x11rb 0.14 への揃え: lock に 0.13 と 0.14 が共存している (実害は無い。0.13 を引く依存を特定して
  別 commit)。(3) `OwnDragSession`: P6/P7 の外へのドラッグと一緒に。
- **検証で踏んだこと**: 私設 sway の検証が日常の `~/.local/share/daw_01` の `window_state.json` と autosave を上書きした (`wl_headless.sh` が XDG_DATA_HOME
  等を私設にするよう直した)。`DISPLAY` が未設定のとき `:0` に落とすと日常の X に窓が出る (私設の検証では必ず unset)。

- §9.2 の移行、ui platform / winit_backend の移行、examples の追随。x11rb 0.14 への移行は**独立した commit** にし、plugin_host の X11 のコードを
  単独で切り分けられるようにする。
- 中立の DnD event に位置を持たせる (Wayland の受け側の土台。X11 の drop 位置のバグ (§1.4) もこれで直る)。`OwnDragSession`
  (P8 までの X11 の同期 loop の版。loop の前に開き、loop の後に閉じる)。
- clipboard の非同期化 (`PasteRequest`、§9.2)。
- X11 にだけ効く改良は足さない (§12)。
- 文書: ui/CLAUDE.md (イベント dispatch の idiom と winit 0.31 の罠)、debug-ui / debug-gui skill。
- 検証: `make check` / `clippy` / `arch-lint` / `audit` / `license-check` / `build`。ui の input の単体テスト
  (DragMoved が位置を更新し、Dropped が直前の位置を使う)、clipboard の単体テスト (受け取る前に hover が動いても、要求したときの面に貼る)。
  `--smoke-test` (今の X11 の GetImage)。
- 実機 sign-off:
  - **今の日常の経路 (niri + satellite の X11)**: #36 / #49 / #65 / #160 / #141、リサイズの両方向、close、LV2 の X11UI、2 段メニュー、
    clipboard。P8 までこれで作業するので、壊していないことを確かめる。

### P4 daw_gui の Wayland backend (opt-in。既定は X11 のまま) (約 1,300)

- `DAW01_WINDOW_BACKEND=wayland` で daw_gui を Wayland ネイティブにする。**外部アプリからの drop (今の不具合) はここで直る** (opt-in の間)。
  §9.1 の起動時の検査と劣化の通知、§9.3 の置き換え (app_id、サイズだけの保存、preview の親、rfd の親と FFI の寿命、activation と前面化、
  frame pacing、外へのドラッグ、`make smoke-test` と sway headless の撮影) をそろえる。
- `daw_gui --script --gui` に `--mute` を足す (`make test-wayland` が `--gui` で daw_gui を起こすため)。
- **この段階で後退するもの** (opt-in の間だけの開発用の状態。ログにも出す): エディタは session の Xwayland に親なしで出る (niri では新しい列)、
  クリップ → エディタの drag (#141) とエディタ → 本体の drag は satellite で途切れる。owner は必ず None で
  送る (Wayland の handle を X の Window id として送ると「taskbar から隠す」不変条件が壊れる)。これを test で守る。
- 文書: verify-app skill に Wayland での起動手順。
- 検証 (`make test-wayland`。daw_gui を `--script x.js --gui --mute` で起動する): helper client が uri-list を drop → `inspectSongJson` でクリップが
  その位置の track に入る。クリップを helper の target へ drag → 素材のパスが届く。窓の中の移動でクリップが動く。受け手が finish しないドラッグで
  取り消しが二重に走らない (§8.2)。preview が親付きで開く。2 つ目の起動で token を渡すと本体に focus が移る。`--smoke-test` が exit 0 (`grim -T`)。
  別 workspace へ動かしても tick が止まらない。clipboard の往復。owner が None で送られる。
- mutter / KWin: `mutter --headless` と `kwin_wayland --virtual` の上で、本体の起動、外部からの drop、2 つ目の起動の activate を確かめる (任意ではない)。
- 実機: niri + NVIDIA で、P0 で測った frame pacing を本番の daw_gui で測り直す。niri でファイラから drop して sign-off。

**P4 の状態 (2026-12-13、未 commit・branch wayland-p3 の上)**: 実装・自動検証済み。
- 入れたもの: `display_backend` (`DAW01_WINDOW_BACKEND`、app_id `io.github.quek.daw_01`)、起動時の global 検査 (必須が欠ければ起動を止め、任意は劣化をログ)、
  `window_state` の x/y を `Option` に、preview の `xdg_toplevel.set_parent`、`pre_present_notify`、`--mute`、
  2 つ目の起動の activation (token を socket で運び、本体が winit の `wl_display` 上の専用 queue で `xdg_activation_v1.activate`。token が無ければ
  `request_user_attention`。子へ `XDG_ACTIVATION_TOKEN` を渡さない)、`--smoke-test` の Wayland 撮影 (`ext_foreign_toplevel_list_v1` + 外部の `grim -T`)。
- **clipboard は設計から変えた**: winit の非同期 clipboard (`PasteRequest`) は作らず、arboard の `wayland-data-control` で Wayland を直接読み書きする
  (同期の `ClipboardProvider` のまま)。理由: P4 の目的 (外部 drop と往復) は満たせ、非同期の contract は 4 つの呼び口に及ぶ割に得るものが無い。
  代償: data-control を出さない compositor (mutter) では X11 (Xwayland) へ落ちる。**mutter / KWin の確認で落ちるなら、そのとき非同期化へ戻る** (見直しはこのイベントで)。
- rfd の親: Wayland の窓は `native_window_id` が `None` なので親なしで開く (owner が `None` で送られる不変条件もこれで守られる)。窓の外への drag は Wayland では出ない (no-op、P7)。
- 検証: `make test-wayland` に `wayland_clipboard` (wl-copy / wl-paste との往復)、`wayland_smoke` (`--smoke-test` が PASSED)、`wayland_dnd` の 2 つ目の起動の token を足した。全部通る。
- **未確認**: mutter / KWin (`mutter --headless` / `kwin_wayland --virtual`)、niri + NVIDIA の frame pacing、実機でファイラから drop。

### P5 つなぎ込み: エディタが本体の従属窓になる (約 700)

- daw_gui が Wayland なら plugin_host を nested で起こし、すべてのエディタを本体の従属窓にする。#36 / #49 / #160 / #65 を
  nested の上で成り立たせる。`EditorOwner` / `EditorHostStatus` / `EditorNotice` / `EditorPointer` (§7.5) / 位置とサイズの単位、
  `OwnerBinding::OwnedByForeign`、`RegisterOwner`、import と `set_parent_of`、R12 の map 前後の destroyed の分け方、`--editor-shell none`、§11 の
  致命の経路と daw_gui の respawn の扱い。
- 検証 (sway headless + 試験用の X client を「プラグイン」とする経路。プラグインは devShell の x42 の LV2 X11UI も使う):
  - エディタの親が本体 (sway は親付きを floating にする [verified: `xdg_shell.c:228-234`])。
  - open の後に focus がエディタ。sway は新しく map された view に必ず focus を移すので、試験用の config に `no_focus [app_id="…"]` を入れても
    token なしで focus が来ないことを確かめ、本当の判定は mutter / KWin と実機で行う。
  - close の後に daw_01 が activate を送らないこと (決定 6)。キーを送ると (wtype) `EditorKey` が来て `inject_shortcut` が走る。`HostWindowsActive` の true / false。
    `EditorPointer`。サイズを変えて閉じ、開き直すと復元。位置が None で上書きされない。fingerprint の一致。
  - 致命の経路: Xwayland を kill すると daw_gui が `note_crashed` をせずに `none` で respawn し、再生が続き、エディタの open に理由付きの通知が出る。
    Xwayland が見つからない設定 (`DAW01_XWAYLAND` を空の dir に向け、PATH から外す) で起こすと、同じプロセスのまま `none` で動く。
- mutter --headless / kwin --virtual: 親付けと描画、open で focus が来ること、2 枚開いて 1 枚閉じたときに focus がどこへ移るか (記録だけ。決定 6)。
  task manager / dock での見え方 (§17 の問い 2、決定 11)。
- 実機: niri で複数のエディタを開いて sign-off。

**P5 の状態 (2026-12-13、未 commit・最小の形)**: daw_gui が Wayland のとき plugin_host を `--editor-shell nested` で起こし、本体窓を xdg-foreign v2 で
export した handle を `OpenSlotGuiEmbedded.owner_foreign_handle` で送る。plugin_host が `ShellCmd::SetOwner` で wl-shell へ渡し、wl-shell は
`import_toplevel` して、エディタの toplevel を作った直後・最初の commit の前に `set_parent_of` を呼ぶ (`editor_shell/src/foreign.rs`)。
owner は 1 つ (本体) で全エディタ共通なので、設計の per-xid の `RegisterOwner` は作らず `SetOwner(Option<handle>)` にした。`owner_main_window` は Wayland では `None` のまま (X の id として送らない)。
検証済み: `editor_becomes_a_child_of_the_daw_gui_main_window` (本物の daw_gui が export → fil4 のエディタが sway で floating = 子になる)。
**未着手 (P5 の残り)**: `EditorHostStatus` / `EditorNotice` / `EditorPointer` (§7.5)、R12 の map 前後の destroyed の分け方、致命の経路の respawn の扱い (§11)、unmap 後の再 map で `set_parent_of` の呼び直し (R25)、
実際の daw_gui からエディタを開く end-to-end (script から開く口が無い。手で開いて確かめる)、mutter / KWin / niri の focus の確認。

**P7 / P8 の入れたもの (2026-12-13、未 commit)**: daw_gui の窓の外へのドラッグは winit の `start_drag` (`text/uri-list`、Copy。`os_file_drag.rs`)。
入れ子の clipboard の橋渡し (`editor_shell/src/selection.rs`。X の CLIPBOARD ↔ 親の selection。keyboard focus の無い間は保留して `wl_keyboard.enter` で出す)。
piano roll の warp は「lock → hint → 次の present で commit → その次の present の前に unlock」の状態機械 (`WinitWindow::set_cursor_position` / `pre_present_notify`)。
検証: `x_clipboard_reaches_a_wayland_app` / `wayland_clipboard_reaches_an_x_app` (sway に keyboard が無いので wtype の仮想 keyboard を張る)。
**未確認**: warp が実際に当たるか (sway / niri の実機)、窓の外へのドラッグを実機のファイラで受けられるか、エディタ ↔ 本体の drag と修飾キー (§8.2)。
**2026-12-23 に入れた `OwnDragSession`** (§8.2、決定 5): それまでは「本体窓の外へ出たら `start_drag`」のままで、本体窓に重なったエディタへは
ドラッグが始まらなかった (Redux へ落とせない)。今は動かし始めに `start_drag` し、本体窓の上の drag の位置と drop を pointer の移動と release に、
それ以外の終わり方を移動の取り消し (`UiHost::cancel_drag`) に写す (`view/runner/os_file_drag.rs`)。winit の `start_drag` は keyboard focus のある
seat を使うので、本体窓が focus を得るまで待つ。検証: `clip_drag_hands_the_file_to_a_window_over_the_arrangement` (sway headless)。
**2026-12-23 に入れた子窓への中継** (`daw_plugin_host/src/editor_dnd.rs`): smithay の `X11Surface: DndFocus` は top-level の `XdndAware` しか見ないが、
`XdndAware` を名乗るのは容れ物ではなくプラグインの子窓 (Redux で実測) なので、ドロップがどこにも届かなかった。容れ物が受け手として名乗り、カーソルの下の
一番深い `XdndAware` の子窓へ Enter / Position / Leave / Drop を、返事の Status / Finished をドラッグ元へ中継する。
検証: `a_drag_reaches_the_plugins_child_window` と、実物の Redux への drop (sway headless)。
**意図して入れていない**: Wayland 専用への切り替え (決定 8) と X11 の撤去。P6 / P7 の実機の sign-off の前に X11 へ逃げる道を消さない。切り替えは
`DAW01_WINDOW_BACKEND` の既定を `wayland` にするだけの変更なので、sign-off の直後に 1 commit でできる。

**P8 の状態 (2026-12-13)**: Wayland 専用への切り替えと daw_gui 本体の X11 撤去 (XDND 送信・`WM_TRANSIENT_FOR`・X11 撮影・x11rb・winit の x11 feature・
`DAW01_WINDOW_BACKEND`) は commit 済み。「窓の外で押している」は runner (本体窓) と `PluginEvent::EditorPointer` (エディタ上) で知る (§7.5 の QueryPointer の代替)。
入れ子が落ちたとき plugin_host は exit 3 で終わり、daw_gui は以後 `none` で起こし直す。fcitx5 の橋渡しは `busctl` を短命の thread で呼ぶ (`bridge_ime`)。
**dmabuf (`editor_shell/src/dmabuf.rs`)**: 親が v4 以上の dmabuf と feedback を持つとき、feedback を写した v4 の global を出し、`create_immed` を親へ素通しする
(非 immed の `create` は `failed`、per-surface feedback は既定と同じ)。NVIDIA (RTX 3070) の niri で Xwayland の glamor が初期化されることまで確認 (以前は
"GBM Wayland interfaces not available")。**GL のプラグインの描画は実機の sign-off 待ち**。sway headless (pixman) は dmabuf が無いので shm のまま。
**pointer-constraints / relative-pointer (`editor_shell/src/constraints.rs`)**: Xwayland の lock を親の surface へ張り、親の relative motion を入れ子へ写す (VCV Rack のつまみの無限ドラッグ。実機で確認済み)。confine は入れ子の中だけ。
**dmabuf の自動確認**: 実セッション (niri / RTX 3070) の上で `es_harness -- glxinfo -B` が `direct rendering: Yes` / `NVIDIA GeForce RTX 3070` を返し、`glxgears` が 60 FPS で描く (親の拒否なし)。
**R25 (再 map)**: unmap で `hide` が Win ごと壊し、再 map は `try_show` で新しい Win を作って `set_parent_of` を呼ぶので、呼び直しは構造上要らない。
**EditorNotice**: 入れ子が落ちた後の open は daw_gui が `status_message` で理由を出す (protocol は増やさない)。
**意図して入れていない (2026-12-14。実機で症状が出てから入れる)**:
- decor: エディタは `RequestServer` で出す。niri (CSD 無し) ではタイトルバー無しで、移動は Mod+ドラッグで足りている。GNOME / KDE の実機が来たら自前の titlebar を検討する。
- syncobj: 実機 (niri + RTX 3070) で VCV Rack も glxgears も flicker / tearing が出ていない。nested surface と親の surface の対応が show 前後でずれ、
  commit 順を誤ると親が protocol error で wl-shell を落とすので、症状が出るまで入れない (explicit sync 無しの dmabuf は implicit sync に落ちる)。
- output.rs / Sharp HiDPI (P9): 実機は scale 1 の 2 枚 (DP-2 / DP-3)。scale が違う / HiDPI の環境か、実在するプラグインが出てから。
- CLAP floating / VST3 の Wayland surface embedding (P9): 対応するプラグインが手元に無い。mutter / KWin / GNOME / KDE の実機確認。

### P6 エディタの体験をそろえる (約 2,000)

- popup の仕上げ (cascade、popup_done、reposition、popup 中は passive grab を外す)、枠 (`decor.rs`、自前の titlebar)、cursor の素通しと cursor-shape、
  `dmabuf.rs` (非 immed の create と commit の保留)、`syncobj.rs`、constraints と relative pointer、keyboard grab、`output.rs` (X monitor の配置、中央配置、
  output を移ったときの再配置、XSETTINGS / RESOURCE_MANAGER、Upscale)、IME の橋渡し (`ime.rs`、§7.2)。
- 検証 (sway headless):
  - pixman の profile: 子の popup が親の popup に重なる。本体をクリックすると X の FocusOut。XWarpPointer + 隠したカーソルで lock が張られる。
    scale=2 で論理サイズ = X のサイズ。XSETTINGS の値。XIM を使う試験 client で、fcitx5 の橋渡しを `dbus-run-session` の中の fcitx5 に対して確かめる。
  - GPU の profile (§15): dmabuf で描く試験 client が描画される。親が failed を返したとき、そのエディタだけが閉じる。
- 実機 sign-off: niri で Vital (GL)、Surge XT、u-he の 2 段メニュー、無限ドラッグの knob。エディタを 2 枚目のモニタへ動かしてから 2 段メニューを開く。
  scale=2 の niri で、JUCE 製と DPF / GTK 製のプラグインを今の見え方と並べて比べる。JUCE のプラグインのヘルプのリンクを開いてから plugin_host を
  respawn し、開いたものが生き残るか (決定 10)。yabridge 経由の VST3 で、開く・キー入力・D&D・2 段メニュー。GNOME / KDE + NVIDIA で GL のエディタ。
  プラグインの text field の日本語入力は XIM を使うものだけが対象 (JUCE と VSTGUI は対象外と checklist に書く)。

### P7 D&D を全方向に (約 800)

- P2 の spike を本番の形にする: `ParentOfferSource` と合成の drag、`ParentHandoff` と親の `start_drag`、nonce による A→B、`XdndStatus` の扱い
  (upstream の状況に合わせる)、失敗時の fallback。daw_gui との統合。
- 検証 (sway headless): helper の Wayland source → エディタ内の試験 X の XDND target にパスが届く (拒否なら drop しない)。試験 X の XDND source → helper の
  Wayland target。X source → daw_gui (`--script`) でクリップができる。daw_gui のクリップ → エディタ内の X target。エディタ A → B。実機: niri で sampler への
  クリップの drop と、MIDI の drag-out。niri / KDE で、drag の途中に Ctrl / Ctrl+Shift / Alt を押し替えて結果 (リンクコピー / 独立コピー /
  スナップ) が変わること。GNOME で、動かし始めの修飾キーの状態で決まることと、drop の直後のクリックに古い修飾キーが残らないこと (§8.2)。
  Esc での取り消し (niri は窓の中の移動だけ、GNOME / KDE は drag 全体)。

### P8 clipboard の橋渡し、warp、Wayland 専用への切り替えと X11 の撤去、文書 (約 800 の追加と、約 900 の削除)

- `editor_shell/selection.rs`: X の CLIPBOARD と親の selection を相互に写す。親への `set_selection` は keyboard focus を持つ client からしか受け付けられない
  (smithay は focus の無い client の set_selection を黙って捨てる) [verified]。X の CLIPBOARD の所有者が変わった時点で、エディタの toplevel のどれかが親の
  keyboard focus を持っていればすぐ、そのエディタの最後の serial で set_selection する。持っていなければ保留し、次の `wl_keyboard.enter` の serial で行う。
- piano roll の warp の状態機械 (§7.6)。
- **Wayland 専用への切り替え** (決定 8): daw_gui は常に Wayland で起動し、§9.1 の検査で止めるか劣化を通知する。`DAW01_WINDOW_BACKEND` を消し、
  plugin_host の既定を `nested` にする。§12 の一覧の X11 の経路を消し、winit の x11 の feature と daw_gui の x11rb を外す。消す前に、P6 で
  yabridge などが nested で動くこと、P7 で D&D が全方向で通ることを確かめ終えている (X11 へ逃げる道が無くなるため)。
- 文書: `docs/linux.md` (Wayland 専用であること、確認済みの環境を NixOS + niri の実機に改める、WSLg では日本語入力とエディタの親付けが無いこと、
  compositor ごとの IME の設定、Xwayland の解決)、root CLAUDE.md の「プラグインエディタ窓」節と
  smoke test の手順 (`make smoke-test`)、debug-plugin-gui skill の Wayland 版、この文書の状態。
- 検証: sway headless で、試験 X の copy → daw_gui の paste とその逆。focus の無いエディタで copy → focus を戻すと paste できる。double-click の後の
  ポインタ位置が warp 先、外れたときに anchor が press の位置に戻る。起動時の検査の単体テスト (global と version の組み合わせごとに、止める /
  どの劣化を通知するか。WSLg 相当 → 日本語入力なし・エディタは従属しない)。X11 の撤去の後に
  `arch-lint` / `audit` / `license-check`。実機: niri / GNOME / KDE の sign-off の checklist。**IME の構成**: niri / GNOME / KDE × fcitx5 / ibus で、
  歌詞欄の日本語入力 (preedit の位置と確定を含む)。

### P9 Sharp HiDPI と Wayland ネイティブのプラグイン GUI (約 1,500。実在するプラグインが出てから)

- **Sharp**: `window_dpi_scale` が preferred_scale を返し、窓ごとの viewport の比、scale の変化で `gui_set_scale` と resize、プラグインごとの上書き (決定 3)。
- **CLAP floating** (入れ子を通さない): プラグインは自分で session の compositor に接続し、自分の xdg_toplevel を持つ。ホストは daw_gui の export の handle を
  `set_transient` に渡すだけ。これには plugin_host に session の `WAYLAND_DISPLAY` が要り、§9.4 で外していることと衝突する。この段階で方針を決める
  (例: `WAYLAND_DISPLAY` は残し、dialog を私設 X に出すのは `GDK_BACKEND` / `QT_QPA_PLATFORM` / `SDL_VIDEODRIVER` だけで担う)。
- **VST3 / CLAP の surface embedding** (入れ子を通す): 入れ子に Wayland の socket と xdg_shell の素通しを足す。VST3 は `IWaylandHost::openWaylandConnection`
  (plugin_host の中の socketpair)、`IWaylandFrame`。probe と常駐の host app で `IPluginFactory3::setHostContext` を呼び、`createInstance(IWaylandHost)` に
  応える (今の probe の host app は IMessage / IAttributeList 以外を kNotImplemented で返す [verified]。`setHostContext` は今は `Vst3Module` が呼ぶ)。probe のときの
  `openWaylandConnection` の扱いも決める。そのうえで API ごとに `isPlatformTypeSupported` を聞き、plugin DB の `GuiApiSet` に載せる。
- 検証: VST3 SDK の試験プラグインを sway headless で開き、撮影して描画を確かめる。実機: 実在するプラグインで sign-off。

**合計 約 12,300 行の追加と、約 900 行の削除** (P9 とテスト基盤を含む。editor_shell はそのうち約 6,100)。先例と比べると: satellite の Wayland 側だけで物理行 6,490 (DnD・foreign・
activation・IME を含まない)、WDL の bridge と delegate で 6,809、winit-wayland の client 側だけの DnD + clipboard で 1,389。

## 15. テスト基盤

- **`make test-wayland`** (新、P1): 前提条件は `preflight-same-build` / `gates` / `build` (daw_gui と子 exe を起こすため)。中身は `scripts/test_wayland.sh`。
  - テストは `#[ignore = "make test-wayland"]` とし、`-- --ignored` を付けて回す (`make test-real-vst3` と同じ型)。何もしなければ editor_shell /
    daw_plugin_host の sway のテストは `CARGO_BIN_EXE_daw_gui` を含まないので `make test-nolaunch` に入ってしまう。
  - **前提 (sway / grim / Xwayland / dragon-drop など) が欠けていれば落とす**。skip で緑にしない (Makefile の原則)。`make test` の最後では `--if-configured` で、
    回さなかったものと足りない前提を必ず表示する。
  - `TEST_PKG_NAMES` に editor_shell を足す。CLAUDE.md の Development Workflow に、`test-wayland` と nolaunch の判定基準との関係を 1 行足す。
- **隔離** (`scripts/wl_headless.sh`):
  - 私設の `XDG_RUNTIME_DIR` を、sway と被験の daw_gui / 子プロセスの両方に使う (IPC の socket と single-instance の lock をユーザーの daw_gui から隔離する。
    2 つ目の起動のテストに必須)。音は `PIPEWIRE_RUNTIME_DIR=<元の XDG_RUNTIME_DIR>` で今の `make test` と同じ PipeWire の共有 stream へ向ける (`--mute` で無音)。
    こうしないと daw_audio は PipeWire を見つけられず、合成の NULL デバイスへ倒れるか、環境によっては ALSA の実デバイスを開く [verified:
    `daw_audio/src/device/mod.rs:100-135`、`enumerate.rs:23-35`]。
  - `WAYLAND_DISPLAY` には私設 socket の絶対パスを渡す [verified: libwayland `wayland-client.c:1344-1355`]。
  - `DISPLAY` は unset するか、テスト用の Xwayland の値に明示的に置き換える (sway は DISPLAY を自分の env にしか設定しないので、外から起こした
    テストはユーザーの :0 を受け継ぎ、ユーザーの実画面に窓を出しうる [verified: sway-1.12 `server.c:767-776`])。
  - `DAW01_PARENT_WAYLAND_DISPLAY` / `XDG_ACTIVATION_TOKEN` / `DESKTOP_STARTUP_ID` を外す。全体を `dbus-run-session` で包む (P6 の fcitx5 の呼び出しがユーザーの
    IME に届かないように)。
  - `VK_DRIVER_FILES` を lavapipe の ICD に固定する (この機械には NVIDIA と lavapipe の ICD があり、renderer は HighPerformance を要求するので、選ばれる adapter が
    環境で変わる)。
- X11 の回帰テスト (Xvfb) は作らない。X11 の経路は P8 で消え、それまでは P3 の実機 sign-off で守る (決定 8)。
- **profile**:
  - pixman (既定): `WLR_BACKENDS=headless`、`WLR_LIBINPUT_NO_DEVICES=1`、`WLR_RENDERER=pixman`。pixman の sway は linux-dmabuf を出さない [verified:
    sway `server.c:287-295`、wlroots の pixman renderer に drm fd が無い] ので、**確かめられるのは shm の経路だけ**。
  - GPU: `WLR_RENDERER=gles2|vulkan` + `WLR_RENDER_DRM_DEVICE=<render node>`。dmabuf / syncobj / glamor の検証に使う。env `DAW01_TEST_WL_GPU=<render node>` で
    configured のときだけ回し、無ければ `--if-configured` で表示する。
- **道具** (固定している nixpkgs c555305 にあるもの [verified]): sway 1.12 (wlroots 0.20)、grim 1.5.0 (`-T` で toplevel を撮る)、wlrctl 0.2.2、wtype 0.5、
  dragon-drop 1.2.0 (GTK3。X でも Wayland でも動く)、xwayland 24.1.15、mutter 51.1 (`--headless`)、kwin (`--virtual`)、surge-xt 1.3.4。
  P1 で devShell に足す。
- **helper**: 押したまま動かす仮想ポインタなど wlrctl で足りないところだけ Rust の helper (`zwlr_virtual_pointer_v1`)。D&D の相手役は dragon-drop と、protocol の
  順序を確かめる小さな Rust の helper client。試験用の X client (x11rb) は、plugin_host がログに出す :N へテスト側が DISPLAY で接続する (本番の binary に試験用の
  経路を作らない)。IME 用に XIM を使う試験 client。
- **試験用のプラグイン**: devShell の x42 の LV2 X11UI。Surge XT は env `DAW01_TEST_CLAP_SURGE` で configured にし、JUCE の 2 段メニューの位置を grim の画像で判定する。
- **compositor ごとの違い**: sway は新しく map された view に必ず focus を移し、隠れた view に frame callback を送らない。focus と activation の本当の判定は
  mutter --headless / kwin --virtual (P4 / P5 で必須) と実機で行う。sway headless の合格は NVIDIA の WSI の挙動を保証しない (frame pacing は P0 / P4 の実機計測)。
- daw_gui を起動するテストは今の基準 (`CARGO_BIN_EXE_daw_gui`) のまま `make test` 側に入る。`--script --gui` は音が鳴るので `--mute` を足す (P3)。
- **自動化できないもの**: niri 固有の挙動 (hint の即時適用、親付き窓の floating、Smart focus、launcher の token)、実 session の IME (fcitx5 / ibus、KDE の
  Virtual keyboard)、NVIDIA の WSI、GNOME / KDE の task manager、WSLg、yabridge。最終の sign-off の checklist に入れる。

## 16. ユーザーの決定が要る点

着手前に UI の見せ方・操作を確定させる (CLAUDE.md)。2026-12-13 にすべて確定した (各項の「決定」)。

1. **エディタ窓の見せ方** — **決定 (2026-12-13): A**。A) 本体窓の上に浮く従属窓 (niri では floating で本体の上、
   GNOME / KDE では本体の上で中央)。B) 本体窓の中に docking (compositor を daw_gui に移す設計になる)。
2. **窓の枠 (本体・preview・エディタ)** — **決定 (2026-12-13): A**。A) compositor に合わせる (SSD を出してくれるなら任せる。無ければ本体と preview は winit の adwaita の CSD、
   エディタは同じ見た目に寄せた自前の titlebar。GNOME では本体にも adwaita のタイトルバーが付く)。B) 本体もエディタも常に自前のタイトルバー。
   C) エディタは枠なし (niri の流儀。Mod+ドラッグで動かし、Mod+Q で閉じる)。
3. **HiDPI のエディタ (Wayland)** — **決定 (2026-12-13): A** (実装は P6 で Upscale、P9 で Sharp と自動の判定・上書きを足す)。今の niri + satellite では、JUCE のエディタは半分の大きさでくっきり、Xft.dpi を読む toolkit (GTK など) は正しい大きさで
   くっきり出ている (§1.4)。A) 自動: 倍率を受けるプラグイン (CLAP `gui_set_scale` / VST3 の content scale) はくっきり正しい大きさ (Sharp)、受けないものは
   正しい大きさで少しぼやける (Upscale)。プラグインごとに上書きでき、上書きはユーザー設定 (プラグイン id ごと) に保存する。Xft.dpi を読む toolkit の
   プラグインは今より少しぼやける。B) すべて Upscale (どれも正しい大きさで少しぼやける)。C) 今と同じ (すべて device の px で描かせて DPI のヒントを出す。
   くっきりだが、JUCE などは半分の大きさのまま)。
4. **窓の保存 (Wayland)** — **決定 (2026-12-13): A**。A) サイズと maximized だけを保存し、位置は compositor に任せる。X11 で保存した位置は消さない。B) サイズも保存しない。
5. **オーディオクリップのドラッグ (Wayland)** — **決定 (2026-12-13): A**。A) 動かし始め (slop を超えた時点) から OS のドラッグにする。外の窓や
   エディタに落とすと素材ファイルが渡り、窓の中では今まで通り移動。**修飾キー (Ctrl = リンクコピー、Ctrl+Shift = 独立コピー、Alt = スナップを外す) は
   今まで通り途中でも効く** (niri / KDE)。GNOME だけは compositor が drag 中のキーを消費するので、動かし始めの状態で決まる (§8.2。「全
   compositor で動かし始めに凍結する」初案はユーザーが却下)。Esc は、GNOME / KDE では OS のドラッグそのものを取り消してクリップが元に戻り、niri では
   窓の中の移動を取り消すが OS のドラッグは離すまで続く (winit に cancel が入るまで)。その間のカーソルは compositor の DnD カーソル。B) クリップに
   専用の取っ手を付け、取っ手を掴んだときだけ OS のドラッグ。C) 本体窓の外へ出た時点で OS のドラッグに切り替える (エディタへ落とすには一度窓の外へ
   出して戻す必要がある。§4.5)。
6. **エディタを閉じたときの focus** — **決定 (2026-12-13): B**。A) 他のエディタが開いていても本体に戻す (Space で再生できる。
   GNOME は compositor が自分でそうする)。B) compositor に任せる (niri では残っている別のエディタへ移る)。B により、close の token と
   `PluginEvent::ActivateOwner` を設計から外した (§7.4)。
7. **プラグインのショートカットの優先順位** — **決定 (2026-12-13): A**。A) 今と同じく、登録済みの chord はホストが先に取る。プラグインの popup が出ている間だけは
   プラグインに渡す。B) エディタに focus がある間は、全部のキーをプラグインへ渡す (ホストの chord はエディタの上では効かない)。
8. **X11 session** — **決定 (2026-12-13): B (Wayland 専用)**。A) 残す。同じ binary で実行時に選び、機能は凍結し、回帰は自動テストで守る。
   B) Wayland 専用にする。X11 の経路は P8 で消す。WSLg は動くが、日本語入力とエディタの親付けが無い (§9.1)。Xfce / i3 / xrdp などは対象外。
   nested で壊れるプラグインに X11 へ逃げる道は無い (§11)。
9. **既定の backend** — 決定 8 で不要になった (P8 から Wayland だけ。それまでは X11 が既定で、`DAW01_WINDOW_BACKEND=wayland` は開発用の opt-in)。
10. **プラグインが起こす子プロセス (ファイル選択、xdg-open で開くブラウザ / ビューア、インストーラ)** — **決定 (2026-12-13): C**。C) dialog は私設の X に
    出してエディタの子にし、URL と文書は xdg-open の shim で session に出す (§9.4)。A) すべて私設の X に出す (既に動いていないアプリは plugin_host の
    crash / respawn と一緒に落ちる。そのブラウザで後から開いた別のタブも巻き込み、ブラウザが daw_01 の中継を通って動く)。B) すべて session の Wayland に
    ネイティブで出す (dialog に親が付かず、plugin_host が落ちても dialog が残る — 「プラグインに付随するものは一緒に消える」の原則に反するので外した)。
11. **app_id**: (a) 文字列 — **決定 (2026-12-13): `io.github.quek.daw_01`** (リポジトリ github.com/quek/daw_01 の逆 DNS。Flathub の GitHub 向けの形)。
    将来の .desktop の basename もこれにする (niri の window-rule や GNOME の dock が参照する公開の識別子で、後から変えるとユーザーの設定が壊れる。
    表示名とは独立なので、製品名を変えてもこのまま)。各要素は `[A-Za-z0-9_]` で数字から始めない (freedesktop の Desktop Entry の命名規則 [likely]。
    P4 で一次情報を確かめて `APP_ID` の定数の doc に出典を書く)。(b) エディタの app_id — **決定 (2026-12-13): A (`io.github.quek.daw_01.PluginEditor`)**。A) 本体と別。niri の rule を分けられる。GNOME は親付きの窓を app_id によらず
    親の app にまとめる [verified: gnome-shell `shell-window-tracker.c:394-396`]。KDE は P5 で確かめる。B) 本体と同じ。本体向けに書いた niri の
    `open-floating false` / `open-on-workspace` などの rule がエディタにも当たり、従属窓の floating を壊しうる [verified: niri `src/window/mod.rs:364-372, 412-416`]。
    preview 窓は本体と同じ app_id にする。

## 17. リスクと未解決の問い

### リスク

- **smithay の git 依存**: XDND bridge は master にしか無く、API がよく壊れる (例: `InputTime` の導入、`X11Surface::geometry` の改名)。rev を固定し、上げるのは
  phase の区切りだけ。
- **`XdndStatus` が `Source::accepted` を呼ばない**: merge までは事実上いつも accept し、拒否は drop の時点で cancel として分かる (§8.1)。
- **エディタ → 外への D&D (`ParentHandoff`) と、外 → エディタの合成の drag には先例が無い**: implicit grab、範囲外の motion、合成の release、press の serial、
  XdndPosition の timestamp が絡む。JUCE や u-he の drag-out (drop の終了で一時ファイルを消すものを含む) で成り立つかは未確認。P2 で確かめ、fallback を用意する。
- **popup の位置**: 私設 :N 上の作り物の X 座標と、compositor の slide / flip が合うか。特に倍率の違う multi-monitor で、JUCE が X の monitor 矩形でメニューを
  clamp する。WDL #23 / #29 / #30 は未解決。P1 で 2 段メニューを、P6 で multi-monitor を確かめる。
- **winit が beta**: beta が上がるたびに breaking change。changelog が実装と食い違う。drag の cancel が無い。`start_drag` は keyboard focus を前提にする。X11 の
  DnD が `translate_coords` の `.expect` で panic しうる。完全一致で固定し、tag のソースを正とし、upstream に PR (cancel_drag、activation token への serial #4782、
  expect) を出す。stable が出たらもう一度移行する。
- **frame pacing** (P0 で測った。§14 の P0): `pre_present_notify` を呼ばない FIFO の present は、隠れた窓で UI thread を止める (niri + NVIDIA で毎回
  約 1 秒、sway で隠れている間ずっと)。`pre_present_notify` を呼べば止まらない (winit が frame callback まで次の `RedrawRequested` を遅らせる)。
  残るリスク: 隠れている間は `RedrawRequested` が来ない (sway) か 1 秒に 1 回 (niri) になるので、描画に乗せている描画以外の処理 (tick など) が
  止まらないことを P4 で確かめる。
- **GNOME の DnD はキーを消費する**: OS の drag の間は修飾キーと Esc がアプリに届かず、修飾キーの途中の押し替えが効かない (§8.2 / §8.3)。
  決定 5 の帰結。drop の直後に古い修飾キーが残るかは未確認 (P7)。
- **プラグインの IME**: fcitx5 の橋渡しは verified だが、効くのは XIM を使う client だけ。ibus の経路は inferred。
- **HiDPI の見え方が今と変わる**: 決定 3 (自動) では、Xft.dpi を読む toolkit のプラグインは今の niri + satellite よりわずかにぼやけ、JUCE などは今より大きく (正しい大きさに) なる。
- **X11 へ逃げる道が無い** (決定 8): nested で壊れるプラグイン (yabridge / Wine など) や、必要な protocol を欠く compositor では、エディタが使えないか
  劣化したまま。P8 で X11 の経路を消す前に、P6 / P7 の実機で主要なプラグインを確かめ終える。
- **依存の増加**: smithay (git)、wayland-server、xkbcommon。`make audit` と `make license-check` が要る。arboard を外すまでは x11rb 0.13 と 0.14 が並ぶ。
- **サイズ budget**: main.rs (余裕 7)、ui.rs (余裕 3)、runner.rs (天井 1455 / 実測 1432)、`editor_window.rs` (約 793)。新しいコードは子 module と新 crate に置き、
  main.rs は P0 で先に分割する。
- **見積もり**: 初版の 9,700 行から、レビューで約 12,300 行に増えた (P2 の D&D spike、テスト基盤、dmabuf の非 immed の扱い、syncobj、自前の titlebar、paste の
  非同期化の設計)。

### 未解決の問い (P0〜P6 の検証で答える)

1. GNOME と KDE で、親付きのエディタが open のときに focus を取るか (ソースからは取ると読める。P4 / P5 の mutter --headless / kwin --virtual と実機で確かめる)。
2. Wayland には skip_taskbar が無い。別プロセスが作るエディタの toplevel が KDE の task manager でどう出るか (GNOME は親の app にまとめる)。決定 11 と結び付く。
3. ~~pixman の sway headless 上で、client 側の wgpu (lavapipe) が present できるか (P0)。~~ **答え (P0、2026-12-13)**: できる (llvmpipe の Vulkan、Mailbox / Fifo / Immediate)。
   計測は §14 の P0 の「計測の結果」。
4. プラグインが portal 経由で出す dialog の親 (`x11:<:N の XID>`) は session 側で解決できない。yabridge / Wine のエディタが私設 :N 上で今と同じ埋め込みとして
   動くか (P6)。
5. Xwayland の死をプラグインの Xlib の IO error handler が先に拾ってプロセスを exit させたとき、daw_gui での帰属 (note_crashed) が誤りうる。頻度はバグか crash の
   ときだけ。

## 18. レビューの記録

初版を 6 観点 (protocol と API の正しさ / コードと規則への忠実さ / 並行性・障害・FFI / 実現性と段取り / UX の網羅 / 主要な決定への反論) でレビューし、
重い指摘 (critical / major) は別の agent が一次情報で反証を試みた。結果は major 33 件 (確認 19、一部訂正 14、棄却 0)、minor 48 件。critical は無し。
主な変更:

- 書かれたとおりでは成り立たなかったもの: dmabuf の素通し (Xwayland は create_immed しか使わない → 非 immed の create と commit の保留)、popup の木の寿命
  (親を先に壊すと接続 B が切れる)、owner の受け渡し (smithay では任意の X property を読めない → MapWindow の前の channel 登録)、私設 display の確保
  (smithay は外で確保したものを受け取れない → スレッドの前に spawn まで済ませる)。
- 障害の扱い: abort をやめ、致命の経路を daw_gui が crash と区別できる形にした。ログアウトの SIGTERM で私設の Xwayland が死なないよう signal を block して
  起こす。文字列の検査を 1 か所にまとめた (NUL で wayland-client が panic する)。
- activation: open の token、daw_gui の guest seat、close 時の 100ms の同期待ちを削った (親付けを最初の commit の前に済ませれば compositor が自分で focus を
  渡す。close の token は wl-shell が親側を壊す前に作れば足りる)。
- 段取り: 先例の無い D&D の bridge を P2 の spike に前倒しした。frame pacing を P0 で実機計測する。main.rs の分割を P0 の最初に置いた。依存の監査を P1 へ
  移した。X11 の実機 sign-off を移行の段階に足した。
- テスト基盤: 隔離 (XDG_RUNTIME_DIR・DISPLAY・D-Bus・Vulkan の ICD)、skip で緑にしない、`#[ignore]` + runner、pixman と GPU の profile。
- 決定事項: HiDPI (今の見え方を基準に書き直し)、D&D の修飾キーと Esc の compositor ごとの違い、子プロセス (xdg-open の shim)、app_id を追加。

レビューの後のユーザーの決定 (2026-12-13、§16) と、それで変えた箇所:

- 決定 1 = 浮く従属窓。決定 2 = 枠は compositor に合わせる。決定 3 = HiDPI は自動。決定 4 = サイズと maximized だけ保存。決定 7 = 今と同じく
  ホストの chord を先に取る。いずれも推奨どおりで、設計は変えていない。
- 決定 5 = 動かし始めから OS の drag。初案の「修飾キーを全 compositor で動かし始めに凍結する」はユーザーが却下した。KWin の DnD の key の扱いを
  一次情報で確かめ直し (Esc だけを取って drag を取り消し、修飾キーは client へ流す)、修飾キーは届く compositor では途中でも効かせ、GNOME だけ
  動かし始めで決まる形にした (§8.2 / §8.3)。
- 決定 6 = close の後の focus は compositor に任せる。close の token と `PluginEvent::ActivateOwner` を外した (§7.4)。
- 決定 8 = Wayland 専用。backend の実行時の選択を「起動時の検査と劣化の通知」(§9.1) に、失敗時の行き先を直接 X11 から `none` (§11) に改め、
  X11 の撤去を P8 に置き、X11 の回帰テスト (Xvfb) と X11 にだけ効く改良 (ジェスチャ推定の X11 版) を計画から外した。決定 9 は不要になった。
- 決定 10 = dialog は私設 X、URL と文書は session。ユーザーの原則「プラグインに付随するものはプラグインと一緒に消える」を §9.4 に書き、それに
  反する B (すべて session) を外した。
- 決定 11 = app_id は `io.github.quek.daw_01`、エディタは `io.github.quek.daw_01.PluginEditor`。

## 19. エディタ窓とプラグインの間の契約

VST3 / CLAP が決めているリサイズ・開閉・スレッドの約束と、実際のプラグインで踏んだ落とし穴。窓の実装は
`daw_plugin_host/src/editor_window.rs` (module doc に X11 の側の約束)、手順は `editor_host.rs`。

### 19.1 開く手順 (`PluginHost::open_gui`)

窓は隠したまま作り、最後に 1 回だけ見せる。

    gui_create_embedded()            (VST3: createView + setFrame / CLAP: gui.create)
      -> gui_sizer().can_resize()    attach 前の申告 -> should_offer_resize_frame()
      -> gui_get_size()              初期サイズ (0x0 なら 800x600)
      -> EditorWindow::create(...)   隠した容れ物の窓
      -> shell_link::set_route(...)  出し先 (別の窓 / 本体の中) を map の前に伝える
      -> gui_set_scale(...)
      -> editor.attach_sizer(...)    attach の直前。attached の中から resizeView が来る
      -> gui_set_parent(window_id)   (VST3: attached / CLAP: set_parent)
      -> pump_pending_messages()
      -> gui_show()
      -> can_resize() を問い直す      attach 後の値が正。変わっていれば set_resizable()
      -> set_client_size(保存値か plugin の値)
      -> show_and_focus()            ここで 1 回だけ

- attach の前には大きさや可否を答えられないプラグイン (Arturia 系) があるので、どちらも attach の後に問い直す。
- `attach_sizer` が早すぎると `attached` より前に `onSize` を呼び、遅すぎると `attached` の内側から来る `resizeView` を捌けない。
- 閉じるときは `gui_destroy` (VST3 は `setFrame(nullptr)` → `removed()`) を先に、容れ物の窓を後に壊す。逆だとプラグインの子窓が
  付いたまま親が消える。

### 19.2 ホスト起点のリサイズ (ユーザーのドラッグ・compositor の configure)

    ConfigureNotify -> checkSizeConstraint / adjust_size で矯正 -> 変わったら窓を直す
                    -> onSize (VST3 は必ず)。set_size / LV2 の resize は **今の大きさと違うときだけ**

- `checkSizeConstraint` の**戻り値では分岐しない**。ヘッダは戻り値を規定しておらず (「不可なら rect を許容サイズへ直す」だけ)、
  dev portal は実プラグインが `kResultTrue (always)` を返すと注記している。**呼び出し前後の rect の比較**で採否を決める (JUCE と同じ)。
- CLAP の `adjust_size` は *"Returns true if the plugin could adjust the given size."* と明示されているので、戻り値で分岐する。
- リサイズの枠を出すか (`plugin_instance::should_offer_resize_frame`): CLAP は `can_resize()` の申告を尊重する (`gui.h` が drag の前提条件として
  規定)。VST3 は `canResize()` が false でも枠を出し、`checkSizeConstraint` に丸めさせる (`iplugview.h` に禁止規定が無く、false を返しても
  リサイズに追従するプラグインがある — Renoise Redux)。

### 19.3 プラグイン起点のリサイズ (`resizeView` / `request_resize`)

`editor_window::plugin_requested_resize` が**同じコールスタックで**窓を直し、通知まで済ませる (`iplugview.h`: *"Afterwards, in the same
callstack, the host has to call IPlugView::onSize ()"*)。

- 再入中なら false (VST3 は `kResultFalse`)。今の大きさと同じなら何もせず true。
- **`checkSizeConstraint` / `adjust_size` は掛けない** (矯正はホスト起点だけ)。掛けると要求値と `onSize` の引数がずれる。
- 窓が無い / 別スレッドからの `request_resize` (CLAP は `[thread-safe]`) は `HostNotify::Resize` に落とし、plugin-main の周回で同じ関数へ合流させる。

### 19.4 所有と保存

- `EditorSizer` はプラグインの GUI への借り物のポインタだけを持つ。`gui_destroy` は最初に「生きている」印を落とし、以後の sizer の呼び出しを無効にする。
- 窓の大きさと位置は `PluginEvent::SlotGuiGeometry` で daw_gui へ送り、`ViewState.plugin_editor_windows` に保存する (`Song` ではないので `*` は
  付かない)。前回のサイズを当てるのは、リサイズの枠を出すプラグインだけ。

### 19.5 CLAP GUI の落とし穴

いずれも仕様書だけ読んで書くと踏む。根拠は VCV Rack をはじめとする実プラグインの挙動。

- **初めて開くときに `set_size` を呼ばない**。`set_size` は「前回保存したサイズを復元する」ための呼び出しで、「これから開く窓の大きさを教える」
  ものではない。初回に投げると、後続の `gui.show` を拒否するプラグインがある (VCV Rack)。`get_size` の値を窓に反映するだけにする。
- **`gui.show` が `false` を返しても destroy しない**。`create` と `set_parent` が成功していれば、GUI は実際に動いていることがある
  (VCV Rack で実測)。ログの警告に留める。
- **`set_parent` と `show` の間で 1 回 pump する**。`set_parent` の中で自分宛てに初期化の続きを積むプラグインがある。plugin-main スレッドで
  `pump_pending_messages()` を呼ぶ。
- **`clap_host_gui` の `host_data` は、動かない所に置いたホスト** (`Box` の中身) を指す。callback は任意のスレッドから来うる。

## 参照

- 調査の記録: 2026-12-13 の調査とレビュー (xwayland-satellite / winit / 入れ子 compositor / 先例 / daw_gui 側)。主な一次情報: xwayland-satellite issue #133・PR #534、
  winit PR #4571・#4810・tag v0.31.0-beta.5 (b3ae182)、smithay master 385347e、REAPER WDL PR #40、JUCE 8.0.4 と wayland preview branch、VST3 SDK 3.8 `iwaylandframe.h`、
  `free-audio/clap-wayland-experiment`、niri v26.04 (8ed0da4)、mutter 48.0 / 51.1、xserver master 0da4d248 / xwayland-24.1.4、fcitx5 5.1.12、wayland-protocols 1.50、
  sway 1.12、weston-mirror 7fbf6931。
- エディタ窓の契約: §19、開発環境: [linux.md](linux.md)。
