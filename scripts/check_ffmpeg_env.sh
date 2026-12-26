#!/usr/bin/env bash
# FFmpeg の環境変数が揃っているかを確かめる (`make ffmpeg-env`。build / release / check の前提条件)。
#
# 動画に使う FFmpeg は flake.nix の開発環境 (nixpkgs の ffmpeg_7-headless) が `FFMPEG_LIBS_DIR` /
# `FFMPEG_BINDING_PATH` / `FFMPEG_LINK_MODE` で渡す。開発環境の外で打つと rusty_ffmpeg の build script が
# 分かりにくい形で落ちるので、ここで先に止める。
set -euo pipefail

die() { echo "ffmpeg-env: ERROR: $*" >&2; exit 1; }

[ -n "${FFMPEG_LIBS_DIR:-}" ] && [ -e "${FFMPEG_LIBS_DIR}/libavcodec.so" ] \
    || die "FFmpeg は flake.nix の開発環境が渡します (FFMPEG_LIBS_DIR=${FFMPEG_LIBS_DIR:-未設定})。
       'direnv exec . make ...' で打つか、repo の直下で 'nix develop' してから make を打ってください。"
[ -n "${FFMPEG_BINDING_PATH:-}" ] && [ -f "$FFMPEG_BINDING_PATH" ] \
    || die "FFMPEG_BINDING_PATH が binding を指していない: ${FFMPEG_BINDING_PATH:-未設定}"
echo "ffmpeg-env: $FFMPEG_LIBS_DIR"
