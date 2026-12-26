# plan: Video export を in-process libav (rsmpeg + NVENC) で行う

最終更新: 2026-06-06 (設計と実装)。全 Phase 完了。decode の側は
[plan_video_decode_unify.md](plan_video_decode_unify.md)。

## 実装状況

| 項目 | 結果 | commit |
|---|---|---|
| Phase 1: export encode を NVENC 化 | 完了 | `6e3ae59` |
| Phase 3: 10-bit を含む decode を in-process libav に | 完了 | `422ab8c` / `fb56e89` |
| NVENC フォールバック (software encoder + swscale) | 完了 | `aecc7e6` |
| Phase 2a: encode を専用スレッドに分離 (encode∥composite+readback) | 21.0s→18.3s (~13%) | `cd75a0a` |
| Phase 2b: async readback で composite∥readback∥encode を 3 段 overlap | 18.3s→15.5s (元 21.0s から ~26%) | `73a1b2c` |

パイプラインは decode (libav SW) → composite (wgpu) → readback (async double-buffer) → encode (NVENC worker)。
実測 27.4s/1080p (10-bit + 立ち絵 + 音声) を **15.5s** (debug, ~1.8×RT)。

## 0. 背景 / 実測診断

ユーザー報告: `20260512.daw` の Video export が「とても時間がかかる」。ソース動画は H.264 High 10
(10-bit, `yuv420p10le`)、1920×1080 / 30fps / 58.7s (1763 frame)。

| ステージ | 実測 | 意味 |
|---|---|---|
| CPU software decode (全クリップ) | **1.6s** (≈36×RT) | **デコードは全くボトルネックでない** |
| NVDEC `-hwaccel cuda` | **init 失敗** | 10-bit H.264 は Ampere の NVDEC 非対応 |
| SW encode (libx264 medium) | **13s** | software encoder の重さ |
| NVENC encode 自体 | ほぼ一瞬 | RTX 3070 の専用シリコンが遊休だった |

ボトルネックは 3 つ:

1. **ソフトウェアの H.264 エンコーダ**。
2. **毎フレームの同期 GPU readback**: `submit → map_async → device.poll(Wait) → recv` を毎フレーム行うと、
   GPU を全フラッシュして CPU を待たせ、何も並列化されない (CPU 3%・GPU 遊休なのに遅い = ストール律速)。
3. **スカラー単スレッドの RGBA→NV12 変換**をクリティカルパス上で行うこと。

## 1. 決定

- **encode も decode も libav に統一**する。外部プロセスは起こさない。
- **合成は wgpu OffscreenRenderer** (preview / export の一致は hard 要件)。
- 10-bit H.264 の HW デコードは RTX 3070 (Ampere) に無い (NVIDIA が足したのは Blackwell / Video Codec SDK 13.0)。
  デコードは 1.6s なので software で足りる。
  根拠: https://developer.nvidia.com/blog/nvidia-video-codec-sdk-13-0-powered-by-nvidia-blackwell/

## 2. アーキテクチャ

```
[source decode] libav SW decode
        │ BGRA upload
        ▼
[wgpu OffscreenRenderer 合成]  ← preview と同一 Scene
        │ submit_readback / finish_readback (async double-buffer)
        ▼ RGBA8
[libav encoder (rsmpeg、専用スレッド)]
   h264_nvenc (RGBA 直入力 → GPU で YUV 変換)
   + native AAC (hound WAV から)
   + mp4 mux (libavformat)
```

### 2.1 RGBA → NVENC のピクセルフォーマット方針

- `h264_nvenc` は **packed 8-bit RGB を直接入力**できる (`AV_PIX_FMT_BGR0` / `0BGR32` 等、`IS_RGB` macro)。
  NVENC が GPU で RGB→YUV 変換するので、CPU の変換が要らない。
  根拠: `libavcodec/nvenc.c` の `ff_nvenc_pix_fmts[]`, `nvenc_map_buffer_format`。
- **色の落とし穴**: nvenc.c は RGB 入力時に **BT.601 (BT470BG) + limited range をハードコード**し、
  `colorspace` / `color_range` を無視する。
  根拠: `nvenc_setup_h264_config`, https://ffmpeg.org/pipermail/ffmpeg-user/2023-March/056142.html
- 既定は RGBA 直入力 (Path A、BT.601)。
- 色の厳密化 (Path B) は将来の選択肢: swscale で RGBA→NV12 を BT.709 + 明示 range で変換し (`SwsContext` の
  `threads` で並列化)、VUI を正しく付ける。根拠: https://projects.blender.org/blender/blender/pulls/116008
- OffscreenRenderer の target は sRGB-encoded 8-bit。バイトは plain 8-bit として matrix だけを適用する。

### 2.2 NVENC エンコードパラメータ (~5 Mbit/s 1080p30 visually transparent)

`preset p5/p6 / tune hq / rc vbr / multipass fullres / b:v 5M / maxrate 8M / bufsize 16M /
profile high / bf 3 / rc-lookahead 32 / spatial-aq 1 / temporal-aq 1`。
codec-private opt は `AVDictionary` で `open(Some(dict))`。根拠: StreamFX NVENC wiki, NVENC SDK guide。

### 2.3 NVENC が使えないとき

`find_encoder_by_name("h264_nvenc")` が None、または `open()` が失敗したら software の encoder に替える
(`libopenh264` → `libx264`。候補の正本は `daw_gui/src/libav_encoder.rs`)。

## 3. ビルド設定

- crate は **rsmpeg** (FFmpeg 7.1 の feature)。FFmpeg の headers・libs・binding は flake の dev shell が環境変数で渡す
  ([linux.md](linux.md)「FFmpeg」)。
- binding は commit 済みの `daw_gui/ffmpeg/binding_ffmpeg_7.1_linux.rs`。**FFmpeg の major を上げるときに作り直す**。
- H.264 の特許 (Via LA) は FFmpeg のライセンスとは別問題 (商用配布時に別途要評価)。

## 4. 引用 (一次情報)

- rsmpeg: https://github.com/larksuite/rsmpeg (`tests/ffmpeg_examples/`)
- rusty_ffmpeg: https://github.com/CCExtractor/rusty_ffmpeg (`build.rs`, env 契約)
- nvenc RGB 入力 / 色: `libavcodec/nvenc.c`, https://ffmpeg.org/pipermail/ffmpeg-user/2023-March/056142.html
- swscale threads: https://projects.blender.org/blender/blender/pulls/116008
