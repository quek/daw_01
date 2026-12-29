# 開発する / 動かす

x86_64 Linux の **Wayland セッション専用** (daw_gui 本体は winit の Wayland backend。X11 の経路は撤去した)。実機で確かめたのは
NixOS + niri。プラグインのエディタは X11 の窓なので、daw_plugin_host の中の入れ子の compositor (`editor_shell`、私設の Xwayland 付き)
に出す。既定ではその絵を本体の中に映し
([plan_daw_screen_mv.md](plan_daw_screen_mv.md) §5.5)、設定か行のメニューで別の窓を選ぶと本体の子の窓にする。設計は
[plan_wayland_native.md](plan_wayland_native.md)。WSLg (Weston) は起動時の検査で劣化を通知する
(日本語入力とエディタの親付けが無い)。headless の `--script` は compositor に繋がない。
3 プロセスの設計は [DESIGN.md](../DESIGN.md)。

要るもの: Linux 5.3 以降 (子プロセスの管理に `pidfd_open`)、Vulkan のドライバー (描画は wgpu の Vulkan — Mesa なら
GPU が無くても lavapipe で動く。OpenGL への fallback は無い)、Wayland の compositor (xdg-shell・data device 必須。起動時に検査する)、
Xwayland (プラグインのエディタ用。無ければエディタだけ出ない。`DAW01_XWAYLAND` で場所を指す)。

WSL では GPU を WSL の D3D12 の上の Mesa dzn で使う。dzn は Vulkan の適合認定が無く、wgpu は既定で候補から隠すので
(CPU で描く lavapipe に落ち、GUI の描画が CPU を使い切って音が途切れる)、renderer が WSL のときだけ許可する
(`ui/crates/renderer/src/wsl_quirks.rs`)。どの GPU で描いているかはログの `wgpu adapter`。CPU で描いていれば warn が出る。

## 開発環境: `nix develop`

repo 直下の `flake.nix` が開発環境の SSoT。入ってから make を打つ (以降の手順は README / CLAUDE.md と同じ)。

```bash
nix develop
make build          # 3 exe
make run            # daw_gui を起動 (窓が出る)
make test           # 全件 (一部は daw_gui を headless で起動する。release 版の DAW は起動したままでよい — CLAUDE.md)
make clippy
```

### direnv と、OS の nixpkgs を引き継ぐ理由

direnv があれば、repo に入るだけで dev shell が有効になる (`.envrc`。初回は `direnv allow`、worktree ごとに要る)。
NixOS なら `programs.direnv.enable = true;` で入る。hook の無いところ (スクリプト等) からは `direnv exec . make build`。

**direnv 経由の nixpkgs は `flake.lock` の版ではなく OS の版** (`.envrc` の `--override-input`)。OS から入れたプラグインや
GPU のドライバーを自分のプロセスに dlopen するので、daw_01 の glibc / libstdc++ が OS より古いと `GLIBC_* not found` で
読めない。OS を更新したら dev shell は次に入ったとき作り直される。exe は glibc の場所を焼き込むので `make build` し直す。

素の `nix develop` は `flake.lock` の版のまま。OS の更新で daw_01 のビルドが壊れたときの戻り先。両者を行き来すると、
C のライブラリの場所が変わるぶんビルドし直しになる。

flake が用意するもの:

- Rust の最新の stable (fenix。flake.lock の fenix の rev で版が固定され、`nix flake update fenix` で上がる)。
- ALSA / D-Bus / X11 / Wayland / Vulkan / GTK など、ビルドと実行に要る C のライブラリ。
- **FFmpeg 7.1** (nixpkgs の `ffmpeg_7-headless`)。`FFMPEG_LIBS_DIR` / `FFMPEG_BINDING_PATH`
  (commit 済みの `daw_gui/ffmpeg/binding_ffmpeg_7.1_linux.rs`) / `FFMPEG_LINK_MODE=dynamic` / `FFMPEG_BIN_DIR` を
  環境変数で渡す。揃っているかは `make ffmpeg-env` が見る (`build` / `check` などの前提条件)。
  nixpkgs のビルドは `--enable-gpl` (libx264 入り) — daw_01 自体が GPL-3.0-or-later なので結合できる (NOTICE)。
- cargo-deny (`make audit` / `make license-check`)。
- zenity (下の「ダイアログ」)。
- プラグインが探すライブラリの置き場 (`DAW01_PLUGIN_LIBS`。下の「プラグイン」)。

`FFMPEG_BINDING_PATH` は shell に入った checkout を指す (別の worktree へ移ったら、そこで `nix develop` し直す)。
daw_gui の exe は FFmpeg の置き場 (nix store) を rpath に焼くので、`nix-collect-garbage` で消えたら `cargo clean -p
daw_gui` してビルドし直す (`nix develop` の dev shell は GC root にならない。direnv の方は `.direnv/` が GC root になる)。
daw_plugin_host に焼いたライブラリの場所も同じ。消えるとログに警告が出るので、`make build` し直す。

