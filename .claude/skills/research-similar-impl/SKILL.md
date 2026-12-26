---
name: research-similar-impl
description: |
  類似 DAW / CLAP ホスト / Rust オーディオプロジェクト（clap-host, clap-validator, clack,
  nih-plug, Meadowlark 等）、gui_01 (daw-ui)、VOICEVOX のソースコードと公式リファレンスを調査し、
  実装方針レポートを出力する。調査のみ行い、コードの編集は行わない。
  実装方針や参考実装の調査を頼まれたとき、implement skill から呼ばれるとき、
  または CLAP / VST3 / cpal / gui_01 / VOICEVOX API の使い方が不明なときに発動。
  「実装して」「バグを直して」等のコード変更の指示は implement が受ける。
argument-hint: "[調査対象の機能名]"
allowed-tools: Bash(git clone *), Bash(git pull *), Read, Grep, Glob, WebSearch, WebFetch, Agent
---
# 類似プロダクト & API リファレンス調査

$ARGUMENTS に関する調査を行い、daw_01 での実装方針を立てるためのレポートを出力する。

## 手順

### 1. 調査対象の特定

ユーザーの要求から実装対象の機能 / CLAP インターフェース / gui_01 (daw-ui) API / VOICEVOX API
を特定する。[references.md](references.md) の「機能と API の対応例」を参照。

### 2. リポジトリのクローン

[references.md](references.md) の調査対象プロジェクトから、機能に関連するものを `/tmp` にクローンする。

```bash
[ -d /tmp/clap-host ]      || git clone --depth 1 https://github.com/free-audio/clap-host.git /tmp/clap-host
[ -d /tmp/clap ]           || git clone --depth 1 https://github.com/free-audio/clap.git /tmp/clap
[ -d /tmp/clack ]          || git clone --depth 1 https://github.com/prokopyl/clack.git /tmp/clack
[ -d /tmp/nih-plug ]       || git clone --depth 1 https://github.com/robbert-vdh/nih-plug.git /tmp/nih-plug
[ -d /tmp/clap-validator ] || git clone --depth 1 https://github.com/free-audio/clap-validator.git /tmp/clap-validator
[ -d /tmp/meadowlark ]     || git clone --depth 1 https://github.com/MeadowlarkDAW/Meadowlark.git /tmp/meadowlark
[ -d /tmp/vst3_pluginterfaces ] || git clone --depth 1 https://github.com/steinbergmedia/vst3_pluginterfaces.git /tmp/vst3_pluginterfaces
[ -d /tmp/vst3_public_sdk ] || git clone --depth 1 https://github.com/steinbergmedia/vst3_public_sdk.git /tmp/vst3_public_sdk
```

- クローン先は `/tmp` 配下（作業ディレクトリを汚さない）
- `--depth 1` で軽量クローン
- 既存ならスキップ

gui_01 (daw-ui) は **`ui/`** に置いてある同梱プロジェクトなので、追加クローン不要。

### 3. 自プロジェクトの参照

- gui_01 のサンプル: `ui/crates/examples/{mixer, automation, embedded_host, sample_editor,
  ...}` — daw-ui の使い方の reference。DAW 固有 widget (arrangement / piano_roll) は
  `daw_gui/src/widgets/` にある (CLAUDE.md 不変条件 8)
- gui_01 のコア: `ui/crates/{platform,renderer,ui}/src/` — Widget API、scene 構造、
  HeavyCtx、LayoutPass の挙動を確認
- 前作 sing_like_coding (作者ローカルの別リポジトリ) — IPC / CLAP ホスト / オーディオエンジン

### 4. 調査

以下の A) と B) を調べる。問いが 1〜2 個に絞れているなら自分で直接読む。対象が広く、独立に進められるときだけ
Agent に分ける (各 agent には読む場所と問いを名指しする)。

**A) 類似プロダクトのソースコード調査**

