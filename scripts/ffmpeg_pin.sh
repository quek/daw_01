# shellcheck shell=bash
#
# vendored FFmpeg の pin (取得元の SSoT)。`scripts/fetch_ffmpeg.sh` (取得) と
# `scripts/prepare_ffmpeg_mirror.sh` (ミラーの成果物づくり) が source する。
# 値を変えたら docs/ffmpeg_mirror.md のミラー release も揃える。
#
# BtbN/FFmpeg-Builds の autobuild release。lgpl variant なので configure に
# --enable-version3 が付き、GPL 専用ライブラリはすべて無効 = LGPL v3。
FFMPEG_ASSET="ffmpeg-n7.1.5-16-g9a4bb2c579-win64-lgpl-shared-7.1.zip"
FFMPEG_RELEASE_TAG="autobuild-2026-08-16-13-00"
FFMPEG_SHA256_PIN="a950596cea0bf9766f169dae6f1e6eb623aa1ccfd2822cd20cd2874b120d4086"
FFMPEG_SIZE_BYTES="62696009"
FFMPEG_BTBN_URL="https://github.com/BtbN/FFmpeg-Builds/releases/download/$FFMPEG_RELEASE_TAG/$FFMPEG_ASSET"
# ミラー release の tag (docs/ffmpeg_mirror.md と揃える)。
FFMPEG_MIRROR_TAG="vendor-ffmpeg-n7.1.5-16-g9a4bb2c579"
