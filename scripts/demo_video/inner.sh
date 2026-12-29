#!/usr/bin/env bash
# 録画の本体。run.sh が scripts/wl_headless.sh の中で走らせる (私設の sway headless)。
#   inner.sh <WORK> <REC 1|0> <daw_gui> <このフォルダ> <vinput>
# REC=1 は録画・録音、REC=0 はリハーサル (無音、要所で撮るだけ)。
# 座標は 1920x1080・雪 (20261220 雪) の画面割りに合わせてある。曲や UI が変わったら rehearse で撮り直して合わせる。
set -u
S=$1
REC=$2
DAW_GUI=$3
HERE=$4
VINPUT=$5

source "$HERE/headless_env.sh"

# vinput を 1 本起こし、fd 3 に行を書くと操作になる。vw は送った行を vinput が実行し終えるまで待つ
exec 3> >("$VINPUT" "$S/us.xkb" > "$S/vin.log" 2>&1)
v() { for l in "$@"; do echo "$l" >&3; done; }
sleep 0.6
vw() { local id="sync$RANDOM$RANDOM"; v "$@" "sleep 0 $id"; until grep -q "ok sleep 0 $id" "$S/vin.log"; do sleep 0.02; done; }

# 場面ごとのホイールの回数 (rehearse で撮って合わせる)
SESS_ROW=${SESS_ROW:-8}     # セッションビューで行を高くする Alt+ホイール
STRESS_ROW=${STRESS_ROW:-20} # 波形を拡大する前に行を高くする Alt+ホイール
ZOOM_Y=${ZOOM_Y:-250}       # 拡大の中心にするトラックの y
ZOOM_N=${ZOOM_N:-175}       # サンプル単位まで寄る Ctrl+ホイール

M=$S/demo.marks
now() { date +%s%3N; }
cap() { echo "CAP $(now) $*" >> "$M"; }
capoff() { echo "CAPOFF $(now)" >> "$M"; }
mark() { echo "$1 $(now)" >> "$M"; }
shot() { grim "$S/shot_$1.png"; }
drag() { # x y dx dy steps
  local x=$1 y=$2 dx=$3 dy=$4 n=$5
  vw "abs $x $y" "sleep 250" "down 272" "sleep 120"
  for i in $(seq "$n"); do vw "abs $((x + dx * i / n)) $((y + dy * i / n))" "sleep 35"; done
  vw "sleep 150" "up 272"
}
: > "$M"
if [ "$REC" = 1 ]; then
  pw-record --target daw_demo_sink -P '{ stream.capture.sink=true }' --rate 48000 --channels 2 "$S/rec.wav" &
  rec=$!; mark AREC
  wf-recorder -o HEADLESS-1 -r 30 -f "$S/rec.mp4" > "$S/wf-recorder.log" 2>&1 &
  wfr=$!; mark VREC
  "$DAW_GUI" --script "$S/demo.js" --gui > "$S/demo.log" 2>&1 &
else
  "$DAW_GUI" --script "$S/demo.js" --gui --mute --realtime > "$S/demo.log" 2>&1 &
