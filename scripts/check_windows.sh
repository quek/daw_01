#!/usr/bin/env bash
# Linux から Windows 向けの型検査 (`cargo check --target x86_64-pc-windows-msvc`)。
# Linux 側の変更で `#[cfg(windows)]` の経路を壊していないかを、Windows 機に行かずに確かめる。
# `make check-windows` から呼ぶ (引数はそのまま cargo に渡る。例: `-p common`)。先頭が `clippy` なら
# `cargo clippy` で回す (`scripts/check_windows.sh clippy --workspace --all-targets -- -D warnings`)。
#
# **型検査だけ**: リンクも実行もしない。C++ の shim (signalsmith-sys) は MSVC の headers が無いので
# 本当には compile できないが、check は native ライブラリを読まない。build script を最後まで通すために、
# 静的ライブラリをまとめる archiver だけを「空の archive を書く」stub に差し替える
# (compile はホストの g++ が走って捨てられる)。Windows の std は flake.nix の toolchain が持つ。
set -euo pipefail

target=x86_64-pc-windows-msvc
stub_dir=$(mktemp -d)
trap 'rm -rf "$stub_dir"' EXIT

# cc-rs は MSVC 流に `<ar> -out:<path> -nologo <objs...>` で呼ぶ。
cat >"$stub_dir/ar" <<'STUB'
#!/usr/bin/env bash
for a in "$@"; do
  case "$a" in
    -out:*) printf '!<arch>\n' >"${a#-out:}" ;;
  esac
done
STUB
chmod +x "$stub_dir/ar"

subcommand=check
if [ "${1:-}" = clippy ]; then
  subcommand=clippy
  shift
fi
if [ $# -eq 0 ]; then
  set -- -p daw_gui -p daw_audio -p daw_plugin_host
fi
# FFmpeg (rsmpeg) は Windows 用の binding で検査する。Linux の `nix develop` が出す FFMPEG_* (Linux 用) を
# .cargo/config.toml の [env] の既定 (Windows 用) へ戻す (cargo の [env] は既にある環境変数を上書きしない)。
unset FFMPEG_BINDING_PATH FFMPEG_LIBS_DIR FFMPEG_INCLUDE_DIR FFMPEG_LINK_MODE
AR_x86_64_pc_windows_msvc="$stub_dir/ar" cargo "$subcommand" --target "$target" "$@"