## 実行時の前提

### 音 (PipeWire / ALSA)

OS 標準のデバイスは cpal で開く。**PipeWire に出力先 (sink) があれば PipeWire へ直接つなぎ、無ければ ALSA**
(`daw_audio/src/device/enumerate.rs` の `system_host`)。

- **PipeWire のデスクトップ**: 設定の出力 / 入力デバイスには PipeWire の sink / source が 1 行ずつ並ぶ (`wpctl status` の
  Sinks / Sources。載せないものは `enumerate.rs` の `is_listed`)。多 ch のオーディオインターフェースは 1 つの sink で、出す組は「出力 ch」で選ぶ
  (デバイスを名指ししたとき。「既定のデバイス」は 2 ch で繋ぎ、既定の sink の先頭 2 ch に出る)。ch の本数と
  並びは PipeWire のデバイスのプロファイルが決める (`wpctl status` / `pavucontrol` の「設定」。全 ch を素の並びで
  使うなら Pro Audio)。
- **PipeWire が無い / 出力先が無い**: ALSA の既定デバイスが実際の出力に繋がっている必要がある。一覧は ALSA の PCM
  (`名前 (PCM 名)`)。
- **WSLg**: WSLg の PulseAudio (`$PULSE_SERVER` = `/mnt/wslg/PulseServer`) へ ALSA を中継する必要がある (NixOS-WSL で
  PipeWire が動いていても、PipeWire には WSLg への sink が無いので鳴らない — `wpctl status` で Sinks が空)。
  **`nix develop` は WSLg を見つけると、ALSA の既定を pulse plugin へ向ける** (`flake.nix` の `alsaWslg`。システムの
  設定は触らない)。dev shell の外で動かすなら、PipeWire に `libpipewire-module-pulse-tunnel` を足すか、ALSA の既定を
  pulse plugin にする。
- どれも開けないと daw_audio は音の出ない合成デバイスで起動する (ログに `falling back` と理由が出る)。
- **アイドル park** (窓が非 active で無音が 5 秒続くと音の処理を止める) は、stream を止めず、
  コールバックの門を閉じて無音を書く (`daw_audio/src/device/system.rs`)。WSLg の PulseAudio は、止めた stream を
  出力先の休止後に再開すると音が流れ出さず、サーバーごと応答しなくなる (cpal だけで再現)。固まったら WSL を
  `wsl --shutdown` で落として開き直す。

### RT スケジューリング

音を描くスレッドは `SCHED_RR` に入る (`common::rt_thread`)。まず自分で入り (`RLIMIT_RTPRIO` がある = `audio` group /
`/etc/security/limits.d` で設定した環境)、断られたら rtkit (D-Bus) に頼む。どちらも断ると普通の優先度のまま動き、
ログに `real-time scheduling refused (RLIMIT_RTPRIO: …; rtkit: …)` と理由が出る。

- rtkit: NixOS なら `security.rtkit.enable = true;`。rtkit は polkit に聞くので、logind の **active なセッション**
  でないと断られる (WSL は既定でこれに当たる — rtkit が動いていても `Access denied`)。1 ユーザー 25 スレッドまで
  (`--threads-per-user-max`) なので、論理 CPU の多いマシンでは worker の一部が入れない。
- デバイスのコールバックのスレッドは cpal が作り、cpal は rtkit にしか頼まない (自分では入らない)。rtkit の枠は worker と
  取り合いなので、デバイスを開いた時点で先に取らせる (`daw_audio/src/device/system.rs` の `settle_realtime`)。ALSA の
  plug / ioplug の PCM (PulseAudio / PipeWire への中継を含む) は cpal が頼まない。
- `RLIMIT_RTPRIO` (推奨): limits で `rtprio` を与える (NixOS なら `security.pam.loginLimits` に
  `{ domain = "@audio"; type = "-"; item = "rtprio"; value = "95"; }` と、ユーザーを `audio` group に)。上限が無い。
- rtkit で入ると、RT のスレッドが寝ずに使える CPU 時間の上限 (`RLIMIT_RTTIME`、hard 200 ms) がプロセスに掛かり、
  超えると kernel がプロセスごと SIGKILL する。過負荷でそこまで寝なかったスレッドは先に普通の優先度へ降ろす
  (ログに `demoted to normal priority instead of being killed`)。

### プラグイン

