# daw-ui (旧 gui_01) — daw_01/ui/

Rust 製・モデルを Clone しない immediate-mode GUI ライブラリ。GUI のみを扱い、audio / IPC には
一切関知しない。daw_01 に統合され `daw_01/ui/` に置かれる（旧 sibling repo gui_01）。

skill / 共通の coding principle は daw_01 root の [CLAUDE.md](../CLAUDE.md) と `.claude/` に
一本化済み。この CLAUDE.md は **UI ライブラリ固有の技術ガイド** (クレート構成・
load-bearing invariant・高頻度の罠) のみを残す。

設計の詳細は [docs/plan.html](docs/plan.html) を参照 (正本)。
サブシステムを触るときにしか要らない低頻度の罠は [docs/known_traps.md](docs/known_traps.md)。

## クレート構成

Cargo workspace (Edition 2024)。

```
crates/platform/  (daw-ui-platform) -- winit 抽象、WindowBackend trait + 中立 AppEvent
crates/renderer/  (daw-ui-renderer) -- wgpu パイプライン (rect / glyph / line)
crates/ui/        (daw-ui-core)     -- Ui<'a, M> / Edit<M> / widgets / LayoutPass
crates/examples/  (mixer / waveform_validation 等) -- 動作確認サンプル
```

## Development Workflow

```bash
make build                            # ルート Makefile が SSoT (実行 3 exe)
make test-nolaunch                    # テスト (素の make test は daw_gui を起動する。root 参照)
make clippy                           # -D warnings (--all-targets。root 参照)
cargo run --bin mixer                 # mixer 動作確認
cargo run --bin waveform_validation   # 波形 UI 動作確認
cargo bench -p daw-ui-core            # criterion ベンチ
cargo test -p daw-ui-core --test no_clone_required   # trybuild (no-Clone 制約)
```

example を実機検証する前に必ず `cargo run --bin <name>` または `cargo build -p daw-ui-example-<name>` を明示する
(`<name>` は bin 名の `_` を `-` にしたもの。例: `waveform_validation` → `daw-ui-example-waveform-validation`。
素の `cargo build` は workspace 全体をビルドする。root CLAUDE.md「ビルドと検証の区別」の ui 版)。

## 設計上の不変条件 (load-bearing)

実装中は必ず守る。緩めない。

- ユーザ Model 型に `Clone` / `PartialEq` / `Hash` / `Default` を要求しない
- メッセージ型を導入しない。`Edit<M>` は `Box<dyn FnOnce(&mut M)>` で、`Application::Message: Clone` 伝染を構造的に防ぐ
- `derive` マクロ (Lens 等) 禁止: ライブラリは Lens のような derive マクロを提供せず、利用者に derive を書かせる API も作らない (公開 API は即時モード)。ライブラリ自身が定義する型 (公開の Style 型を含む) に `#[derive(Debug, Clone)]` 等の標準 derive を付けるのはこの対象外
- 差分検出は widget ID + プリミティブ末端値の hash のみ。ユーザ Model の構造体全体は触らない
- `Ui<'a>` の `'a` で借用ライフタイムを統一、GAT は使わない (stable Rust)
- ライブラリは audio / IPC / プロセス間通信に一切関知しない。`Edit` を返したところで責務を切る

このうち「Model に `Clone` / `PartialEq` / `Hash` / `Default` を要求しない」と「利用者に derive を書かせない」(`Application::Message: Clone` の伝染を含む) は `crates/ui/tests/no_clone_required.rs` (trybuild。derive を一切付けない Model で公開 API がコンパイルできることを確かめる。`make test` / `make test-nolaunch` が回す) で固定している。

## daw_01 側からの使い方

- **AppData は plain mutable struct**。Signal / Memo / derive は使わない。派生は method
  (`app.track_headers() -> Vec<TrackHeader>`) として毎フレーム計算し、重ければ view 側で
  1 frame 分キャッシュする。
- **イベント dispatch**: view から `Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::X))`
  (event 1 つなら `view::push_event(ui, event)`。表示中のタブを替えうる event は必ずこちら)、
  background thread から `AppEventSender::send_event` (winit 0.31 に user event は無いので、mpsc で運んで `EventLoopProxy::wake_up` で起こす。`daw_gui/src/app_event_sender.rs`)。`impl Model` 的な trait 接続は不要。
