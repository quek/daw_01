#!/usr/bin/env bash
# target/ が大きくなりすぎていたら知らせる (知らせるだけで、常に exit 0)。
#
# cargo はコードや設定が変わるたびに別名の成果物を足し、古い版を自分では消さない (2026-12 に 12 日で約 290 GB)。
# 消してよいかは人が決めることなので、ここでは消さない。閾値は DAW01_TARGET_NOTICE_GB で変えられる。
set -u

cd "$(dirname "$0")/.." || exit 0
limit="${DAW01_TARGET_NOTICE_GB:-150}"
[ -d target ] || exit 0
# 数百 GB の木を毎回なめないよう、測るのは半日に 1 回 (stamp は掃除で一緒に消えるので、掃除の後は測り直す)。
stamp=target/.size_notice
if [ -n "$(find "$stamp" -mmin -720 2>/dev/null)" ]; then
    size="$(cat "$stamp")"
else
    # ビルドと並んで走ると、消えたファイルで du が非 0 を返す。読めた合計はそのまま使える。
    size="$(du -s --block-size=1G target 2>/dev/null | cut -f1)"
    printf '%s\n' "$size" >"$stamp"
fi
case "$size" in '' | *[!0-9]*) echo "target-size: [警告] target/ の大きさを測れませんでした" >&2; exit 0 ;; esac
if [ "$size" -gt "$limit" ]; then
    printf 'target-size: [お知らせ] target/ が %s GB あります (目安 %s GB)。\n' "$size" "$limit" >&2
    printf '  make clean-keep-release で、release の実行に要る 3 exe だけを残して消せます (次のビルドは最初から)。\n' >&2
fi
exit 0
