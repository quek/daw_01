# daw_01

VOICEVOX 歌声合成を組み込んだ Rust 製 DAW。Cargo workspace (Edition 2024)、実行時は
`daw_gui` / `daw_audio` / `daw_plugin_host` の 3 プロセスが協調する。設計は [DESIGN.md](DESIGN.md)、
UI ライブラリ (`ui/` = daw-ui、旧 gui_01) の使い方と罠は [ui/CLAUDE.md](ui/CLAUDE.md)。

## 大原則

**方針**: 理想とベストプラクティスを追求する。そのためには実装コストを理由にせず、大胆に壊して作り直す。

**手段**: なるべく早く「動く状態」を作る。最小の動く形を先に作り、実際に動かして確かめてから広げる。
単純で堅牢な形を選ぶ。

- コストは行き先の設計を選ぶ理由にしない (安く済む妥協案を選択肢に並べない)。道筋 (どの最小形から
  始めるか) と、見積もりが膨らんだときに相談する判断には使う。

- 品質は捨てない: RT 制約・アーキテクチャ不変条件・FFI 境界の規則は守る。

## Development Workflow

**Makefile が SSoT。素の `cargo build --workspace` / `cargo test --workspace` は使わない**
(examples まで毎回フルビルドする無駄が出る)。

```bash
make build          # 実行 3 exe をビルド (debug)
make run            # daw_gui をビルド × 起動
make test           # テストを持つ package のみ (daw_gui を起動する。下記)
make test-nolaunch  # そのうち daw_gui を起動しない target だけ
make test-real-vst3 DAW01_TEST_VST3_<名前>=<.vst3>  # 実物の VST3 の検査 (#[ignore]。env は make の引数で)
make test-real-audio  # 実物の出力デバイスを開く検査 (#[ignore]。DAW を閉じて回す。`make test` の最後は閉じていれば回し、起動中なら「回していない」と出す)
make test-wayland   # Linux: 入れ子のエディタ (editor_shell) を私設の sway headless で検査 (#[ignore]。nolaunch の target に入るが回るのはここだけ)
make clippy         # -D warnings
make check          # 型検査のみ
make arch-lint      # アーキテクチャ不変条件の機械検査
make gates          # 常設ゲート (clippy / test / test-nolaunch の前提条件)
make license-check  # ライセンス表示 (REUSE / GPLv3 互換性)
make clean-keep-release  # release の 3 exe だけを残して target/ を空にする (target/ が大きくなりすぎると make が知らせる)
make audit          # 依存の脆弱性・供給網攻撃 (network 要)
make fetch-ffmpeg   # third_party/ffmpeg 取得 (gitignore なので fresh machine で必須)
```

特定 crate / test だけなら `cargo check -p <crate>` / `cargo test -p <crate> --test <name>` に
絞ってよい。避けるのは `--workspace` の無条件多用。

**Linux** は flake.nix の dev shell の中で同じ make を打つ (FFmpeg / binding / C のライブラリは flake が渡す)。
**Claude は `direnv exec . make ...` で打つ** (nixpkgs は OS の版)。素の `nix develop` は `flake.lock` の版なので、混ぜるとビルドし直しになる。
**Windows は保守対象外** (2026-12-20〜)。`#[cfg(windows)]` のコードは残すが検査しない。壊れた所は Windows で
作業するときにそこで直す。
詳細と Windows との違いは [docs/linux.md](docs/linux.md)。

**`gates` は `clippy` / `test` / `test-nolaunch` の前提条件**なので、意識せず必ず通る
(license-check + lockfile-guard + 「`Cargo.lock` を変えたのに `make audit` を通していない」の検出 +
`-p daw_gui` 単独と `make build` で依存の feature が揃っているか — 揃わないと daw_gui.exe が毎回作り直し。
`scripts/feature_unification_check.sh`)。
`audit` 本体は advisory DB にネットワークが要るので前提条件にはしない — 代わりに
**lock が HEAD と違うのに監査済みスタンプと一致しなければ落ちる**。`cargo update` を打ったら
`make audit`。方針は `deny.toml`、`ignore` を足すときは「何を / なぜ / どうなったら見直すか」を
コメントで必ず書く (見直しは期限ではなくイベントで書く。無言の ignore は禁止)。

worktree を消すのは、main へマージした後に `git worktree remove .claude/worktrees/<名前>` と `git branch -d <ブランチ>`
(未 commit・未マージなら git が断る。断られても `--force` / `-D` で押し切らず、理由を見る)。**gitignore されたファイル
(`r.md` のメモ等) は黙って消える**ので、先に `git -C .claude/worktrees/<名前> status --ignored` を見る。