- **immediate-mode + `heavy()` escape hatch**: 大量描画 (ピアノロール / アレンジ) は
  `ui.heavy(id, |hctx| { ... })` の中で `hctx.push_rect` / `push_text` / `push_lines` を呼び、変わらない
  背景レイヤだけを `hctx.cached(viewport_key, |hctx| { ... })` で包む。cached の中身は viewport_key が
  前フレームと同じなら実行されない (前フレームの描画を再生するだけ) ので、ヒットテスト・`push_edit`・
  動的 overlay (カーソル線 / 選択範囲) は cached の外に置く。Edit は heavy の外なら `ui.push_edit`、
  中なら `hctx.push_edit` で積む。
- **背景スレッド** (autosave / playhead poll / MIDI / IPC bridge / VOICEVOX synth / plugin DB
  rescan) は `std::thread` + `AppEventSender`。**`tokio::time::sleep` は使えない**。
  `AppData` の handler から起こす thread (VOICEVOX synth / plugin DB rescan / 書き出し等) は
  `self.ipc.event_proxy` (`Arc<dyn BackgroundDispatcher>`、`daw_gui/src/dispatcher.rs`) の `send` で送る
  (中身は `AppEventSender` の wrapper。test では送った event を記録する実装に差し替わる)。
- **ダブルクリック**は `Ui::take_double_click_in_rect(rect)` (2 回目の release で成立) /
  `Ui::take_double_click_press_in_rect(rect)` (2 回目の press で成立。放さず drag する起点) を使う。
  閾値は `UiHost::set_double_click_threshold` (既定 400ms / 5px)。
- **UI のキーバインド・イベントは可視フィードバックが無いと動いたか判別不能**。迷ったら
  `AppData::handle_event` 冒頭に `tracing::info!(?event, "received")` を入れてログで確認し、
  確認後は削除する。残すなら `tracing::debug!` に落とす (既定の filter は `info` なので
  `RUST_LOG=info,daw_gui=debug` のときだけ出る。`debug-gui` のような cargo feature は無い) (`/debug-gui` / `/debug-ui` skill)。
- イベントループ (`daw_gui/src/view/runner.rs::Runner`)、ショートカット (定義は
  `daw_gui/src/view/shortcuts.rs` の `SHORTCUTS`、消費は `daw_gui/src/view/root.rs::dispatch_shortcuts` の
  `ui.take_shortcut`)、`WindowBackend` の配線 (上流の正準実装 `daw_ui_platform::WinitWindow` を
  直接使う) は該当ファイルを読む。

## Coding Principles (daw-ui 固有の上乗せ)

応答・コミットの言語、KISS / DRY、Single Source of Truth、まず調べる、エラーを握りつぶさない、
最終形まで実装する、妥協を選択肢に上げない — **共通の規範は root の
[CLAUDE.md](../CLAUDE.md) に一本化済み**。ここには daw-ui 固有の上乗せだけを書く。

### 最新の安定版を使う (上乗せ)
- **deprecated な API を新規コードで使わない**

### 外部 API の挙動を先に理解する (上乗せ)
- wgpu / winit / glyphon / taffy はバージョン間で breaking change が多い。**該当バージョン** の
  ドキュメント・examples を確認してから書く (後述「既知の罠」と
  [docs/known_traps.md](docs/known_traps.md) も参照)

### エラーを握りつぶさない (上乗せ)
- wgpu / winit からのエラーは根本原因を調査してから対処

### 要件にない変更を入れない
- 既存の挙動を勝手に変えない
- バグ修正ついでのリファクタリングは別コミット
- 仕様外のデフォルト値・初期状態・キーバインドを勝手に入れない
- ただし作業中に見つけた問題 (バグ・古いコメント等) は、タスク外でもその場で直す
  (memory `feedback_fix_found_problems_no_scars`)

### 新しく入れた抽象は次の機会に使う
- 新しい API / 抽象 (型/トレイト/モジュール) を入れた直後のタスクでは、その抽象を実用するのが既定
- 「KISS で見送る」と判断する場合は、なぜ今ここで使わないかを **明示的に書く**
- 例: `LayoutPass` の Phase 5 で `Padding` / `Gap` / `flex_grow` を入れたら、Phase 6 (mixer 拡張) では使う

