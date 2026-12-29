#!/usr/bin/env bash
# 私設の sway headless (pixman) の中でコマンドを 1 つ走らせる (docs/plan_wayland_native.md §15 の「隔離」)。
#
#   scripts/wl_headless.sh <command> [args...]
#
# - XDG_RUNTIME_DIR と XDG_{DATA,CONFIG,CACHE}_HOME は私設 (sway と被験のプロセスの両方。IPC の socket と
#   single-instance の lock、アプリのデータをユーザーの daw_gui から隔離する)。音は PIPEWIRE_RUNTIME_DIR で元の PipeWire へ向ける。
# - WAYLAND_DISPLAY は私設 socket の絶対パス。DISPLAY は外す (ユーザーの :0 に窓を出さない)。
# - DAW01_WL_RENDERER=gles2 で実 GPU の sway にする (GPU の絵の受け渡しの検査。DAW01_TEST_LAVAPIPE_ICD は空にする)。
# - コマンドには SWAYSOCK と WL_HEADLESS_DIR (私設の runtime dir。撮影の置き場などに使ってよい) を渡す。
# - 前提 (sway) が欠けていれば落とす。skip で緑にしない。
set -euo pipefail

if [ $# -eq 0 ]; then
  echo "usage: $0 <command> [args...]" >&2
  exit 2
fi
for tool in sway dbus-run-session; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "wl_headless: $tool が無い (nix develop の中で回す)" >&2
    exit 1
  fi
done

orig_runtime="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
dir="$(mktemp -d "${TMPDIR:-/tmp}/wl_headless.XXXXXX")"
chmod 700 "$dir"
sway_pid=""
cleanup() {
  if [ -n "$sway_pid" ]; then
    kill "$sway_pid" 2>/dev/null || true
    wait "$sway_pid" 2>/dev/null || true
  fi
  # `doc` は document portal の FUSE で、中は検査が渡した本物のファイル。検査の D-Bus が終わると portal が自分で外すので少し待ち、
  # 外れなければこちらで外す。それでも残ったら中へ入らない (--one-file-system)。片付けの失敗は知らせるだけで、検査の終了コードは変えない。
  for _ in $(seq 20); do
    grep -qF " $dir/doc " /proc/self/mounts || break
    sleep 0.1
  done
  if grep -qF " $dir/doc " /proc/self/mounts; then
    fusermount3 -uz "$dir/doc" || true
  fi
  rm -rf --one-file-system "$dir" || echo "wl_headless: 片付けられずに残った: $dir" >&2
}
trap cleanup EXIT

cat >"$dir/sway.conf" <<'EOF'
output HEADLESS-1 resolution 1280x720 position 0 0
default_border none
default_floating_border none
focus_follows_mouse no
EOF

# 外から受け継ぐと隔離が壊れる env を落とす。
unset DISPLAY DAW01_PARENT_WAYLAND_DISPLAY XDG_ACTIVATION_TOKEN DESKTOP_STARTUP_ID WAYLAND_SOCKET SWAYSOCK

export XDG_RUNTIME_DIR="$dir"
# アプリのデータ (window_state.json / recovery / 設定 / plugin DB) も私設に隔離する。daw_gui を起こす検証が
# ユーザーの autosave や窓の位置を上書きしない (2026-12-13 に実際に上書きした)。
export XDG_DATA_HOME="$dir/data" XDG_CONFIG_HOME="$dir/config" XDG_CACHE_HOME="$dir/cache"
# 一時フォルダも: 途中で kill した daw_gui は、起動ごとの一時フォルダ (`IsolatedAppDirs`) を自分で消せない。
export TMPDIR="$dir/tmp"
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$TMPDIR"
export PIPEWIRE_RUNTIME_DIR="${PIPEWIRE_RUNTIME_DIR:-$orig_runtime}"
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER="${DAW01_WL_RENDERER:-pixman}"
if [ -n "${DAW01_TEST_LAVAPIPE_ICD:-}" ]; then
  export VK_DRIVER_FILES="$DAW01_TEST_LAVAPIPE_ICD"
fi

sway -c "$dir/sway.conf" >"$dir/sway.log" 2>&1 &
sway_pid=$!

# sway の socket (wayland-N と sway-ipc.*) が出るまで最大 5 秒待つ。
for _ in $(seq 50); do
  wl="$(find "$dir" -maxdepth 1 -name 'wayland-[0-9]*' ! -name '*.lock' -print -quit)"
  ipc="$(find "$dir" -maxdepth 1 -name 'sway-ipc.*' -print -quit)"
  if [ -n "$wl" ] && [ -n "$ipc" ]; then
    break
  fi
  if ! kill -0 "$sway_pid" 2>/dev/null; then
    echo "wl_headless: sway が起動しなかった:" >&2
    cat "$dir/sway.log" >&2
    exit 1
  fi
  sleep 0.1
done
if [ -z "${wl:-}" ] || [ -z "${ipc:-}" ]; then
  echo "wl_headless: sway の socket が出ない" >&2
  cat "$dir/sway.log" >&2
  exit 1
fi

export WAYLAND_DISPLAY="$wl" SWAYSOCK="$ipc" WL_HEADLESS_DIR="$dir"
set +e
dbus-run-session -- "$@"
status=$?
set -e
exit "$status"