クローン済みリポジトリ + gui_01 を Grep / Read で横断検索。調査ポイント:
- CLAP インターフェース（`clap_plugin_*`, `clap_host_*`, `clap_process`, `clap_event_*`）の呼び出し順序・契約
- VST3 インターフェース (`IPlugView` / `IComponent` / `IEditController` / `IAudioProcessor`) の呼び出し順序・契約
  (`vst3_pluginterfaces` のヘッダ、`vst3_public_sdk` の `samples/vst-hosting/editorhost`)
- RT オーディオスレッドの設計（ロックフリー・SPSC キュー・事前確保）
- プラグインのライフサイクル
- CLAP スキャン
- オートメーション / パラメータ変更
- MIDI → CLAP イベント変換
- プラグインウィンドウ埋め込み（`clap_plugin_gui`、X11 の子窓と、入れ子 compositor `editor_shell/`）
- サブプロセス化とその IPC

**B) 公式 API リファレンス・ガイド調査**

[references.md](references.md) の API ドキュメント URL を WebFetch / WebSearch で調査:
- CLAP 公式仕様・拡張（`ext/*.h`）
- `cpal` のスレッドモデルと制約
- `winit 0.31` の `ApplicationHandler` / event loop / `EventLoopProxy::wake_up` (user event は無い。daw_gui は `AppEventSender`)
- `wgpu 29` の Surface / SurfaceConfiguration / RenderPass
- gui_01 (daw-ui) の `Ui` / `UiHost` / `HeavyCtx` / `LayoutPass` API
- X11 / Wayland (`x11rb` / `smithay` / `smithay-client-toolkit`) の該当 API シグネチャ
- VOICEVOX Engine の HTTP API 仕様
- Rust 側のベストプラクティスとサンプル

### 5. clap-sys / x11rb・smithay / gui_01 の API 確認

`~/.cargo/registry/src/` 内のソースを Grep して実際の Rust シグネチャを確認する。
gui_01 は `ui/crates/` を直接 Grep / Read。

確認ポイント:
- `clap-sys` の型定義（関数ポインタのシグネチャ、`*const`/`*mut`、配列長フィールド）
- `smithay` は git の rev 固定なので、`~/.cargo/git/checkouts/` のその rev を読む
- gui_01 の widget API (`Ui::button_at`, `fader_at`, `knob_at`, `text_input_at`, `checkbox_at`,
  `waveform`)、`HeavyCtx::push_rect/text/lines/edit`、`Scene` 内の `RectCommand` / `LineSegment` /
  `LineBatch` / `GlyphArea` 構造体フィールド

#### ⚠️ バージョン整合性の確認（最優先）

`/tmp/<crate>` の clone は **GitHub main ブランチ**。crates.io で公開されている stable 版と
API が違うことがある。**main だけ見てレポートすると誤った設計判断になる**。

対策手順:
1. `Cargo.lock` で実際に solver が選んだバージョンを確認
2. `~/.cargo/registry/src/index.crates.io-*/<crate>-<version>/` の実ファイルを必ず Read / Grep
3. `/tmp/<crate>` の情報と食い違ったら **crates.io 側（実際にビルドされる方）を信じる**
4. Agent に指示するときは「crates.io の `<crate> = \"X.Y.Z\"` を基準に調査」と明示

既知の差分例は [references.md](references.md) の「crates.io 版と GitHub main で API が違う場合」にまとめてある。

### 6. レポート出力

[report-template.md](report-template.md) の形式で日本語でまとめる。

## 制約

- **調査のみ**。ファイルの編集・作成・ビルド・インストール等は一切行わない
- CLAP 仕様に関わる機能では `clap-host` と `clap` 本体を最優先で参照する
- VST3 に関わる機能では `vst3_pluginterfaces` のヘッダと `vst3_public_sdk` の editorhost を最優先で参照する
- Rust 設計パターンは `clack` / `nih-plug` を参照する
- 自プロジェクト前作 (`sing_like_coding`) の既存パターンも参照する
- gui_01 関連は `ui/crates/examples/` と `ui/crates/ui/src/` を参照
- 調査対象が x11rb / smithay / clap-sys / gui_01 の API に触れるなら、そのシグネチャ確認 (手順 5) は省略しない
