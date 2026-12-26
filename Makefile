.PHONY: help build run test test-nolaunch test-rt test-real-vst3 test-real-audio test-wayland preflight-no-app preflight-same-build gates clippy license-check audit arch-lint clean clean-keep-release target-size-notice release run-release fmt check ffmpeg-env

# 検査スクリプト用の Python (stdlib のみ)。明示したいときは `make license-check PYTHON=/usr/bin/python3.12`。
PYTHON ?= $(shell command -v python3 2>/dev/null)

# script を起動する bash (NixOS には /usr/bin/bash が無いので PATH から探す)。
BASH := $(shell command -v bash)

.DEFAULT_GOAL := release

# 実行に必要な 3 つの exe (= runtime product)。ui/crates/examples/* (daw-ui-example-*) は
# 実行に不要なので build / run / release / run-release では作らない (FIXME #65)。examples も
# コンパイル検証したい clippy / check は --workspace のまま残す。
RUN_PKGS := -p daw_gui -p daw_audio -p daw_plugin_host

# `cargo test` は #[test] が 0 個の [[bin]] target でもビルド + リンクを必ず行う。
# ui/crates/examples/* は winit/wgpu 一式に依存する手動デモで、#[test] を持つのは
# sample_edit_ops のみ (他は自動テスト 0、check/clippy の --workspace が引き続き
# コンパイル検証を担う)。実際にテストを持つ package だけを明示列挙する。
# common / daw-ui-platform / daw-ui-renderer は RUN_PKGS には無いが実テストを持つので必須
# (欠かすとカバレッジが静かに落ちる)。ara-sys は #[test] 0 個なので対象外。
# 新規 member 追加/初めて #[test] を足すときはこの列挙も更新すること。
TEST_PKG_NAMES := common daw_gui daw_audio daw_plugin_host editor_shell editor_wire \
                  daw-ui-platform daw-ui-renderer daw-ui-core \
                  daw-ui-example-sample-edit-ops
TEST_PKGS := $(patsubst %,-p %,$(TEST_PKG_NAMES))
TEST_PKGS_NO_GUI := $(patsubst %,-p %,$(filter-out daw_gui,$(TEST_PKG_NAMES)))