### `make test` は daw_gui を起動する

`daw_gui/tests/` の一部は **daw_gui 本体を `--script` で subprocess 起動**し、daw_audio /
daw_plugin_host まで spawn する。**ユーザーの DAW と並べて走ってよい**: 窓を出さず、データ・IPC は起動ごとに隔離し、
既定で「背景」(音の出ない合成デバイス・RT スケジューリングなし・nice・worker 4 本) になる
(正本は `daw_gui/src/background_run.rs`)。負荷の計測のように本番と同じ条件が要る `--script` には `--realtime` を付ける
(実物のデバイスを開く。`--script --gui` は `--mute` が無ければ背景にならず、音も鳴る)。
本体を人の起動と同じ形 (`--script` なし) で起こすテストには `--background` を付ける。

- **判定基準は 1 つだけ**: `grep -l CARGO_BIN_EXE_daw_gui daw_gui/tests/*.rs` (ディレクトリ形式の target
  `daw_gui/tests/<name>/main.rs` は配下全体を `grep -rl`)。**名前で判断しない**
  — `pdc_real_vst3` / `sidechain_real_vst3` は smoke が付かないのに起動し、`arr_widget` /
  `pr_widget` / `font_picker` は起動しない。`--test` で名指ししても基準に当たれば起動する。
- **起動を伴わない検証だけなら `make test-nolaunch`**。対象は Makefile が上の基準から毎回導出する
  ので、手で列挙しないこと。起動する test (`make test`・基準に当たる `--test`・`--script` の headless) は
  許可を取らずに回してよい。守るのは、ユーザーが起動している daw_gui / daw_audio / daw_plugin_host を
  kill しないこと (build が ERROR 5 で止まっても閉じてもらうよう頼む。[[feedback_no_kill_running_app]])。
  窓が前に出る起動 (`--gui`・`make run`・`--smoke-test`) だけは起動前に一声かける (知らせるだけで、返事は
  待たない。[[feedback_ask_before_launching_app]])。
- **全件 (`make test` / `make test-nolaunch`) は自分の判断で回さない**。変更に関係する target を
  `cargo test -p <crate> --test <name>` / `--lib <filter>` で名指しで回し、全件が要ると判断したら
  回す前に一言断る。全件は統合後に 1 回 ([[feedback_gates_cadence]])。
- `scripts/preflight_no_running_app.sh` が前提条件で止める (ユーザーが手で打っても効く): `make run` /
  `make run-release` / `make test-real-audio` は DAW が起動していれば、`make test` / `test-real-vst3` / `test-wayland` は
  起動中の DAW がこの repo の `target/debug` の exe のときだけ (ビルドが子 exe を差し替える)。
  迂回は `DAW01_SKIP_PREFLIGHT=1`。

### ビルドと検証の区別

`clippy` / `check` は実行バイナリを作らず、`cargo test` / `make test-nolaunch` も 3 exe を揃えない
(test 系で 3 exe を揃えるのは、`build` を前提条件に持つ `make test` だけ)。`target/debug/daw_gui.exe` を走らせる前に
必ずビルドする。**子プロセスの挙動を変えたら `make build` で 3 exe を揃える** — 子 exe が古いと
IPC の decode に失敗し、「再生が止まる」形で出る ([[feedback_workspace_build_for_protocol_changes]])。
起動中のプロセスのバイナリは上書きされないことがある (Windows の ERROR 5)。

### IPC 境界で送る型

protocol 型 (`AudioCommand` / `AudioEvent` / `PluginCommand` / `PluginEvent`) と、それが保持する
内側の型すべてに `#[derive(bincode::Encode, bincode::Decode)]` が要る。足したら `make build`。

### vendored FFmpeg

`third_party/ffmpeg` は gitignore なので fresh machine では `make fetch-ffmpeg` (idempotent、
`build` / `test` / `check` の前提条件)。取得は URL + sha256 固定 + ミラーへの fallback で、pin の
SSoT は `scripts/ffmpeg_pin.sh` (取得は `scripts/fetch_ffmpeg.sh`)。詳細と LGPL 上の義務は [docs/ffmpeg_mirror.md](docs/ffmpeg_mirror.md)。

**git に無いので `rm` / `git worktree remove` が third_party junction を辿ると本体ごと消え、
復元できない** (2026-06-14 に実際に起きた)。Claude Code の worktree は `.worktreeinclude` で
実コピーされるのでこのハザードは無いが、手で junction を張ったら消す前に
`cmd //c rmdir <junction>` で外すこと。