### 使う側に boilerplate を強要しない
- ユーザに同じ workaround を書かせる API は **設計欠陥のシグナル**。利用者全員が同じ boilerplate を書く状況になっていたら、ライブラリで吸収すべき
- 改善のためなら **破壊的 API 変更を恐れない**。単一 workspace + Edition 2024 の利点を活かし、breaking change を入れたら全 example / test / docs を **1 commit で一括更新** する
- 「audio thread に Edit を送るかも」のような **曖昧な future-proof のために現実の全ユーザに boilerplate を強要しない**。必要になってから別 method (`frame_to_edits` 等) を追加すれば十分

### デバッグの層 (root「デバッグ」の上乗せ)
- **上流→下流**: OS イベント → winit AppEvent → InputAccumulator → `Ui::frame` → widget → Edit
  → Model → render。`Ui::frame` → render → 表示 のサイクル全体で見る
- クリック・キーバインドは「動いた / 動いてない」が見えないので、一時的な `eprintln!` を該当層に
  仕込んで切り分ける (daw-ui core / platform は `tracing` に依存しない。手順は root の `.claude/skills/debug-ui/SKILL.md`)

## 既知の罠 (winit / wgpu / glyphon / taffy)

実ビルド/動作で踏んだ落とし穴。新規実装で再発させない。**低頻度のもの (line pipeline の
sub-pixel quad / wgpu 29.x の offscreen・uniform / text_input のタイポグラフィ) は
[docs/known_traps.md](docs/known_traps.md) にある。**

### winit 0.31 (beta.5 に完全一致で固定。0.30 からの移行で踏んだもの)
- **rename**: `Resized` → `SurfaceResized` / `inner_size` → `surface_size` / `CursorMoved|Entered|Left` → `PointerMoved|Entered|Left` / `MouseInput` → `PointerButton` (`button` は `ButtonSource`。mouse 以外は `map_button_source` が `None` にする) / `super_key()` → `meta_key()`。`WindowEvent` / `Ime` / `MouseScrollDelta` は non_exhaustive で、`_` の arm が要る。**`PointerEntered` の後に `PointerMoved` は来ない**ので、Entered の位置を Moved として流す。primary でない pointer (複数の指) は無視する。
- **窓は `Arc<dyn Window>`、event loop は `&dyn ActiveEventLoop`**。`Arc<dyn Window>` は `Window` を実装しないので、`&dyn Window` を取る関数には `.as_ref()` で渡す。`Window` に `exiting` は無い: 終了時の保存は `drive_shutdown` の `exit()` 直前と、`run_app` が `Err` で戻った後 (`Runner::save_state_on_exit`、1 度きり)。`run_app` は handler を `Box` で取るので、`Runner` は `Rc<RefCell>` で共有する (`runner/wake.rs` の `RunnerHandle`)。
- **user event は無い**: background → UI は `AppEventSender` (mpsc + `wake_up`)。`proxy_wake_up` と `about_to_wait` の両方で drain する (wake はまとめられうるので、event の数だけ届くとは限らない)。
- **D&D は非同期**: `DragEntered` で `set_valid_dnd_actions` (宣言しないと OS には拒否に見える)、`DragDropped` で `fetch_data_transfer(UriList)`、中身は `DataTransferReceived` で届く。`FileDragTracker` が中立の `AppEvent::FileDrag{Entered,Moved,Dropped,Left}` にする (位置つき。drag 中は OS が pointer を握るので `PointerMoved` は来ない)。**自分が出した OS ドラッグが自窓へ戻ってきた分は `is_own_dragged_file_event` が捨てる**。
- **Wayland 専用** (env での切り替えは無い)。窓を作らない `--script` は compositor に繋がない (`display_backend::mark_headless`)。winit-x11 0.31 は libXfixes / libXext を dlopen するので、NixOS では flake の `runtimeLibs` に要る (無いと `LibraryOpenError` で event loop が作れない)。
- **IME**: `set_ime_allowed` / `set_ime_cursor_area` は deprecated。`request_ime_update` (`ImeRequest::Enable` / `Update` / `Disable`) を使う。winit の既定は IME 無効なので、focus 中に app が `ime_request()` を見て有効にする (`WindowBackend::set_ime_allowed(true)`)。

