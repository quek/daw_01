#!/usr/bin/env bash
# プラグインエディタの入れ子 compositor (editor_shell / `--editor-shell nested`) と、daw_gui 本体の Wayland D&D の検査を、私設の sway headless の中で回す
# (`make test-wayland`、および `make test` の最後)。設計は docs/plan_wayland_native.md §15。
#
# 使い方: bash scripts/test_wayland.sh [--if-configured]
#
# - 検査は `#[ignore = "make test-wayland"]` なので、素の `cargo test` / `make test-nolaunch` では回らない
#   (回すのは `-- --ignored` を付けるここだけ)。
# - 前提 (sway / grim / swaymsg / Xwayland / dbus-run-session と、エディタ役の x42 の LV2 `DAW01_TEST_LV2_X42`) は
#   `nix develop` が渡す。既定では 1 つでも欠けていれば **落ちる**。skip で緑にしない。
# - JUCE の 2 段メニューの検査は Surge XT の CLAP (`DAW01_TEST_CLAP_SURGE=<.clap>`) があるときだけ。既定では無ければ落ちる。
# - `--if-configured` (`make test` の最後): 前提がそろっている分だけ回し、回さなかったものと足りない前提を **必ず表示する**。
set -eu

mode="${1:-required}"
case "$mode" in
    required | --if-configured) ;;
    *)
        echo "usage: $0 [--if-configured]" >&2
        exit 2
        ;;
esac

cd "$(dirname "$0")/.."

missing=()
for tool in sway grim swaymsg Xwayland dbus-run-session pgrep dragon-drop wl-copy wl-paste xclip ffmpeg; do
    command -v "$tool" >/dev/null 2>&1 || missing+=("$tool")
done
[ -n "${DAW01_TEST_LV2_X42:-}" ] || missing+=("DAW01_TEST_LV2_X42")

if [ "${#missing[@]}" -gt 0 ]; then
    if [ "$mode" = required ]; then
        echo "ERROR: test-wayland の前提が足りない: ${missing[*]} (nix develop の中で回す)" >&2
        exit 1
    fi
    echo "test-wayland: 回していない (前提が足りない: ${missing[*]}) — 回し方は nix develop の中で make test-wayland"
    exit 0
fi

surge=()
if [ -n "${DAW01_TEST_CLAP_SURGE:-}" ]; then
    surge=(--test editor_shell_surge)
elif [ "$mode" = required ]; then
    echo "ERROR: DAW01_TEST_CLAP_SURGE (Surge XT の .clap) が未設定 (make test-wayland DAW01_TEST_CLAP_SURGE=<.clap>)" >&2
    exit 1
else
    echo "test-wayland: 回していない (env 未設定): editor_shell_surge (DAW01_TEST_CLAP_SURGE) — JUCE の 2 段メニューの位置"
fi

# 仮想ポインタ (es_vptr) と試験用の X client は editor_shell の bin。daw_plugin_host の検査は ES_VPTR で受ける。
cargo build -p editor_shell --bins
export ES_VPTR="$PWD/target/debug/es_vptr"

# 1 つの sway を検査で共有するので、窓の数や focus が混ざらないよう 1 本ずつ回す。
exec scripts/wl_headless.sh bash -c '
    set -e
    cargo test -p editor_shell --test wayland -- --ignored --test-threads=1
    cargo test -p daw_plugin_host --test editor_shell_nested "$@" -- --ignored --test-threads=1
    # daw_gui 本体 (winit の Wayland backend) への外のアプリからの D&D。daw_gui を起動する検査なので、
    # 3 exe を揃えてある (make test-wayland の前提条件 build) のが前提。
    cargo test -p daw_gui --features script --test wayland_dnd -- --ignored --test-threads=1
    cargo test -p daw_gui --features script --test screen_export_camera -- --ignored --test-threads=1
    cargo test -p daw_gui --features script --test screen_export_editor -- --ignored --test-threads=1
    cargo test -p daw_gui --features script --test screen_fx -- --ignored --test-threads=1
    cargo test -p daw_gui --features script --test editor_in_main -- --ignored --test-threads=1
    cargo test -p daw_gui --test wayland_clipboard -- --ignored --test-threads=1
    cargo test -p daw_gui --test wayland_smoke -- --ignored --test-threads=1
' test_wayland "${surge[@]}"