## スクリプトの書き方

**PowerShell 禁止。bash を既定**とし、**JSON を構造的にパースするものだけ Python (stdlib のみ)**
で書く (Linux でも動くこと。[[feedback_no_powershell_cross_platform]])。

## 応答・コミット

- 応答は日本語 / コミットメッセージは日本語 / 技術用語は英語のまま可
- 会話を compaction するときは、要約に次を残す: 作業中の worktree パスと branch / この session で
  作った commit (hash と件名) / 未 commit の変更ファイル / 回した検証とまだ回していない検証 /
  ユーザーの sign-off 待ちの項目。再開後の確かめ方は [[feedback_verify_git_state_after_compaction]]。

## Coding Principles

### 最終形まで実装する

**禁じているのは「途中で報告して承認を待つこと」であって、計画を段階に割ることではない。**
1 つの作業は 1 体 (自分か agent 1 体) で直接進める。だめなのは「Phase 1 完成しました。Phase 2 に進みますか」で手を止めること
([[feedback_dont_stop_prematurely]])。実装方針 / 分割単位 / 命名 / テストの粒度、一次情報を
読めば決まること、同じ root cause の同件修正 ([[feedback_sibling_occurrence_check]]) は聞かずに進む。

**止まって聞く場面は 4 つだけ**:
- **着手前** — UI の見せ方・操作 (閉じ方 / 移動 / リサイズ / 永続範囲 / 並び / 背後操作) を確定
  させる。省くとイメージ違いで全書き直しになる ([[feedback_grill_ui_presentation_first]])。
- **着手前** — 要件が 2 通りに読め、どちらを取るかで作るものが変わるとき。**1 問ずつ、上流から、
  番号付きの選択肢で** ([[feedback_one_question_at_a_time]] / [[feedback_numbered_question_options]])。
- **commit の直前** — 実機 / 視覚の sign-off ([[feedback_confirm_before_commit]])。
- **完全に手詰まりのとき** — 権限・外部要因で先へ進めないと確定したとき。

作業が残っているのに、次の形で turn を終えない — 次にやることを書いただけの要約で終える /
「よければ続けます」と申し出て返事を待つ / 残りの作業を止めない決定事項を並べて返す /
turn が長くなった・区切りがついたという理由で報告する。

聞くとき (と、ユーザーの質問に答えるとき) は、その文をターン最後のメッセージに書いて止まる。
tool 呼び出しの前や合間に書いた文はユーザーに届かないことがある ([[feedback_answer_in_final_message]])。

### まず調べる

一次情報 (公式ドキュメント / spec ファイル / 参照実装ソース) を引用 URL・行番号つきで確認して
から書く。推測で書かない。ユーザーの発言は調査の方向ヒントとして扱い、最終根拠は一次情報で取る。

主張は、結論が使われる**その経路で**実際に動かして確かめる。測定器が交絡していないか
(`env -i` 相当の対照 — [[feedback_diagnostics_can_lie]]) と、母数・分母は数える。

「調べた」と「確かめた」は別。「呼んだ」と「効いた」も別 ([[feedback_called_is_not_worked]])。

### SSoT / エラー

- 同じデータを複数箇所に複製しない。「誰が所有し誰が更新するか」を決めてから実装する。
- **規範も同じ**。機械が持てるものは機械に持たせ、散文は 1 行要約 + リンク。**原文を引用して
  再掲しない** — 片側だけ更新されて静かに食い違う。
- `?` を安易に `ok()` / `unwrap_or_default()` に置き換えない。FFI・CLAP コールバック・IPC の
  エラーは根本原因を調べてから対処する。
- 最小限の実装で目的を達成する。不要な抽象化を作らない。1 関数 1 責務。

### テスト

**自動で確かめられることをユーザーに頼まない。**
- Rust の `#[test]` で書けるものは書いて自分で回す。
- GUI / IPC / 再生を跨ぐ切り分けは `daw_gui --script <js>` の headless モードで自分でやる
  (`daw_gui/tests/scripts/*.js` はそのシナリオ記述であってテストではない)。同じ実機操作を何度も
  頼まない ([[feedback_prefer_headless_verification]])。**頼むのは最終 sign-off だけ**。
- 逆に**自明な修正に回帰テストを書かない**。本番の算術をテストへ写して突き合わせるだけの
  テストは特に禁止 ([[feedback_no_tests_for_simple_cases]])。

### デバッグ

実データから始める (コードパス推論より速い)。上流→下流 (UI/コマンド → Model → IPC →
Plugin Host → プラグイン本体) の順で切り分ける。個別関数が正しくてもパイプライン全体が
壊れていれば無意味なので、フルサイクルで検証する。

