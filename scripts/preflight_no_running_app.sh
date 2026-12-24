#!/usr/bin/env bash
# 実行系 make target の前提条件チェック: daw_gui が起動していたら止める。
#
# 使い方: bash scripts/preflight_no_running_app.sh [--same-build] [呼び出し元の target 名]
#         DAW01_SKIP_PREFLIGHT=1 を付けると検査を飛ばす (下記「迂回」参照)。
#
# なぜ要るか
# ----------
# `make test-real-audio` は実物の audio device を開くので、使用中の DAW の再生に影響しうる。
# `make run` の二重起動も止める (対話起動は single-instance gate が 2 つ目を既存の窓の前面化だけで
# 終わらせるので、新しくビルドした方ではなく古い窓を見て確かめたつもりになる。起動中は build も ERROR 5 で落ちうる)。
#
# これは Claude だけの問題ではない。**ユーザーが DAW を開いたまま手で `make test-real-audio` を
# 打っても同じことが起きる**。だから知識を Makefile 側に置く。
#
# --same-build
# ------------
# `make test` 等は、起動中の DAW と並べて走る (音の出ない合成デバイス・低い優先度・隔離したデータ —
# `daw_gui/src/background_run.rs`)。止めるのは、起動中の DAW が **この repo の target/debug の exe** のときだけ:
# テストの前の build が子 exe を差し替え、DAW が子を起こし直したときに版が食い違う。exe の場所を読めない環境
# (/proc の無い OS) では従来どおり止める。
#
# 迂回
# ----
# `DAW01_SKIP_PREFLIGHT=1 make test` で飛ばせる。CI / ヘッドレス環境や、プロセス一覧の
# 取り方がこのスクリプトの想定と違う環境で誤検知したときに詰まないための逃げ道。
# 飛ばしたことは必ず表示する (黙って通さない)。
#
# 判定できないとき
# ----------------
# tasklist も pgrep も ps も無ければ **警告して通す**。「検査できなかった」ことを
# 見えるようにするのが目的で、緑に見せかけないこと自体が要件
# (memory: reference_msys_make_traps の reference_make_argv_backslash_loss 節 / 偽グリーンを作らない)。
set -u

same_build=0
if [ "${1:-}" = "--same-build" ]; then
    same_build=1
    shift
fi
caller="${1:-make}"
# DAW01_PREFLIGHT_APP は検査対象のプロセス名を差し替える口。この検査自身を
# 「必ず居るプロセス名」で試して**実際に止まること**を確かめるために要る
# (居ないはずの名前で試すだけでは、常に素通りしていても緑に見える)。
APP="${DAW01_PREFLIGHT_APP:-daw_gui}"

if [ "${DAW01_SKIP_PREFLIGHT:-0}" != "0" ]; then
    printf 'preflight: DAW01_SKIP_PREFLIGHT により起動チェックを飛ばしました (%s)\n' "$caller"
    exit 0
fi

running=""
how=""
# プロセス一覧を 1 度だけ取り、**一覧そのものが妥当か**を先に確かめる。
# 「空の出力」を「起動していない」と読むのが偽陰性の作り方なので、
# 行数が明らかに足りなければ「判定できなかった」に倒す (黙って通さない)。
listing=""
if command -v tasklist >/dev/null 2>&1; then
    how="tasklist"
    # **引数を渡さない**。`//FI "IMAGENAME eq ..."` は MSYS のパス変換に晒されるうえ、
    # make 経由だとクロスランタイム起動で引数が壊れる (memory reference_msys_make_traps の
    # reference_make_argv_backslash_loss 節)。
    # 素の tasklist は 1 行目からイメージ名で始まるので、行頭一致で足りる。
    listing="$(tasklist 2>/dev/null)"
    pattern="^$APP([.]exe)?[[:space:]]"