# ---- daw_gui を起動しない test target (test-nolaunch 用) ----
# **手書きの列挙にしない。** 判定基準は 1 つだけ:
#   grep -l CARGO_BIN_EXE_daw_gui daw_gui/tests/*.rs
# これに当たる target は daw_gui 本体を `--script` で subprocess 起動し、daw_audio /
# daw_plugin_host まで spawn する。名前は基準ではない
# (pdc_real_vst3 / sidechain_real_vst3 は smoke が付かないのに起動し、arr_widget /
# pr_widget / font_picker は起動しない)。ここは grep -L (= 当たらない側) で反転して取る。
# **手で列挙しないこと。** 列挙にするとテストが増減した瞬間に静かにズレる。
DAW_GUI_SAFE_TESTS := $(patsubst %,--test %,$(basename $(notdir \
    $(shell grep -L CARGO_BIN_EXE_daw_gui daw_gui/tests/*.rs 2>/dev/null))))
# **ディレクトリ形式の test target** (`tests/<name>/main.rs` = 複数モジュールを 1 バイナリに
# 統合したもの、現状 app_state) は上の glob に映らない。しかも target 名はファイル名では
# なく **ディレクトリ名** なので、単に glob を足すだけでは `main` という存在しない target を
# 渡してしまう。ここを落とすと `make test-nolaunch` が該当バイナリを**黙って丸ごと素通り**
# する (2026-08-27 に発覚: app_state の 94 件が一度も回っていなかった。`make test` は
# `--test` 列を渡さないので影響を受けず、差分に気付けなかった)。
# 判定基準は同じく CARGO_BIN_EXE_daw_gui だが、対象は main.rs 単体ではなく
# **ディレクトリ配下すべて** (サブモジュール側が起動しうる)。
DAW_GUI_SAFE_TESTS += $(shell for d in daw_gui/tests/*/; do \
    [ -f "$$d/main.rs" ] || continue; \
    grep -rq CARGO_BIN_EXE_daw_gui "$$d" || echo "--test $$(basename $$d)"; \
  done 2>/dev/null)

help:
	@echo "daw_01 makefile targets (cargo ラッパー):"
	@echo ""
	@echo "  make build         実行 3 exe (daw_gui/daw_audio/daw_plugin_host) をビルド (debug)"
	@echo "  make run           daw_gui をビルド × 起動 (debug)"
	@echo "  make release       実行 3 exe (daw_gui/daw_audio/daw_plugin_host) を release ビルド"
	@echo "  make run-release   daw_gui をビルド × 起動 (release)"
	@echo "  make test          テストを持つ package のみ実行 (daw_gui を起動する)"
	@echo "  make test-nolaunch そのうち daw_gui を起動しない target だけ"
	@echo "  make test-rt       RT (audio thread) の無確保検査 (test / test-nolaunch から呼ばれる)"
	@echo "  make test-real-vst3 DAW01_TEST_VST3_<名前>=<.vst3 のパス> ..."
	@echo "                     実物の VST3 を読む検査 (env が欠けていれば落ちる。test の最後でも回る)"
	@echo "  make test-wayland [DAW01_TEST_CLAP_SURGE=<.clap>]"
	@echo "                     入れ子のエディタ (editor_shell) を私設の sway headless で検査 (test の最後でも回る)"
	@echo "  make clippy        clippy をエラー扱いで走らせる"
	@echo "  make gates         常設ゲート (license-check + lockfile-guard + audit スタンプ)"
	@echo "                     clippy / test / test-nolaunch の前提条件。単体でも打てる"
	@echo "  make arch-lint     アーキテクチャ不変条件の機械検査 (baseline 比の行単位 ratchet)"
	@echo "  make license-check ライセンス表示の検査 (REUSE 準拠 / 依存の GPLv3 互換性)"
	@echo "  make audit         依存の脆弱性 / 供給網攻撃の検査 (network 要、cargo-deny 必須)"
	@echo "  make check         cargo check (ビルド不要、型検査のみ)"
	@echo "  make fmt           cargo fmt"
	@echo "  make ffmpeg-env    FFmpeg の環境変数 (nix の開発環境が渡す) が揃っているかを見る"
	@echo "  make clean         target/ を削除"
	@echo "  make clean-keep-release  release の実行に要る 3 exe だけを残して target/ を空にする (大きくなりすぎると make が知らせる)"
	@echo "  make test-real-audio 実物の出力デバイスを開く検査 (DAW を閉じて回す。test の最後でも、閉じていれば回る)"

# FFmpeg の環境変数 (flake.nix の開発環境が渡す) が揃っているかを見る。
ffmpeg-env:
	@$(BASH) "$(CURDIR)/scripts/check_ffmpeg_env.sh"

build: target-size-notice ffmpeg-env
	cargo build $(RUN_PKGS)

# `cargo run -p daw_gui` は daw_gui だけを選んだビルドで、`build` とは依存の feature が一部違う (editor_shell の smithay が
# 足す分)。cargo は実行ファイルを feature の hash ごとに別に残すので、行き来しても作り直しにはならない
# (docs/plan_wayland_native.md §13.1)。
run: preflight-no-app build
	cargo run -p daw_gui

release: target-size-notice ffmpeg-env
	cargo build --release $(RUN_PKGS)

run-release: preflight-no-app release
	cargo run -p daw_gui --release

# 実行系 target の前提条件。daw_gui が起動していたら明示エラーで止める
# (詳細と迂回方法は scripts/preflight_no_running_app.sh の冒頭コメント)。
preflight-no-app:
	@$(BASH) "$(CURDIR)/scripts/preflight_no_running_app.sh" "$(MAKECMDGOALS)"

# テスト用: DAW が起動していても、この repo の target/debug の exe でなければ通す (テストは背景で走るので並んでよい —
# `daw_gui/src/background_run.rs`。debug の exe だけは build が子 exe を差し替え、起こし直しで版が食い違う)。
preflight-same-build:
	@$(BASH) "$(CURDIR)/scripts/preflight_no_running_app.sh" --same-build "$(MAKECMDGOALS)"

# テストを、使用中の DAW より後回しにして走らせる (音のスレッドを RT に入れないのは .cargo/config.toml の [env])。
BACKGROUND := nice -n 10

# daw_gui/script を有効化して --script 系 smoke テスト (required-features 宣言済み) も
# 含めて全件回す。TEST_PKGS 以外 (#[test] 0 個の examples + ara-sys) はスキップする。
# build 依存は必須: script smoke は実物の daw_gui を spawn し、それが daw_audio /
# daw_plugin_host を子プロセス起動する。`cargo test` はこれら runtime バイナリの
# 生成を保証しない (テストハーネス版のみ) ので、クリーンな target では build なしだと
# 「daw_audio が見つかりません」で落ちる (2026-07-03 の cargo clean 後に発覚)。
# preflight は **prerequisite に置く**。recipe の 1 行目に置くと build / test-rt が先に
# 走ってしまい、40 秒ビルドしてから止まる (2026-08-22 に実測)。
test: preflight-same-build gates build test-rt
	$(BACKGROUND) cargo test $(TEST_PKGS) --features daw_gui/script
	@$(BACKGROUND) $(BASH) "$(CURDIR)/scripts/test_real_vst3.sh" --if-configured
	@$(BACKGROUND) $(BASH) "$(CURDIR)/scripts/test_wayland.sh" --if-configured
	@$(BASH) "$(CURDIR)/scripts/test_real_audio.sh" --if-free

# 実物の既定の出力デバイスを開く検査 (`#[ignore]`)。ほかの検査と違って起動中の DAW と並べない。
test-real-audio: preflight-no-app build
	@$(BASH) "$(CURDIR)/scripts/test_real_audio.sh"

# 実物の VST3 (商用プラグイン) を読む検査。`#[ignore]` なので素の `cargo test` では回らない。
# 対象と env の対応・`-- --ignored` の付け方は scripts/test_real_vst3.sh が SSoT
# (env が欠けていれば落ちる。`make test` の最後は「渡された env の分だけ回し、残りを表示」)。
# env はシェルの環境変数でも make の引数でも渡せる (`make test-real-vst3 DAW01_TEST_VST3_MCENTER=<path> ...`)。
test-real-vst3: preflight-same-build build
	@$(BACKGROUND) $(BASH) "$(CURDIR)/scripts/test_real_vst3.sh"

# プラグインエディタの入れ子 compositor (editor_shell / `--editor-shell nested`) の検査。私設の sway headless の中で回す
# (ユーザーの session と daw_gui には触らない)。`#[ignore]` なので素の `cargo test` では回らない。前提と env の扱いは
# scripts/test_wayland.sh が SSoT (欠けていれば落ちる。`make test` の最後は「そろっている分だけ回し、残りを表示」)。
# Surge XT の 2 段メニューの検査は `make test-wayland DAW01_TEST_CLAP_SURGE=<Surge XT.clap>`。
test-wayland: preflight-same-build gates build
	@$(BACKGROUND) $(BASH) "$(CURDIR)/scripts/test_wayland.sh"

# 起動を伴わない検証だけを回す。`make test` が前提条件で止まる状況 (この repo の debug の DAW が
# 起動中) でも安全に通せる。対象 target は上の DAW_GUI_SAFE_TESTS が基準から導く。
test-nolaunch: gates test-rt
	$(BACKGROUND) cargo test $(TEST_PKGS_NO_GUI)
	$(BACKGROUND) cargo test -p daw_gui --features daw_gui/script --lib --bins $(DAW_GUI_SAFE_TESTS)

# RT (audio thread) の無確保検査。 `rt-assert` は非 default feature なので、
# 上の `test` の feature 集合ではテストが **コンパイルすらされない**。
# feature を `test` 側に足すのでは不十分: script smoke が spawn する
# daw_audio は `make build` 産 (feature 無し) なので、別 target で
# daw_audio 単体を feature 付きで回す。
#
# 有効化されるもの:
# - `assert_no_alloc` の #[global_allocator] フック (Rust 側の確保を検出)
# - `signalsmith-sys/alloc-count` (vendored C++ エンジンの確保を検出。
#   Rust の allocator フックは C++ の確保を **一切見られない**)
test-rt:
	$(BACKGROUND) cargo test -p daw_audio --features rt-assert

# `--all-targets` = lib / bin に加えて **test / bench / example** も lint する。
# これが無いと `#[cfg(test)]` がコンパイルされず、テストコードの lint が
# ゲートを素通りする (2026-08-22 に発覚。実際 11 件が溜まっていた)。
# ビルドはするが**実行はしない**ので、daw_gui を起動する test target を持つ
# crate でもアプリは立ち上がらない。
clippy: gates
	cargo clippy --workspace --all-targets -- -D warnings

# ライセンス表示の機械検査 (r.md #60)。clippy / arch-lint と同格の常設ゲート。
#   1. SPDX 式の評価器の自己検査 — ここが壊れると 3 が静かに false green になる
#   2. REUSE Specification 3.3 適合 (REUSE.toml の一括宣言が全ファイルを覆っているか、
#      一括宣言が先頭にあるか、第三者コードが個別宣言で覆われているか)
#   3. 依存クレートが deny.toml の allow で満たせるか + THIRD-PARTY-NOTICES.md の鮮度
# 1-3 は Python stdlib だけで動くので **どの環境でも必ず走る** (検査を skip して
# 「緑に見えるが表示が壊れている」状態を作らない)。公式ツール (reuse / cargo-deny) は
# 入っていれば追加で走らせる = より厳しい検査に上書きされることはあっても緩まない。
license-check:
	@[ -n "$(PYTHON)" ] || { echo "ERROR: python が見つかりません。make license-check PYTHON=/path/to/python3" >&2; exit 1; }
	"$(PYTHON)" scripts/dep_licenses.py --self-test
	"$(PYTHON)" scripts/reuse_lint.py
	"$(PYTHON)" scripts/dep_licenses.py --check
	@if command -v reuse >/dev/null 2>&1; then \
		echo "--- reuse lint ---"; reuse lint; \
	else \
		echo "note: reuse 未インストール (pipx install reuse) — 自前検査のみで続行"; \
	fi
	@if command -v cargo-deny >/dev/null 2>&1; then \
		echo "--- cargo deny check licenses ---"; cargo deny --all-features check licenses; \
	else \
		echo "note: cargo-deny 未インストール (cargo install --locked cargo-deny) — 自前検査のみで続行"; \
	fi

# 依存の脆弱性 / 供給網攻撃の検査 (r.md #60 追補)。**license-check とは分ける**
# (advisory DB の取得にネットワークが要る / 回す頻度が違う)。
#
# 2026-08-20、crates.io の arrayref 0.3.10 が汚染された (RUSTSEC-2026-0260)。typosquat の
# proc-macro1 への依存が足され、その build script が **コンパイル中にリモートのバイナリを
# 取得して実行**する。このリポジトリが無事だったのは Cargo.lock を commit していて迂闊な
# `cargo update` を走らせなかったからで、検査は存在しなかった。それを埋める。
#
# **cargo-deny が無ければ明示エラーで落とす。「未インストールにつき skip」の緑は作らない。**
# ライセンス検査は Python の自前実装が同じ不変条件を見ているので skip しても穴が開かないが、
# advisories には自前の代替が無い。semver range の判定を自前で書くと、間違えたときに
# 「緑に見えて素通し」= false green になる — 守ろうとしているものそのものを壊す。
# 範囲判定を要さない厳密な検査 (lock が追跡下か / manifest と同期しているか / 既知の汚染
# リリースが入っていないか) だけ scripts/lockfile_guard.py が **ネットワーク無しで必ず** 走る。
audit:
	@[ -n "$(PYTHON)" ] || { echo "ERROR: python が見つかりません。make audit PYTHON=/path/to/python3" >&2; exit 1; }
	"$(PYTHON)" scripts/lockfile_guard.py --self-test
	"$(PYTHON)" scripts/lockfile_guard.py
	@command -v cargo-deny >/dev/null 2>&1 || { 		echo "ERROR: cargo-deny が入っていません。advisories の検査は skip しません。" >&2; 		echo "       インストール: cargo install --locked cargo-deny" >&2; 		exit 1; 	}
	cargo deny --all-features check advisories sources
	@$(PYTHON) -c "import hashlib,pathlib,sys; p=pathlib.Path('$(AUDIT_STAMP)'); p.parent.mkdir(parents=True,exist_ok=True); p.write_text(hashlib.sha256(pathlib.Path('Cargo.lock').read_bytes()).hexdigest())"
	@echo "audit: OK (Cargo.lock の監査済みスタンプを更新しました)"

# ---- 常設ゲート (人が意識せず必ず通る場所) ----
# `license-check` と `audit` は「clippy / arch-lint と同格の常設ゲート」を自称しながら、
# **どの target・skill からも呼ばれていなかった** (2026-08-29 に実測)。人が手で打つ検査は
# 打たれない。だから clippy / test / test-nolaunch の前提条件に置く。
#
# **audit は前提条件にしない** — advisory DB の取得にネットワークが要るので、オフラインの
# 環境で clippy が通らなくなる。守りたいのは「`cargo update` を打ったのに audit を通して
# いない」状態なので、それだけをネットワーク無しで検出する:
#   Cargo.lock が HEAD と違う (= 依存を動かした) のに、audit が書いたスタンプの内容ハッシュと
#   一致しない → 落とす。
# fresh clone では lock == HEAD なので何も要求しない (= オフラインでも通る)。
# スタンプは git dir 配下に置く (追跡外・checkout ごと・`make clean` で消えない)。
AUDIT_STAMP := $(shell git rev-parse --git-path daw01_audit_ok 2>/dev/null)

#
# **順序が意味を持つ**: lock の検査を license-check より先に置くこと。license-check は
# 内部で cargo (cargo metadata / cargo-deny) を起動し、**cargo が Cargo.lock を正規化して
# 書き戻す**。後ろに置くと「lock を汚してから gates を打つ」テストが自分で証拠を消して
# 緑になる (2026-08-29 に実際に踏んだ。canary が発火せず、原因は検査ではなく順序だった)。
gates: target-size-notice
	@[ -n "$(PYTHON)" ] || { echo "ERROR: python が見つかりません。make gates PYTHON=/path/to/python3" >&2; exit 1; }
	@"$(PYTHON)" scripts/lockfile_guard.py
	@if ! git diff --quiet HEAD -- Cargo.lock 2>/dev/null; then \
	  want=$$("$(PYTHON)" -c "import hashlib,pathlib;print(hashlib.sha256(pathlib.Path('Cargo.lock').read_bytes()).hexdigest())"); \
	  have=$$(cat "$(AUDIT_STAMP)" 2>/dev/null || echo none); \
	  if [ "$$want" != "$$have" ]; then \
	    echo "ERROR: Cargo.lock を変更したのに make audit を通していません。" >&2; \
	    echo "       依存を動かしたら advisory を確認すること: make audit" >&2; \
	    exit 1; \
	  fi; \
	fi
	@$(MAKE) --no-print-directory license-check
	@echo "gates: OK (lockfile-guard / audit-stamp / license-check)"

# アーキテクチャ不変条件の機械検査 (CLAUDE.md「アーキテクチャ不変条件」/
# docs/plan_arch_refactor.md §11)。**exit 0 = 「違反ゼロ、または
# scripts/arch_lint_baseline.txt に記録済みのものだけ」** — baseline に無い違反が
# 1 件でもあれば exit 1 (行単位 ratchet)。ARCH_LINT_STRICT=1 は baseline 済みの負債も落とす。
# サイズ budget (FILE-BUDGET / FN-BUDGET / FN-NESTING) と行分類 (コメント内の言及を
# 違反に数えない判定) は scripts/loc_budget.py が持つので **python が要る**。
# **python が無い / 壊れていると arch-lint は全面停止する** —
# サイズ budget だけでなく RT-INFINITE / POSITIONAL-KEY / LEGACY-PROTOCOL / UNTAGGED /
# BLOB-IN-PROTOCOL / COMMON-DEPS / UI-DOMAIN も止まる。cargo-deny (上の audit) と同じ
# 「skip の緑を作らない」原則で、これは意図した挙動。
# 検出と self-test は script 側が持つ (直接 bash で叩く経路 = /arch-review skill でも同じ
# 保証が要るため)。ここは Makefile 冒頭で解決済みの PYTHON を渡すだけ。
arch-lint:
	PYTHON="$(PYTHON)" $(BASH) scripts/arch_lint.sh

check: ffmpeg-env
	cargo check --workspace

fmt:
	cargo fmt --all

clean:
	cargo clean

# release の実行に要るもの (3 exe。ライブラリは target/ の外) だけを残して target/ を空にする。release の中間成果物も
# 消えるので、次は release も debug も最初からのビルドになる。起動中の DAW が target/debug の exe なら止まる。
# CACHEDIR.TAG は「バックアップしなくてよい」の印で、cargo は target/ を新しく作るときにしか書かない。
clean-keep-release: preflight-same-build
	[ ! -d "$(CURDIR)/target/release" ] || find "$(CURDIR)/target/release" -mindepth 1 -maxdepth 1 \
	  $(foreach p,$(filter-out -p,$(RUN_PKGS)),! -name $(p)) -exec rm -rf {} +
	[ ! -d "$(CURDIR)/target" ] || find "$(CURDIR)/target" -mindepth 1 -maxdepth 1 \
	  ! -name release ! -name CACHEDIR.TAG -exec rm -rf {} +

# cargo は古い成果物を自分では消さない。大きくなりすぎたら知らせる (止めない)。
target-size-notice:
	@$(BASH) "$(CURDIR)/scripts/target_size_notice.sh"