## Real-Time Audio の制約（最重要）

オーディオコールバック (daw_audio の再生スレッド、および CLAP / VST3 / LV2 / builtin プラグインの `process()` に至るパス) では
次を厳守する。違反するとドロップアウト・クラックルが起きる。

- **ヒープ確保禁止**: `Vec::new()` / `format!()` / `String` / `.collect()` / `Box::new()` を
  呼ばない。バッファは再生開始前に確保して使い回す
- **ロック禁止**: ブロッキングロックを取らない。UI ↔ 再生スレッドはロックフリーキューか Atomic
- **I/O 禁止**: ファイル I/O・ログ出力・`println!` を呼ばない
- **システムコール最小化**: `Instant::now()` は許容、`thread::sleep` は避ける

## アーキテクチャ不変条件

[docs/plan_arch_refactor.md](docs/plan_arch_refactor.md) で確立。**`make arch-lint` が機械検査**し、
`/arch-review` skill が定期監査する。**「何を違反とみなすか」の SSoT は `scripts/arch_lint.sh`**
(サイズ budget の測り方だけ `scripts/loc_budget.py`)。

**`make arch-lint` の exit 0 は「違反ゼロ、または `scripts/arch_lint_baseline.txt` に記録済みの
ものだけ」を意味する。** baseline に無い違反が 1 件でもあれば exit 1 (行単位 ratchet)。
以前は違反があっても常に exit 0 で、終了コードだけ見て「OK」と報告され続けていた。
**恒久的に正当な箇所は baseline ではなく行内マーカー** `// arch-lint: allow-<名前>`
(区別しないと負債が「正当」として永久に隠れる)。baseline の書式は同ファイル冒頭が正本。
`<名前>` は check 名そのままではなく、`scripts/arch_lint.sh` の `strip_allowed` と `scripts/loc_budget.py` の
`ALLOW_MARKER` に渡している語 (例 `allow-infinite` / `allow-fn-nesting`)。

> **arch-lint のパターンにバックスラッシュを使わないこと。** make (MSYS2) 経由だと grep へ渡す
> argv のバックスラッシュが落ちる。POSIX ブラケット式 (`[(]` `[]]` `[[:space:]]`) と `grep -w` で
> 書く。これを踏んで **8 チェック中 6 つが無言で無効化されたまま「OK (違反なし)」を出していた**。

1. **安定 id addressing**: プロセス境界・イベント・永続参照に positional index を使わない。
   device = `Device::id()` (plugin / native / parallel が同じ id 空間)、send = `Send.id`、note/point/audio event = 要素 id。
   **「削除/並べ替えで参照を貼り替える補償コード」を書き始めたら設計が誤り**。
2. **wire は blob-less**: `LoadSong` の Song は `state` / `ara_archive` を構造的に除外する
   (PluginInstance の手書き bincode Encode)。protocol に `Vec<f32>` / `Arc<[u8]>` の bulk を
   直載せしない (専用 message / WAV materialize / id 参照で運ぶ。16MB wire 上限は防御であって
   「大きくして解決」しない)。
3. **宛先は型で表現**: IPC は `AudioCommand` / `AudioEvent` / `PluginCommand` / `PluginEvent`。
   単一 enum (旧 MainToChild / ChildToMain) に戻さない。「相手が無視する variant の no-op arm」が
   生えたら分割が壊れているサイン。
4. **RT スレッドは無限待ち・確保・解放をしない**: 他プロセスの完了待ちは有界
   (`DISPATCH_TIMEOUT_MS`) + quarantine (`common/src/plugin_ref.rs` の poisoning contract)。
   重い作業は off-thread で構築し rtrb ring で swap。
5. **Song 編集の副作用は単一の口**: undo snapshot / dirty / epoch / 子プロセス sync 予約は
   `edit_song()` チョークポイントが無条件で担う。手動 `push_undo_snapshot`・whitelist・
   view からの song 直接可変参照を追加しない。
6. **live と export は同じ render 関数** (`render_master_buffer`): master fx / master gain を
   含む「1 buffer を描く」処理を二重実装しない。聴き方・見方の状態 (SC Listen / device scope) は
   Song に載せず `NativeIo` 引数で渡し、export は `NativeIo::default()` を使う (書き出しに試聴が
   焼き込まれない)。
7. **fingerprint handshake**: wire を渡る型を新ファイルへ切り出したら `common/build.rs` の
   `WIRE_SOURCES` に必ず追加する (protocol 変更の検出網に穴が開く)。
