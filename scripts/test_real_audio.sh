#!/usr/bin/env bash
# 実物の既定の出力デバイスを開く検査を回す (`make test-real-audio`、および `make test` の最後)。
#
# 使い方: bash scripts/test_real_audio.sh [--if-free]
#
# ほかの検査は音の出ない合成デバイスだけを使い、起動中の DAW と並んで回せる (`daw_gui/src/background_run.rs`)。ここの検査は
# PipeWire の実物のデバイスに繋ぐので、DAW の起動中は回さない。`make test-real-audio` は前提条件の preflight が止め、
# `--if-free` (`make test` の最後) は回さなかったことを **必ず表示する** (skip で緑に見せない)。
# 対象は `#[ignore = "make test-real-audio"]` を持つ daw_gui/tests/launch/ のモジュール (手で列挙しない)。
set -eu

mode="${1:-required}"
case "$mode" in
    required | --if-free) ;;
    *)
        echo "usage: $0 [--if-free]" >&2
        exit 2
        ;;
esac

cd "$(dirname "$0")/.."

filters=()
for file in $(grep -l 'ignore = "make test-real-audio"' daw_gui/tests/launch/*.rs || true); do
    filters+=("$(basename "$file" .rs)::")
done
if [ "${#filters[@]}" -eq 0 ]; then
    echo "ERROR: make test-real-audio の検査が daw_gui/tests/launch/*.rs に見つかりません (この script の導出が古い)" >&2
    exit 1
fi

# preflight の迂回は「子 exe の差し替え」等を承知した印で、使用中の実物のデバイスに繋いでよい印ではないので引き継がない。
if [ "$mode" = --if-free ] && ! env -u DAW01_SKIP_PREFLIGHT bash scripts/preflight_no_running_app.sh test-real-audio >/dev/null 2>&1; then
    echo "test-real-audio: 回していない (DAW が起動中): ${filters[*]} — DAW を閉じてから make test-real-audio"
    exit 0
fi
exec cargo test -p daw_gui --features script --test launch -- --ignored --test-threads=1 "${filters[@]}"
