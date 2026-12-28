# wl_headless の中で source する共通の準備。
# 初回起動のプラグイン走査を避ける: アプリのキャッシュ (VOICEVOX / プラグイン一覧) と VCV Rack の読み取り物を、私設の XDG_DATA_HOME に置く
# (一覧が無いと VCV Rack まで走査され、GLFW のエラーダイアログで止まる)
mkdir -p "$XDG_DATA_HOME/daw_01" "$XDG_DATA_HOME/Rack2"
for f in voicevox_cache voicevox_engine_seen.json plugin_database.json; do
  [ -e ~/.local/share/daw_01/$f ] && cp -r ~/.local/share/daw_01/$f "$XDG_DATA_HOME/daw_01/"
done
if [ -d ~/.local/share/Rack2 ]; then
  for e in plugins-lin-x64 licenses SurgeXTRack Stoermelder-P1 patches; do
    [ -e ~/.local/share/Rack2/$e ] && ln -s ~/.local/share/Rack2/$e "$XDG_DATA_HOME/Rack2/$e"
  done
  cp ~/.local/share/Rack2/*.json "$XDG_DATA_HOME/Rack2/" 2>/dev/null
fi
swaymsg output HEADLESS-1 resolution 1920x1080 >/dev/null
sleep 0.5
swaymsg 'for_window [title="Video Preview"] floating enable, resize set 800 450' >/dev/null

