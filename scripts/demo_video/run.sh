#!/usr/bin/env bash
# daw_01 のデモ動画を録って合成する。使い方と前提は同じフォルダの README.md。
#
#   scripts/demo_video/run.sh <雪 のプロジェクトフォルダ> [record|rehearse]
#
# record   (既定): 録音用の null sink と VOICEVOX エンジンを用意し、録画・録音してから合成する。
# rehearse       : 無音で同じ操作を流し、要所の画面を $WORK/shot_*.png に撮るだけ (座標合わせ用)。
#
# 元のプロジェクトフォルダは読むだけで、編集は $WORK のコピーにする。
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
SRC=${1:?usage: run.sh <雪 のプロジェクトフォルダ> [record|rehearse]}
MODE=${2:-record}
WORK=${DEMO_WORK:-$REPO/target/demo_video}
SINK=daw_demo_sink

die() { echo "demo_video: $*" >&2; exit 1; }
case "$MODE" in record | rehearse) ;; *) die "mode は record か rehearse" ;; esac
need=(sway grim xkbcli python3 cargo ffmpeg)
[ "$MODE" = record ] && need+=(wf-recorder pw-record pw-cli pw-dump curl)
for t in "${need[@]}"; do command -v "$t" >/dev/null || die "$t が無い (README.md の nix shell の中で回す)"; done
python3 -c 'import PIL' 2>/dev/null || die "python3 に Pillow が無い"
[ -d "$SRC" ] || die "$SRC が無い"

mkdir -p "$WORK"
# --script には script feature が要る (make release の daw_gui には無い)。子プロセスは daw_gui の隣から
# 起こされるので 3 本とも、専用の target に作る (target/release を script 付きで上書きすると、
# 普段の make release が feature の違いで毎回作り直しになる)。
(cd "$REPO" && make --no-print-directory fetch-ffmpeg >/dev/null &&
  cargo build --quiet --release -p daw_gui -p daw_audio -p daw_plugin_host -p vinput \
    --features daw_gui/script --target-dir "$WORK/target")
DAW_GUI=$WORK/target/release/daw_gui
xkbcli compile-keymap --layout us > "$WORK/us.xkb"

# --- プロジェクトの用意 -------------------------------------------------------
rm -rf "$WORK/snow"
cp -r "$SRC" "$WORK/snow"
mapfile -t daws < <(find "$WORK/snow" -maxdepth 1 -name '*.daw')
[ "${#daws[@]}" = 1 ] || die "$SRC に .daw がちょうど 1 つ要る"
SNOW_DAW=${daws[0]}
STRESS=$WORK/stress
STRESS_DAW=$STRESS/大量トラック.daw
if [ ! -f "$STRESS_DAW" ]; then
  mkdir -p "$STRESS"
  "$HERE/stress_wavs.sh" "$STRESS"
  python3 -I "$HERE/prepare.py" stress-song "$STRESS"
  js() { python3 -I -c 'import json,sys; print(json.dumps(sys.argv[1]))' "$1"; }
  { cat "$STRESS/stress_song.js"
    echo "var OUT = $(js "$STRESS_DAW");"
    cat "$HERE/make_stress.js"; } > "$WORK/make_stress.js"
  timeout 300 "$REPO/scripts/wl_headless.sh" "$HERE/with_env.sh" "$DAW_GUI" --script "$WORK/make_stress.js" --gui --mute > "$WORK/make_stress.log" 2>&1
  [ -f "$STRESS_DAW" ] || die "大量トラックの曲を保存できなかった ($WORK/make_stress.log)"
  python3 -I "$HERE/prepare.py" stress-view "$STRESS_DAW" "$SNOW_DAW"
fi
python3 -I "$HERE/prepare.py" snow "$SNOW_DAW"
{ echo "var SNOW_DAW = $(python3 -I -c 'import json,sys; print(json.dumps(sys.argv[1]))' "$SNOW_DAW");"
  echo "var STRESS_DAW = $(python3 -I -c 'import json,sys; print(json.dumps(sys.argv[1]))' "$STRESS_DAW");"
  [ "$MODE" = rehearse ] && echo "var MUTE = true;"
  cat "$HERE/demo.js"; } > "$WORK/demo.js"

# --- 録音の出力先と VOICEVOX エンジン (record のみ。自分で起こしたものだけ片付ける) --------
sink_id=""
engine_pid=""
cleanup() {
  [ -n "$engine_pid" ] && kill "$engine_pid" 2>/dev/null || true
  [ -n "$sink_id" ] && pw-cli destroy "$sink_id" >/dev/null 2>&1 || true
}
trap cleanup EXIT
if [ "$MODE" = record ]; then
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$SINK node.description=\"daw_01 demo capture\" media.class=Audio/Sink object.linger=true audio.position=[FL FR] audio.rate=48000 }" >/dev/null
  sink_id=$(pw-dump | python3 -I -c 'import json,sys; print(*[o["id"] for o in json.load(sys.stdin) if o.get("info",{}).get("props",{}).get("node.name")==sys.argv[1]])' "$SINK")
  [ -n "$sink_id" ] || die "null sink を作れなかった"
  if ! curl -sf 127.0.0.1:50021/version >/dev/null; then
    engine=${VOICEVOX_ENGINE:-$(command -v voicevox-engine || true)}
    [ -n "$engine" ] || die "VOICEVOX エンジンが動いておらず、VOICEVOX_ENGINE も voicevox-engine も無い"
    "$engine" --host 127.0.0.1 --port 50021 > "$WORK/engine.log" 2>&1 &
    engine_pid=$!
    for _ in $(seq 120); do curl -sf 127.0.0.1:50021/version >/dev/null && break; sleep 0.5; done
    curl -sf 127.0.0.1:50021/version >/dev/null || die "VOICEVOX エンジンが起きない ($WORK/engine.log)"
  fi
fi

# --- 録画 (私設の sway headless の中) ------------------------------------------
rec=0; [ "$MODE" = record ] && rec=1
"$REPO/scripts/wl_headless.sh" "$HERE/inner.sh" "$WORK" "$rec" "$DAW_GUI" "$HERE" "$WORK/target/release/vinput"
[ "$MODE" = record ] || { echo "rehearse 完了: $WORK/shot_*.png"; exit 0; }

python3 -I "$HERE/compose.py" "$WORK"
echo "完成: $WORK/daw_01_demo.mp4"