8. **daw-ui core はドメイン知識を持たない**: DAW 固有 widget (arrangement / piano_roll) は
   `daw_gui/src/widgets/` で `common::model` 直結。mirror 型・翻訳 request enum を作らない。
9. **サイズ budget**: **実コード行 (ncloc = 空白・コメント・doc comment を除いた物理行)** で
   1 ファイル **1,000 行** / 1 関数 **300 行** / インデント **6 段**。超過したら分割してから
   足す。**テストコードは対象外**。現在値は `python scripts/loc_budget.py --report`。

**不変条件 5 / 6 に対応する arch-lint チェックは無い。2 / 8 のチェック (`BLOB-IN-PROTOCOL` / `UI-DOMAIN`) も、
`common/src/protocol.rs` の `Vec<f32>` / `Arc<[u8]>` と、daw-ui core (`ui/crates/ui/src`) から撤去した
既知の 3 symbol を grep するだけで、本文の大半は検査しない。** この 4 件は上の本文が実質唯一の
強制手段なので、圧縮しないこと。

## FFI 境界

- ポインタの null / 境界チェックを必ず行う。整数キャストは `saturating_add` / `try_from` を優先。
  MIDI デバイスやプラグインが書き込むイベント配列はサイズ上限を検証する。
  `from_raw_parts` / `copy_nonoverlapping` は長さの妥当性を検証してから使う。
- **「自分の側で対応する呼び出しが見当たらないから dead」と判定して削除するな。**
  相手側 (wgpu / driver / OS) が**内部で**その protocol / state を消費していることがある。
  実例: worker 側の keyed-mutex Acquire/Release を dead と判定して削除したら、wgpu の DX12 /
  Vulkan import 側がそれを消費していて imported texture が全 pixel 透過になった (`c2ae697` →
  反転 `6b5eebd`)。削除前に一次情報で「相手側で何が起きるか」を確認し、**実機 smoke test で
  挙動が変わらないことを目視**する。不明なら削除しない ([[feedback_no_dead_judgment_at_ffi]])。

### プラグインエディタ窓 (Windows)

設計正本は [docs/plan_plugin_editor_topwindow.md](docs/plan_plugin_editor_topwindow.md)。
**エディタ窓は daw_plugin_host が作る top-level で、owner は daw_gui の本体窓。daw_gui が窓を
「作って」はいけない** — 窓が daw_gui のプロセスに属すると JUCE の `isForegroundProcess()`
(前面窓の**プロセス ID** 比較) が false になり、cascade サブメニューが即 dismiss される。
禁止されるのは「窓の所属プロセス」であって「所有関係」ではない。owner と `WS_EX_TOOLWINDOW` は
必ずセットで、owner が先。CLAP GUI の呼び出し順の落とし穴も同設計正本 §9。

**Linux は Wayland 専用**: エディタは daw_plugin_host の入れ子 compositor (`editor_shell`) が受け、daw_gui が xdg-foreign v2 で
export した本体窓の子にする (設計は [docs/plan_wayland_native.md](docs/plan_wayland_native.md))。本体の中に出す
エディタは、同じ compositor が絵だけを daw_gui へ渡す (`editor_wire`。設計は [docs/plan_daw_screen_mv.md](docs/plan_daw_screen_mv.md) §5.5)。daw_gui の `--smoke-test` は
`grim` で撮る。検査は `make test-wayland`。

## Visual regression smoke test

video preview の暗転 / 全 pixel 透過 / 一様 fill は `build` / `test` / `clippy` を全部すり抜ける。
**video preview / texture sampling / shared-handle に触れる変更は commit 前に必ず通す。**

```bash
cargo run -p daw_gui -- --smoke-test daw_gui/tests/fixtures/smoke_test.mp4
# exit 0 = 描画されている / exit 1 = blank・一様・透過
```

判定閾値と fixture の作り方は `daw_gui/src/smoke_test.rs` の module doc が正本。

## 参照プロジェクト

- `ui/` — 自作 GUI ライブラリ daw-ui。API は crate doc-comments、サンプルは
  `ui/crates/examples/`、設計正本は [ui/docs/plan.html](ui/docs/plan.html)。
- `sing_like_coding` (作者ローカル) — 前作 Rust DAW。IPC / CLAP ホスト / オーディオエンジンの参照実装。
- `%APPDATA%\REAPER\Scripts\<user>\voicevox\` (作者ローカル) — VOICEVOX API 統合の参照実装 (Lua)。
- clap-host / clap-validator / nih-plug 等の clone 先は `.claude/skills/research-similar-impl/references.md`。