elif command -v pgrep >/dev/null 2>&1; then
    how="pgrep"
    # `-l` は「PID 実行ファイル名」だけを出す。引数まで見る `-a` にすると、引数に名前があるだけのプロセス
    # (`cargo test -p daw_gui` / エディタ / 検査を呼んだ shell 自身) を起動中と誤判定する。
    listing="$(pgrep -l . 2>/dev/null)"
    pattern="^[0-9]+[[:space:]]+$APP$"
elif command -v ps >/dev/null 2>&1; then
    how="ps"
    # comm= はコマンド名だけを出すので、grep 自身のコマンドラインに引っかからない。
    listing="$(ps -e -o comm= 2>/dev/null)"
    pattern="(^|/)$APP([.]exe)?$"
else
    printf 'preflight: [警告] プロセス一覧を取る手段がありません (tasklist / pgrep / ps のいずれも無し)。\n' >&2
    printf '  %s が起動しているかを確認できないまま %s を続行します。\n' "$APP" "$caller" >&2
    printf '  実機を触っている最中なら、いったん閉じてから実行してください。\n' >&2
    exit 0
fi

# プローブの妥当性検査。どんなマシンでもプロセスは数十個あるので、数行しか返って
# こないなら一覧の取得自体が失敗している (権限 / 別セッション / 出力エンコーディング)。
# その状態を「起動していない」と読むと、静かに素通りする検査ができあがる。
if [ "$(printf '%s\n' "$listing" | wc -l)" -lt 5 ]; then
    printf 'preflight: [警告] プロセス一覧が取得できていません (%s の出力が %s 行)。\n' \
        "$how" "$(printf '%s\n' "$listing" | wc -l)" >&2
    printf '  %s が起動しているかを判定できないまま %s を続行します。\n' "$APP" "$caller" >&2
    printf '  実機を触っている最中なら、いったん閉じてから実行してください。\n' >&2
    exit 0
fi

if printf '%s\n' "$listing" | grep -qiE "$pattern"; then
    running="$APP"
fi

if [ -n "$running" ] && [ "$same_build" = 1 ] && [ -d /proc/self ] && command -v pgrep >/dev/null 2>&1; then
    debug_dir="$(cd "$(dirname "$0")/.." && pwd -P)/target/debug/"
    running=""
    for pid in $(pgrep -x "$APP"); do
        # 読めない (= 別ユーザー等) なら場所が分からないので止める側に倒す。直前に終わったプロセスは数えない。
        exe="$(readlink "/proc/$pid/exe" 2>/dev/null)" || { [ -d "/proc/$pid" ] && running="$APP"; continue; }
        case "$exe" in "$debug_dir"*) running="$APP" ;; esac
    done
    [ -n "$running" ] || printf 'preflight: %s が起動中ですが、別のビルドなので並べて走らせます (%s)\n' "$APP" "$caller"
fi

if [ -n "$running" ]; then
    printf 'preflight: [中止] %s が起動しています (%s で検出)。\n' "$APP" "$how" >&2
    printf '\n' >&2
    if [ "$same_build" = 1 ]; then
        printf '  起動中の DAW はこの repo の target/debug の exe です。%s のビルドが子プロセスの exe を差し替え、\n' "$caller" >&2
        printf '  DAW が子を起こし直したときに版が食い違います (release 版なら起動したまま回せます)。\n' >&2
    else
        printf '  %s は 2 つ目の daw_gui を起動し、実物の audio device を開きます。\n' "$caller" >&2
        printf '  開いているプロジェクトの再生に影響します。\n' >&2
    fi
    printf '\n' >&2
    printf '  どうすればよいか:\n' >&2
    printf '    1. daw_gui を閉じてから実行し直す (自分で kill しないこと)\n' >&2
    printf '    2. 起動しないテストだけでよければ  make test-nolaunch\n' >&2
    printf '    3. 承知のうえで回すなら           DAW01_SKIP_PREFLIGHT=1 make %s\n' "$caller" >&2
    exit 1
fi

exit 0