- CLAP: `~/.clap`、`/usr/lib/clap` (CLAP の規定)、nix の profile、`CLAP_PATH` (CLAP の規定)。
- VST3: `~/.vst3`、`/usr/lib64/vst3`、`/usr/lib/vst3`、`/usr/local/lib64/vst3`、`/usr/local/lib/vst3`、exe の隣の
  `vst3/` (SDK `module_linux.cpp`)、nix の profile、`VST3_PATH` (DAW の慣習)。
- LV2: `LV2_PATH`、無ければ `~/.lv2:/usr/local/lib/lv2:/usr/lib/lv2`
  (lilv の既定) と nix の profile。RDF の読み込み・DSO・状態の直列化は lilv (`flake.nix` が渡す)、ホストの側は
  `daw_plugin_host/src/lv2/` (module doc に一次情報)。
- **nix の profile** = `/run/current-system/sw` (NixOS の `environment.systemPackages`)・`/etc/profiles/per-user/<user>`
  (`users.users.<user>.packages` / home-manager の `useUserPackages`)・`~/.nix-profile` (`nix profile install`) の
  `lib/{clap,vst3,lv2}` (`daw_plugin_host/src/plugin_paths.rs` の `nix_profile_lib_dirs`)。NixOS でパッケージを入れれば
  環境変数なしで見える。
- daw_plugin_host は libstdc++.so.6 を自分でリンクする (C++ は使っていない)。C++ 製のホストと同じく global scope に
  1 本置いておかないと、libstdc++ を内蔵したプラグイン (VCV Rack) の中で 2 本が混ざって落ちる
  (`daw_plugin_host/build.rs` の `link_libstdcxx`)。
- **プラグインが探すライブラリ** (`libjack`・`libmpg123`・`libXinerama` など) は、NixOS では既定の検索先に無い。見つからないと落ちる・
  固まるプラグインがある (Renoise Redux) ので、普通の Linux のデスクトップにある一式と音声の形式のライブラリを flake が 1 つの
  置き場にまとめ (`flake.nix` の `pluginLibs`)、daw_plugin_host がどこにも無かったときに最後に見る場所として足す。プラグインが
  同梱しているものの方が先に使われる。場所はビルド時に exe へ焼くので、OS を更新したらビルドし直す。一式に足すときは
  `pluginLibs` に 1 行。仕組みは `daw_plugin_host/src/plugin_env.rs` (起動の先頭で自分を 1 回 exec し直す)。ホストからは JACK に
  接続しない。JUCE の WebView を使うプラグインの画面は、その部分が白いまま出ない (描くのは JUCE が起こす別のプロセスで、置き場が
  届かない。ホスト側だけで見つかると、使えないのに使えると判定するので、webkitgtk は置き場に入れない)。
- エディタ窓は X11 の top-level を daw_plugin_host の入れ子の compositor が受け、別の窓で開くときは本体の子 (xdg-foreign v2 の `set_parent_of`) にする。
  入れ子が落ちたら plugin_host は終わり、daw_gui は以後 `--editor-shell none` で起こし直す (再生は続く)。
  fcitx5 があれば私設の X へ橋渡しする (XIM を使うプラグインだけ日本語入力できる。JUCE / VSTGUI は不可)。
  プラグインの GUI の fd / タイマーは plugin-main の run loop に載る (CLAP `posix-fd-support` / `timer-support`、
  VST3 `Linux::IRunLoop` — `daw_plugin_host/src/run_loop.rs`)。VST3 はエディタを閉じている間も、`IPluginFactory3::setHostContext` と
  `initialize` に渡す context から同じ run loop を取れる (登録の持ち主は `module_cache.rs` の `Vst3Module`)。LV2 の UI は `ui:X11UI` だけを子窓として埋め込み、
  ホストが `ui:idleInterface` の `idle()` を run loop の周期で呼ぶ。Gtk / Qt の UI しか無いプラグインはエディタ窓を
  出さず、Par パネルで param を触る (`daw_plugin_host/src/lv2/ui.rs` の module doc)。
- WSL では、プラグインの OpenGL の GUI を閉じた後にプロセス (のスレッド) が終わるときに落ちないよう、WSL の D3D12 の
  ライブラリを起動時に読んだまま手放さない (`daw_plugin_host/src/wsl_quirks.rs`。renderer の dzn と同じ型)。
- エディタ窓に focus があるときのホストのショートカット (再生・保存・閉じるなど。一覧は `forwarded_editor_chords`): **ホストが先に
  取る** (エディタ窓に passive key grab)。X11 には「プラグインが使わなかったキー」を見分ける作法が無い
  (`daw_plugin_host/src/editor_keys.rs` の module doc)。プラグインのテキスト欄に Space を
  打つときは、デバイス行の ⌨ (「全キーをプラグインへ」) を ON にする — Bitwig / REAPER / Ardour と同じ形。
  掴んだキーを押している間は、他のキーもプラグインに届かない (grab の性質)。