### winit 0.30 から変わらないもの
- **修飾キー**: `WindowEvent::ModifiersChanged(Modifiers)` は `mods.state()` で `ModifiersState` を取り、`control_key()` / `shift_key()` / `alt_key()` / `super_key()` の **新スタイル名** を使う。0.29 以前の `ctrl()` 等は使えない。
- **Modifiers** は MouseInput より先に届く前提で `InputAccumulator` 単独で track してよい。`MouseInput` に modifier を載せるパスは作らない (二重管理を避ける)。
- **drag 系 widget での Alt 真値**: 上の「Modifiers が先に届く」 性質の裏返しとして、 ユーザが Alt + マウスを **同時に** 離した release frame では `pointer.modifiers.alt` が **既に false** になっていることがある (ModifiersChanged が MouseInput(Released) より先に dispatch されるため)。 drag 中は Alt が押されていたのに release で「カクッ」と grid に飛ぶ symptom の正体。 **対処**: drag session 構造体側で `last_alt: bool` を持ち、 continuation frame (`!primary_just_released`) で毎フレーム update、 release frame では update を skip して直前値を保持する。 **drag overlay (描画 preview) と release commit (Edit 発行) の両方が `nd.last_alt` を読む**。 `pointer.modifiers.alt` を直接見ると overlay と commit が異なる alt 値で snap 計算を走らせて乖離する。 sticky alt (一度でも true なら以後ずっと true) で代用しない — Alt を一瞬触っただけで以後ずっと raw になる。
- **drag 系 widget の snap は「絶対位置 snap」 (delta-snap NG)**: `snap_beat(raw_delta, ..)` で **delta だけを round** すると、 anchor が grid 外に既にずれている場合 (例: 前回 Alt+drag で +0.078 拍ずらした) に release してもずれが永久残る (raw_delta が grid 倍数なら snap 後も同じ delta を加算するだけ → user 視点「grid に吸着しない」)。 **正しい実装**: anchor 0 の **編集対象端の絶対位置** (Move/ResizeLeft = `start_beat` / ResizeRight = `start_beat + len_beats`) を `SnapConfig::snap_delta_at_pivot(pivot, raw_delta, alt, zoom)` (= `snap_beat(pivot + raw_delta) - pivot`) で round → 差分 (`adjusted_delta`) を全 anchor に適用。 これで (a) 単一選択は最終位置が grid 上、 (b) 複数選択は anchor 0 が grid 上に吸着しつつ相対関係維持、 (c) overlay と release commit が同じ helper を共有して描画 / commit 完全一致。 Cubase / Live と同じ「nearest grid alignment」 動作。 helper は widget 内 internal fn `compute_*_drag_beat_delta` (`daw_gui/src/widgets/arrangement/mod.rs` / `daw_gui/src/widgets/piano_roll/geometry.rs`) として定義済。
- **drag 系 widget の short-click 化閾値**: arrangement / piano_roll の clip / note drag は短い drag を「click」 に格下げする閾値を持つが、 旧 16px は **過剰** で user の「ちょっとずらす / ちょっと伸ばす」 操作を一律 ignore して release で元位置 / 元長さに戻る symptom が出ていた (実用 DAW は 3-5px 程度)。 **正しい設計** は次の 3 つ:
  1. **grid に吸着している間は、押した所から 4px 動くまで元のまま** (Move も Resize も)。端を click しただけで grid から外れた端が grid へ動き、隣のクリップを上書きして消した実例がある。この規則は `SnapConfig::snap_delta_at_pivot` が持つので、上の「絶対位置 snap」 を通していれば widget 側に書くことは無い
  2. **吸着が無ければ (Alt / トグルが切)、1 の閾値は無い** (Resize はどんなに小さな動きも効く)
  3. **Move の 4px 未満は click** (選択)。トグルが切でも同じで、Alt を押している間だけ skip する (raw 微調整の明示意図)。Resize は click にしない (resize handle 上の click は意味がない)
- **隣接 resize widget の共有境界は in-rect 優先 (後勝ち + 外側拡張ハンドルは内側を奪う)**: clip / note のように左右端 resize ハンドルを rect の **内外 ±handle_px** に張る widget は、 隣接要素 (`A.right == B.left`、 連続同音 note / 接触 clip) があると B の左端外側ハンドル `[B.left-px, B.left)` が **A の rect 内部に食い込む**。 hit-test を「visible 走査で match ごとに後勝ち上書き」 で書くと、 cursor が A の rect 内 (`A.right-px ≤ cx < A.right`) でも後ろの B が常に勝ち **A の右端を一切掴めない**。 **正しい設計**: match を「rect 内部 (in-rect)」 と「外側拡張のみ (outer)」 の 2 tier に分け **in-rect を outer に無条件優先** (同 tier は resize edge への水平距離が近い方、 同距離は後勝ち)。 各 widget が「自分の rect 側ハンドル px を所有」 し、 共有境界は半開区間で後者 (B) 内側になる。 piano_roll は `note_hit` / `note_hover_cursor` 共有の internal `note_hit_in` で実装済 (hover カーソルが指す要素 = drag で掴む要素 を構造保証)。 **arrangement の `clip_hit` も同じ in-rect 優先ループ**。 今後 左右端 resize ハンドルを内外に張る新 widget を足すときは、 この 2 tier (in-rect 無条件優先 / 同 tier は edge 距離) を最初から踏襲する。

