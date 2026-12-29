# plan: アプリアイコン (#47) とログのファイル化 (#48)

2026-06-13 に方針を確定し、実装済み。

## ログのファイル化 (#48)

- **`common::logging::init_tracing`** が、`tracing_appender::non_blocking` + 日次ローテーションで
  `AppDirs::production()/logs/<process>.YYYY-MM-DD` に**常時**出力する (背景スレッド書き込み = 呼び出し側はディスクを
  待たない)。検証用の起動 (`--script` / `--smoke-test` / `--background`) は、子も含めて `logs_check/` に書く
  (人の起動のログに混ぜない。置き場は環境変数 `DAW01_LOG_DIR` でも指せる)。debug ビルドはこれに加え stdout layer も付ける (`make run` + ログ grep の動線)。
- 返り値の `WorkerGuard` を各 `main` が保持し続ける (drop でログ欠落するため)。ファイルを開けないときは panic せず
  `None` に縮退する。
- オーディオ RT スレッドはログを出さないので、音への影響は無い。

## アプリアイコン (#47)

- **SSoT = `daw_gui/assets/icon.svg`** (ベクター原本)。絵柄はシアンの波形 5 本 + 八分音符アクセント、濃紺黒角丸プレート。
- **`daw_gui/build.rs` で build 時ラスタライズ** (resvg) し、256px RGBA を `OUT_DIR` に出力 → window アイコン用。
- `daw_gui/src/main.rs` の `window_icon()` が、バッファ長から edge を導出して winit の窓に付ける
  (寸法の定数を二重に持たない)。