### ダイアログ

ファイルを開く / 保存のダイアログと確認のダイアログは rfd の xdg-portal backend。確認・通知は常に `zenity` を
起こし、ファイルのダイアログは xdg-desktop-portal が居ないか、libdbus (実行時に読む) が無ければ `zenity` に落ちる。どちらも無いと **黙って
Cancel 扱い** になる (開けない / 保存できない)。`nix develop` は zenity を PATH に、libdbus を `LD_LIBRARY_PATH` に入れる。

### VOICEVOX

エンジンは DAW の外で用意する (dev shell には入れていない — 入れると OS に入れたエンジンより先に PATH で見つかり、
版も CPU / GPU も flake が決めてしまう)。`http://localhost:50021` が応答していればそれを使い、無ければヘッドレスエンジンを
自分で起こす。探す順は `DAW_VOICEVOX_PATH`、`~/.local/share/daw_01/voicevox_engine_path.txt`、エディタが展開したエンジン
(`~/.config/voicevox/vvpp-engines/`)、公式インストーラの置き場 `~/.voicevox/`、PATH の `voicevox-engine`。どこにも無く、
AppImage のエディタだけがあればエディタを起こす (`daw_gui/src/voicevox_engine.rs`)。

- **NixOS**: OS の設定で `voicevox-engine` という名前のコマンドを PATH に置く。
- **GPU**: 展開した `run` には、CUDA 版のときだけ `--use_gpu` を付ける (CPU 版に付けると起動しない)。`voicevox-engine` の
  ように包んだコマンドには付けないので、GPU で動かすならコマンドの側で付ける。
- **版**: ソングの小夜/SAYO・新しい波音リツ・ソングの 48 kHz は 0.27 から。古い版でも動く (小夜/SAYO はハミングだけになる)。
- **メモリ**: エンジンは歌わせるほど主記憶と GPU のメモリを取り、止めるまで返さない (0.27 の GPU 版で、ふだんの曲なら
  主記憶 5 GB・GPU 4 GB ほどで頭打ち)。
- **エンジンの版を替えると、歌と読み上げは作り直される** (キャッシュの鍵に版が入っている —
  `common/src/voicevox_engine_info.rs`)。作り直すのは、次にプロジェクトを開いたときか、歌を編集したとき。保存してある口パクは
  そのまま使い、歌を編集したときに作り直す。

## OS の口

| 用途 | 仕組み |
|---|---|
| 親子プロセスの stream | `$XDG_RUNTIME_DIR` の Unix domain socket (`common::ipc`) |
| worker pool の起こし | 名前つき共有メモリの futex (`common::os_event`) |
| 子プロセスの後始末 | 専用スレッドから spawn + `PR_SET_PDEATHSIG` + 子ごとの process group を kill (`daw_gui::job`)。daw_gui が crash したとき・後片付けを飛ばして終えたときに死ぬのは子だけで、子が起こした子孫 (プラグインの helper 等) は残りうる (残さないようにするには cgroup が要る) |
| 共有メモリの名前 | `/dev/shm` に残るので、異常終了の残りを各プロセスの起動時に回収 (`common::shmem::reclaim_orphans`) |
| RT スケジューリング | `SCHED_RR` (`RLIMIT_RTPRIO` か rtkit。`common::rt_thread`) |
| plugin-main の待ち | `poll(2)` (`daw_plugin_host/src/os_loop.rs`) |
| OS の終了要求 | SIGTERM / SIGINT / SIGHUP (`daw_gui/src/session_end.rs`) |
| エディタ窓のホストのショートカット | ホストが先に取る (passive key grab)。⌨ で外す |
| クリップを窓の外へファイルとしてドラッグ | winit の `start_drag` (`text/uri-list`。`daw_gui/src/view/runner/os_file_drag.rs`)。非同期 |
| 2 つ目の起動 | `flock` + Unix socket (`daw_gui::single_instance`、ユーザー単位 — `$XDG_RUNTIME_DIR`) |
| 動画プレビューの検査 (`--smoke-test`) | ext-foreign-toplevel-list で窓を探し `grim -T` で撮る |

## まだ無いもの

- **XEmbed の embedder の全部** (CLAP `gui.h` と VST3 の `kPlatformTypeX11EmbedWindowID` が前提にしている)。知らせるのは、
  埋め込んだこと・窓の activation・focus の出入りだけで、プラグインからの `XEMBED_REQUEST_FOCUS` や Tab の受け渡しは無い。
  キーボードの focus はプラグイン自身が取る (JUCE / Surge は取る) か、ポインタが子窓の上にある間だけ届く。プラグインが取った
  focus は、ほかの窓から戻ったときにホストが戻す (`daw_plugin_host/src/editor_focus.rs`)。
