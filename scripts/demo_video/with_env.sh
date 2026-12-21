#!/usr/bin/env bash
# wl_headless の中で headless_env.sh の準備をしてからコマンドを走らせる。
#   with_env.sh <command> [args...]
HERE=$(cd "$(dirname "$0")" && pwd)
source "$HERE/headless_env.sh"
exec "$@"