### taffy 0.10
- **`Dimension::auto()` の flex 親に `flex_basis: 0` の grow-only 子** を入れると fit-content = 0px に潰れて `flex_grow` の比例分配が起きない。`LayoutPass::flex` は親の size を `Dimension::percent(1.0)` で「親の利用可能領域いっぱい」にしてこれを回避している。
- **`FlexDirection` / `NodeId` は `taffy::prelude` 経由でしか pub されていない**。`pub use taffy::{...}` ではなく `pub use taffy::prelude::{FlexDirection, NodeId}`。

### glyphon (cosmic-text)
- テキスト幅は `Ui::measure_text` (`crates/ui/src/text_metrics.rs`、cosmic-text で glyphon と同じ shape) で測る。`UiHost::frame` は measure 用の `FontSystem` を自前で持ち、daw_gui は renderer 所有のものを `UiHost::frame_with_fonts` で注入する (measure と raster で同じ font DB を使うため)。
- 全テキスト (prefix + preedit + suffix) を **1 つの `GlyphArea`** で描画する方が並びの計算が安定する (glyphon が実 advance で並べる。caret / 選択の x は `Ui::measure_text` で測り、ASCII 7px / CJK 14px のような固定幅の概算は使わない)。

### immediate-mode + Edit queue (UiHost が自動対処、利用者の boilerplate 不要)
- build closure は **古い model 値** で 1 度だけ走り、そのフレームの Edit は closure の後に apply される。だから Edit が出たフレームの scene は 1 つ古い値を描いている。
- `UiHost::with_window(Arc<W>)` で構築して `ui.frame(&mut model, ...)` を呼ぶと、frame が Edit の apply と、Edit / focus 変化があったときの `request_redraw` を内部で行い、apply 後の値は次のフレームで描かれる。利用者は apply ループも redraw 判定も書かない (全 example に同じ boilerplate を書かせたら sample_edit_ops で漏れた —「使う側に boilerplate を強要しない」)。
- **操作 (クリック / ショートカット / 欄の Enter など) の次の 1 フレームには、キーも IME も載らない** (`InputAccumulator` の
  型の doc)。操作が開いた欄に続けて打った字はその欄に、閉じた欄の次のキーはアプリに届くので、欄や popup の側で手当て
  しない。`FrameInput` を直に渡すテストでは、操作と次のキーの間に空のフレームを 1 つ挟む。
- audio thread 連携等の advanced 用途では `frame_to_edits(&model, ...) -> Vec<Edit<M>>` を使う (利用者が apply タイミングと request_redraw 制御)。
- offscreen / headless test では `UiHost::no_redraw()` を使う。

### click は「press も release も同じ widget」 (`Ui::primary_click` が唯一の口)

