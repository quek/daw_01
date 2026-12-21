# デモ動画の録画

daw_01 の機能を 1 場面ずつ実際に操作して見せるデモ動画 (1920x1080、音つき mp4) を、私設の
sway headless の中で録って合成する。ユーザーの画面には窓を出さない。

```bash
make release
nix develop -c nix shell --impure --expr 'with import <nixpkgs> {};
  [ (python3.withPackages (p: [ p.pillow ])) ffmpeg wf-recorder libxkbcommon ]' \
  -c scripts/demo_video/run.sh "<雪 のプロジェクトフォルダ>" [record|rehearse]
```

- 出力は `target/demo_video/daw_01_demo.mp4` (置き場は `DEMO_WORK` で変えられる)。
- `rehearse` は無音で同じ操作を流し、要所の画面を `target/demo_video/shot_*.png` に撮るだけ。
  座標合わせに使う。
- 素材の曲は作者ローカルの「20261220 雪」。元のフォルダは読むだけで、`prepare.py` がコピーに
  「間奏」シーンとフォローアクションを足す。比較用の大量トラックの曲 (65 トラック・513 クリップ・
  2 万ノート) は `prepare.py` と `stress_wavs.sh` が毎回同じものを作る。
- `record` は録音用の PipeWire null sink (`daw_demo_sink`) を作り、VOICEVOX エンジンが
  127.0.0.1:50021 に居なければ起こす (`VOICEVOX_ENGINE` か PATH の `voicevox-engine`)。
  どちらも終わったら片付ける。

## 部品

| ファイル | 役割 |
|---|---|
| `run.sh` | 入口。プロジェクトの用意 → 録画 → 合成 |
| `inner.sh` | 録画の本体。wl_headless の中で daw_gui を起こし、vinput で操作し、場面の時刻を `demo.marks` に書く |
| `demo.js` | daw_gui の `--script`。出力先・プロジェクトを開くこととテーマの切り替えだけ |
| `vinput/` | 仮想キーボード + ポインタ (wlr virtual pointer / virtual keyboard)。stdin の 1 行が 1 操作 |
| `prepare.py` / `stress_wavs.sh` / `make_stress.js` | デモ用プロジェクトの用意 |
| `make_caps.py` / `compose.py` | キャプション・拡大インセット・タイトルを重ねて mp4 にする |

## 罠

- 操作の座標は雪の画面割りに合わせた決め打ち。UI か曲が変わったら `rehearse` の画像で合わせ直す。
- ドラッグは離したあとに待つ。描画が重いと、離す操作と次の移動が同じフレームに入る。
  その場合、移動までドラッグとして加算される (`inner.sh` の `drag`)。
- 雪の Vox はランチャーのセルが鳴らしている。声やキャラを変えるときは、アレンジのクリップではなく
  鳴っているセルを選ぶ。
- 録音が録画より数十 ms 先行する。合成では `DEMO_AV_SEC` (既定 0.035) で補正する。