fi
pid=$!
# daw_gui が先に終わったら (script feature 無しのビルド等) 待ち続けずに止める
wait_step() {
  until grep -q "STEP $1" "$S/demo.log"; do
    if ! kill -0 $pid 2>/dev/null; then
      echo "inner: daw_gui が終了した ($S/demo.log)" >&2
      [ -n "${rec:-}" ] && kill $rec $wfr
      exit 1
    fi
    sleep 0.05
  done
}
wait_step ready
mark START
sleep 1.2
# --- 1. 映像プレビューと再生
cap "F12|映像プレビュー — 動画・画像・字幕・立ち絵を DAW の中で合成"
sleep 0.8; vw "key f12"; sleep 0.8; vw "abs 150 900" "click 272"; sleep 1.4
cap "Space|再生 — 立ち絵の口は歌詞の母音に合わせて動く (口パク)"
vw "key space"; mark PLAY1
sleep 7.4; shot play1
vw "key space"; sleep 0.6
# --- 2. ピアノロールと歌詞
cap "クリック|鳴っているセルを選ぶと、ピアノロールに歌詞つきのノート"
vw "key f12"; sleep 0.5
vw "abs 770 232" "sleep 200" "click 272" "sleep 500"
drag 990 810 0 -294 6
vw "sleep 400" "abs 624 594" "sleep 250" "click 272"
sleep 2.2; shot pr
cap "Space|VOICEVOX がノートと歌詞から歌う"
vw "abs 1500 1040" "key space"; mark VOX1; sleep 5.2; vw "key space"; sleep 0.5
# --- 3. 歌詞の書き換え
cap "L|歌詞を書き換える — ゆき → はな"
vw "abs 440 817" "sleep 300" "click 272" "sleep 500" "key l" "sleep 700" "text はな" "sleep 600" "key enter" "sleep 300" "key esc"
sleep 0.8; shot lyric
cap "Space|書き換えた歌詞で、その場で歌い直す"
sleep 2.0
vw "abs 1500 1040" "key space"; mark VOX2; sleep 5.2; vw "key space"; sleep 0.5
# --- 4. キャラの切り替え
cap "キャラ|同じ歌を別の声で — 中国うさぎ → ずんだもん"
vw "abs 214 262" "sleep 300" "click 272" "sleep 900" "abs 160 308" "sleep 400" "click 272"
sleep 3.0; shot zunda
vw "abs 1500 1040" "key space"; mark VOX3; sleep 5.2; vw "key space"; sleep 0.5
cap "Ctrl+Z|元に戻す — 声は中国うさぎに"
vw "key z ctrl"; sleep 1.5; shot unzunda
# --- 5. プラグイン
cap "GUI|CLAP / VST3 / LV2 をホスト — エディタは本体の子窓に (Wayland)"
vw "key esc" "sleep 300" "abs 400 216" "sleep 200" "click 272"
sleep 1.0
vw "abs 270 266" "sleep 300" "click 272"
sleep 2.5; shot gui
vw "abs 1500 1040" "key space"; sleep 5; vw "key space"; sleep 0.5
vw "abs 270 266" "sleep 200" "click 272"; sleep 0.8
# --- 6. モジュレーション
cap "Follow|モジュレーション — Drums の音量を拾うエンベロープフォロワー"
vw "abs 450 264" "sleep 300" "click 272"; sleep 0.8; shot mod0
vw "abs 315 539" "sleep 300" "click 272" "sleep 700" "abs 320 585" "sleep 300" "click 272"; sleep 0.8; shot mod1
vw "abs 133 567" "sleep 300" "click 272" "sleep 700"; shot mod2
vw "abs 60 35" "sleep 300" "click 272"; sleep 0.8
cap "◉ → ドラッグ|立ち絵グループの拡大 X / Y に割り当てる"
vw "abs 253 567" "sleep 300" "click 272"; sleep 0.5
drag 215 303 0 -80 20
vw "abs 253 567" "sleep 300" "click 272"; sleep 0.5
drag 215 329 0 -80 20
sleep 0.8; shot mod3
cap "Space|音に合わせて立ち絵が脈打つ"
vw "key f12"; sleep 0.8; vw "abs 150 1000" "click 272"; sleep 0.5
vw "key space"; sleep 6.5; shot mod4; vw "key space"; sleep 0.5
vw "key f12"; sleep 0.6
# --- 7. セッションビュー
cap "Space|セッションビュー — ランチャーはアレンジの左と、ミキサーの上部に"
vw "abs 150 1000" "click 272" "sleep 200" "key space"; mark SESS
sleep 2.5
cap "Tab|エディタを閉じ (Alt+B)、行を高くして (Alt+ホイール)、ランチャーだけの表示に"
vw "key b alt"; sleep 0.5
vw "abs 1200 200" "hold alt"; for i in $(seq $SESS_ROW); do vw "wheel -1" "sleep 40"; done; vw "release"
sleep 0.3; vw "key tab"; sleep 0.6
# 列幅はポインタの下の列を基準に広がる。格子の左端に置いて「歌」の列を左に残す
vw "abs 712 300" "hold ctrl"; for i in $(seq 10); do vw "wheel -1" "sleep 40"; done; vw "release"
sleep 0.8; shot sess0
cap "Follow|フォローアクション — 16 拍で「間奏」へ、8 拍で「歌」へ自動で切り替わる"
sleep 5.5; shot sess1
sleep 4.5; shot sess2
vw "key space"; sleep 0.5
vw "abs 712 300" "hold ctrl"; for i in $(seq 10); do vw "wheel 1" "sleep 10"; done; vw "release"
vw "abs 150 1000" "click 272" "sleep 200" "key tab" "sleep 200" "key tab"; sleep 0.5
vw "abs 1200 200" "hold alt"; for i in $(seq $SESS_ROW); do vw "wheel 1" "sleep 10"; done; vw "release"
vw "abs 150 1000" "click 272" "sleep 200" "key b alt"; sleep 0.8; shot sess3
# --- 8. ミキサー内蔵の Comp / EQ
cap "クリック|全チャンネルに Comp / EQ を内蔵 — 帯のクリックで全 ch 一斉に開く"
drag 990 556 0 484 6
sleep 0.6
vw "abs 368 527" "sleep 300" "click 272"; sleep 1.0
vw "abs 400 527" "sleep 300" "click 272"; sleep 1.2
mark ZOOMON
vw "key space"; sleep 1.2; shot mix0
cap "ドラッグ|Drums の Thr を下げる — GR メーターが振れる"
drag 387 308 0 110 30
sleep 2.0; shot mix1
cap "ドラッグ|HF を持ち上げる — 帯の EQ カーブにも出る"
drag 403 493 0 -110 30
sleep 1.5; shot mix2
vw "key space"; sleep 0.4
mark ZOOMOFF
# --- 9. 大量のトラック
cap "Ctrl+Tab|別タブに 65 トラック・513 クリップ・2 万ノートの曲"
vw "abs 150 1000" "click 272" "sleep 200" "key tab ctrl"; sleep 1.0
# ミキサー (B) とエディタ (Alt+B) を閉じて、アレンジに画面を使う
vw "key b" "sleep 300" "key b alt"; sleep 0.6
vw "key space"; sleep 0.8
vw "abs 1100 400" "sleep 100"; for i in $(seq 30); do vw "wheel 1" "sleep 55"; done
sleep 0.4; shot many
for i in $(seq 30); do vw "wheel -1" "sleep 25"; done; sleep 0.5
cap "Ctrl+ホイール|サンプル単位まで拡大 — 寄ると 1 サンプルずつ折れ線で描く"
vw "abs 1100 $ZOOM_Y" "hold alt"; for i in $(seq $STRESS_ROW); do vw "wheel -1" "sleep 40"; done; vw "release"
vw "hold ctrl"; for i in $(seq $ZOOM_N); do vw "wheel -1" "sleep 15"; done; vw "release"
sleep 2.2; shot zoom
cap "Ctrl+ホイール|引くと 1/16 ずつ縮めた波形の階層 (LOD) から描く — 長い曲でも重くならない"
vw "hold ctrl"; for i in $(seq $ZOOM_N); do vw "wheel 1" "sleep 20"; done; vw "release"
sleep 0.8; shot zoomout
vw "hold alt"; for i in $(seq $STRESS_ROW); do vw "wheel 1" "sleep 10"; done; vw "release"
sleep 0.6
cap "ダブルクリック|2 万ノートのピアノロール — 見えている範囲だけを二分探索で描く"
vw "abs 1000 221" "sleep 300" "click 272" "sleep 100" "click 272"; sleep 1.0
# アレンジを畳んで (Ctrl+Alt+B) ピアノロールに画面を使う
vw "abs 150 1000" "click 272" "sleep 200" "key b ctrl alt"; sleep 1.0; shot stresspr0
# ノートは 64 小節まで。初めは 1〜37 小節が見えていて、1 ノッチ ≒ 1.25 小節 (この拡大率)
vw "abs 1000 600" "hold shift"; for i in $(seq 20); do vw "wheel 1" "sleep 45"; done; vw "release"
sleep 0.5; shot stresspr
cap "60fps|表示が同じなら描画命令を使い回す — 実 GPU では操作中も 60fps (この録画はソフトウェア描画)"
vw "hold ctrl"; for i in $(seq 8); do vw "wheel -1" "sleep 60"; done; vw "release"
sleep 0.5; shot stresspr1
vw "hold shift"; for i in $(seq 25); do vw "wheel -1" "sleep 45"; done; vw "release"
sleep 1.5; shot stresspr2
vw "key space"; sleep 0.4
cap "Ctrl+Tab|雪のタブへ戻る"
vw "abs 150 1000" "click 272" "sleep 200" "key tab ctrl"; sleep 1.5
# --- 10. テーマ
cap "Ctrl+P|テーマは JSON で差し替え — dark → light"
vw "abs 150 1000" "sleep 200" "click 272" "sleep 400" "key p ctrl"
wait_step themed
sleep 2.0; shot theme
vw "key p ctrl"; sleep 0.6; vw "abs 150 1000" "sleep 200" "click 272"; sleep 0.6
# --- 11. ショートカット一覧
cap "F1|ショートカット一覧"
vw "key f1"; sleep 4.0; shot help
mark END
capoff
if [ "$REC" = 1 ]; then
  rm -rf "$S/logs"; cp -r "$XDG_DATA_HOME/daw_01/logs_check" "$S/logs"
  wait $pid
  kill -INT $wfr; sleep 3; kill -9 $wfr 2>/dev/null
  kill -INT $rec; wait $rec
else
  kill $pid
fi
exec 3>&-