- **`rect 内 && pointer.primary_just_released` を click として直接読まない。** 別 widget で
  始めたドラッグの終わり (数値欄を縦にドラッグして dropdown の上で離す) まで click に化ける
  (daw_01 r.md #122)。 widget ごとに `press_started_inside` を持つ方式も、 press を受けた
  widget が release 側より後に描かれる配置で釣り合わず同じバグが再発する。
- press の所有者は `UiHost` が 1 つだけ持つ ([`crates/ui/src/click.rs`](crates/ui/src/click.rs))。
  click widget は `ui.primary_click(wid, inside)` を毎フレーム呼ぶ (press フレームで所有者
  になり、 release フレームで所有者なら `clicked`)。 ドラッグ系 widget は press を掴んだ
  フレームに `ui.claim_press(wid)` で所有者を名乗る (行の中の fader を掴んで行の上で離しても
  行の click にならない)。 所有者は release フレームの末尾に消える。
- テストで click を模すときは **同じフレームに `primary_just_pressed` と `primary_just_released`
  の両方** を立てる (release だけの frame は誰の click にもならない)。

### 後から出る Edit を束ねる宣言は `push_prelude_edit` で積む

- widget の応答 (ドラッグが始まった) を見てから積む「束ねる宣言」は、widget が同じフレームに既に積んだ
  最初の値より後ろに並ぶ (press で飛ぶ値 / 閾値を越えたフレームの値 / ホイールの最初の notch)。
  宣言を開く側は `Ui::push_prelude_edit` (通常の Edit より先に適用)、閉じる側は `push_edit` で積む。
  適用順と「同じフレームに A を離して B を掴む」ときの挙動は [`crates/ui/src/edit.rs`](crates/ui/src/edit.rs) のモジュール doc。
- 他の Edit の宛先を替える Edit (表示中の文書の切り替え) は `Ui::push_epilogue_edit` で積む (理由は同じモジュール doc)。

### 子 widget がホイールを使う: `claim_wheel_in_rect` は 1 フレーム遅れで効く

- `scroll_area` は **中身の closure より前に** ホイールを消費する。中に置いた widget (EQ カーブの点で
  ホイール = Q 等) が `take_scroll_in_rect` を呼んでも、あふれた祖先が先に取っていて永久に届かない。
- ホイールを使う widget は **毎フレーム** `ui.claim_wheel_in_rect(rect)` を呼ぶ。`scroll_area` は
  **前フレームに claim された矩形** の上ではホイールを消費しない ([`crates/ui/src/wheel.rs`](crates/ui/src/wheel.rs))。
  前フレームの宣言を読むので、claim した最初のフレームは祖先が取り、claim をやめた次のフレームまでは
  祖先が譲り続ける。headless テストでホイールを流すときは、先に hover だけのフレームを 1 つ挟む。

### 矩形の中をドラッグする点 (`xy_point_at`) の作法

- press は当たり円の中なら `claim_press_at` (近さつき) で名乗る (`take_drag_in_rect` は claim しないので、行の中に
  置く点 / ハンドルには使わない — 親の `drag_list` が行ごと動く)。当たり判定が重なりうる点 / ハンドルを新しく
  書くときも同じ口 + `nearest_under_pointer` (hover / ホイール) で「近い 1 点だけ」にする ([`crates/ui/src/click.rs`](crates/ui/src/click.rs))。
- 押したまま Esc で press 時の位置へ戻す (knob / fader と同じ `drag_cancel_requested` の契約)。
- `XyPointResponse::wheel` は notch 単位 (入力層の `LINE_HEIGHT_PX` で px から戻す)。`wheel_active` は
  最後のホイールから 400ms 立っていて、caller がホイールの一連を undo 1 step に束ねる窓に使う
  (窓が閉じるフレームを起こすため、active の間は widget が `request_redraw` する)。
- 値は矩形内の座標 (px) のまま返す。意味 (周波数 / ゲイン) への写像は caller が持つ (core にドメイン知識を入れない)。

### widget state の downcast
- `state: HashMap<WidgetId, Box<dyn WidgetState>>` から型復元するとき、`Box<dyn WidgetState>` 自身に WidgetState の blanket impl が当たって外側 Box の TypeId を返すバグに注意。`&mut **entry` で明示的に deref してから `as_any_mut().downcast_mut::<S>()` する (回帰テストあり)。

### shortcut の属性は **登録側が宣言** する (`set_typing_only` / `set_repeatable`)

- **非 char キー (矢印 / Home / End) を shortcut に bind したら `ShortcutMap::set_typing_only`
  を必ず併せて宣言する**。 shortcut 層は frame 頭で `keyboard_events` から consume するので、
  宣言しないと typing 中も global 消費され **全 text_input のカーソル移動と、矢印で候補を
  選ぶ picker (`TextInputResponse::nav`) が丸ごと死ぬ**。 素の文字キーは `bare_char_key` 判定で
  自動的に typing 中 suppress されるが、矢印はそこに該当しない (daw_01 r.md #67)。
- **OS の auto-repeat (押しっぱなし) は既定では shortcut にしない**。 shortcut は Delete /
  複製のような離散コマンドに bind されるので、 repeat で連射されると「Delete 長押しで
  トラックが次々消える」 類の破壊的挙動になる (daw_01 r.md #43)。 連続適用が自然な nudge 系
  だけ `ShortcutMap::set_repeatable` を宣言する。 宣言した shortcut は 1 フレームに複数回
  積まれうるので、 `Ui::take_shortcut(name)` (1 回だけ消費) ではなく
  **`Ui::take_shortcut_count(name)`** で受けること — 前者だと押しっぱなしの適用量が
  フレームレート次第で目減りする。 標準名の `undo` / `redo` も、続けて打つと 1 フレームに
  まとまるので同じ口で受ける。
- 旧実装は `is_typing_only_shortcut(name)` という自由関数が `"piano_roll.edit_lyric"` /
  `"daw.goto_timeline_home"` のような **アプリ固有 name** をハードコードしていた
  (= 汎用 UI ライブラリがドメイン知識を持つ)。 属性は binding の性質なので登録側が持つ。

### text_input の buffer 動作 (uncontrolled)
- **`text_input_at` は `was_focused == true` 中は `TextInputState.editor` ([`text_edit.rs`](crates/ui/src/text_edit.rs) の編集モデル) を source-of-truth にする** (uncontrolled mode)。`text` 引数は **gained_focus 時の初期値** としてのみ使われ、 focus 中の typing は buffer を mutate する (毎フレーム reset しない)。 これにより piano_roll の歌詞 inline 編集 (#017) など「commit するまで model に書かない」 UX が caller boilerplate なしで実現可能。
- **focus 中に外部から `text` 引数が変わっても buffer は反映しない** (= ユーザの typing が消えない)。 controlled 動作 (per-keystroke の model 更新) を望むなら caller が on_change で model 更新する既存パターンで OK (text == buffer なので挙動完全互換)。
- **元に戻す / やり直しは欄の中だけの履歴**: 入力中の Ctrl+Z / Ctrl+Y は欄が取り、戻すものが無くてもアプリ側へは
  落とさない (`undo` / `redo` は typing-only)。履歴は focus を取るたびに空から始まる。文の変更は必ず
  `TextEditor::replace` を通す (履歴の記録がここにある)。Enter の後も focus が残る欄は、続けて押した Ctrl+Z が欄に
  効く。確定して終わる欄は `TextInputStyle::blur_on_enter`、確定すると次の欄が続けて開く欄は
  `undo_to_app_until_edited` (打つまでの Ctrl+Z はアプリへ) を立てる。
- **他の widget の上に重ねる欄は floating region に入れる** (daw_gui は `view/inline_field.rs`)。後から描く欄だけでは、
  先に描いた widget が同じ press を読み、欄の中のドラッグで下のクリップが動く。
- **文字の x は [`CaretStops`](crates/ui/src/caret_stops.rs) から引く** (文を 1 回だけ shape)。頭からの部分文字列を
  文字数ぶん `measure_text` すると 2 乗の手間になる (500 字の欄の最初のクリックが 52ms → 0.2ms)。
- **再表示時の state stale**: 同一 widget id を invisible 期間後に再 show する場合、 `state.last_focused == true` (前 session の終了状態) が残ると gained_focus が発火せず buffer / 全選択 reset が走らない。 `text_input_at_focused` は `was_widget_visible_last_frame == false` 時に `state.last_focused = false` を強制 reset することで対処済 (歌詞編集の「分配済 1 文字 + 全選択」 を保証)。
- **lyric 描画は cached の外**: piano_roll の lyric は `draw_lyrics` 独立 fn で selection overlay の **後** に描画 (cached 内 `draw_notes` で描くと selection の黄色 fill に隠れるため)。 `font_size = (note_h * 0.75).clamp(7.0, lyric_font_px)` で note 高さスケール、 `lyric_font_px` は MAX cap として解釈。

## 参考リソース

- 設計の正本: [docs/plan.html](docs/plan.html) / 低頻度の罠: [docs/known_traps.md](docs/known_traps.md)
- フィードバック / 過去知見: daw_01 の `~/.claude/projects/F--dev-daw-01/memory/`
  （旧 gui_01 memory `F--dev-gui-01` からの移行は統合作業の follow-up）
- skill: UI デバッグは daw_01 root の `.claude/skills/debug-ui`。実装 / レビュー / 調査は
  root の `implement` / `review` / `research-similar-impl` を使う。daw_gui の view の配置・操作性は
  [daw_gui/CLAUDE.md](../daw_gui/CLAUDE.md)
