# plan: 動画デコードの libav 一本化

preview・export・import (metadata / thumbnail / 音声抽出) のデコードを 1 つの libav エンジンに揃える設計。実装済み。

理由: デコーダが 2 つあると「片方で試す → 失敗を検出 → 切り替える」の二重経路と判定が常に動き、形式ごとの対応の差と
GPU API 間の受け渡し (共有ハンドルの寿命・同期) が不具合の温床になる。ユーザーの実素材 (10-bit H.264) は libav の
software decode で全部読める。

## 決定: 単一 libav エンジン + BGRA シンク

**preview と export が共有する単一 libav (rsmpeg) デコードエンジン。既定は SW デコード、
BGRA8 出力、wgpu の BGRA テクスチャへアップロード。** 「より高度」な経路は bindings で到達不能、または preview 解像度で
無益なので、これが理想である (下記)。

### GPU 受け渡しの三択と選定 (一次情報で確定)

wgpu-hal 29.x / rsmpeg 0.17 (ffmpeg 7.1) を実ソースで精査した結論:

1. **zero-copy Vulkan VkImage import** — **却下 (到達不能)**。
   - wgpu 側は準備済 (`wgpu_hal::vulkan::Device::texture_from_raw` が存在、`TextureMemory::External`)。
   - **決定的ブロッカー: rsmpeg 0.17 が Vulkan hwcontext を一切 expose していない。**
     `rusty_ffmpeg` の bindgen whitelist は `hwcontext_vulkan.h` をコメントアウトしており
     (`build.rs:113`)、`AVVulkanDeviceContext` / `AVVulkanFramesContext` / `AVVkFrame` が FFI に
     存在しない → ffmpeg にデバイスを渡すことも、デコードされた `VkImage` を受け取ることも不可。
     `rusty_ffmpeg` を fork するか `#[repr(C)]` を手書き (ffmpeg point release で layout 崩壊) が必要。
   - さらに wgpu-hal 29 は **`VkSamplerYcbcrConversion` を有効化していない** (`adapter.rs:418` で
     コメントアウト) → HW ycbcr サンプリング不可。NV12/P010 を 2 plane view にして BT.709 を
     WGSL で手計算する必要。external-semaphore/fence 拡張も皆無 = cross-API 同期を生実装する必要。
   - 1080p では帯域上の利得ゼロ、かつ NVIDIA の Vulkan decode にはドライバハングの既知報告。
     **明示的に却下する。**

2. **HW-decode + `av_hwframe_transfer_data` (GPU→CPU readback) + BGRA upload** — **却下 (readback trap)**。
   rsmpeg 0.17 で到達できる唯一の HW 出力経路だが、高価な PCIe download を残したまま HW 複雑性を
   足すだけ (4K で数 ms/frame、しばしば純 SW ≧)。

3. **SW decode + BGRA** — **採用**。GPU の API に触れない (shared-device も
   hal barrier も per-driver validation も無い)。export 経路で実証済み。1080p H.264 SW decode は
   **実時間の 8〜20 倍**の余裕。

### SW 既定の正当性

- ユーザーの実素材 **10-bit H.264 High10 は Ampere で HW デコード不可** (NVDEC app note)。どのみち SW。
- SW は全フォーマットの universal fallback (ドライバ癖に対する安全網も兼ねる)。
- HW opt-in は **構造だけ用意して speculative には積まない** (KISS)。`avcodec_get_hw_config` で HW
  デコーダの有無は分かるが、readback trap のため初期実装では配線しない。将来 4K で実測ニーズが
  出たら per-codec opt-in を同じ BGRA シンクの背後に足せる形にしておく。

### 将来の in-place 最適化 (今は採らない)

NV12/P010 の plane-upload + BT.709-in-WGSL は upload 帯域を約 2.6× 削減 (12bpp vs 32bpp) し CPU の
RGB 変換も省ける。**同じテクスチャシンクの背後の最適化**として、4K preview の upload が実測ボトルに
なった時のみ導入。1080p では domain-agnostic renderer に YUV shader と 2-plane texture kind を
足す価値が無いので初期採用しない。

## モジュール構成 (as-built)

各ファイルがサイズ budget (実コード 1,000 行) に十分収まるため、`video/` ディレクトリへは分けていない:

- `video_playback.rs` — song → active-frames の純 timeline クエリ + `DecodedFrame`
  (BGRA struct) + 単一 libav エンジンを owner する薄い `VideoPlaybackEngine` + `bgra_to_rgba`。
- `libav_decoder.rs` — **単一 libav エンジン** (`LibavVideoDecoder` / `SourceDecoder` / `DecodedBgra`)。
  preview (`new_preview` = 960px 縮小) と export (`new` = native) の**唯一のデコーダ**。デコードの SSoT。
- `video_playback_worker.rs` — preview 用背景デコードスレッド (mpsc)。ring は
  BGRA では 1 スロットに退化 (center フレームのみ decode。`DecodedRing`/`RingSlot` の器は drain 側
  互換のため維持)。
- `import_video.rs` — libav による probe (avformat) / thumbnail (単一 libav エンジン再利用) /
  音声抽出 (avcodec decode + swresample → Float32 → hound WAV)。

### 保持シーム (再構築で維持する契約)

- `active_sources_at(song, playhead) -> Vec<ActiveVideoFrame>` (純モデルクエリ) → `worker.request` →
  worker が frame をデコード → `preview.upload_frame` → composite が texture を sample。
- **`DecodedFrame` は BGRA 単一 payload**。lookahead ring は BGRA では「1-frame-latest」なので、
  per-source 単一テクスチャで足りる (KISS)。
- `preview.upload_frame` / `upload_texture_bgra` はそのまま (BGRA アップロードは既存経路)。

## 性能チェックポイント (実装前の唯一の de-risk)

敵対的検証が指摘した唯一のリスク: **crossfade / multi-track = 同一 playhead で N 本同時デコード**。
export は offline/freewheel (壁時計デッドライン無し) だが preview は実時間デッドライン + scrub seek +
audio engine が別デッドラインを持つ。「8〜20× 実時間」は 1080p **1 本**の値。

→ **実装の最初のステップで、ユーザーの実素材 (10-bit High10) の 2 本 crossfade + scrub を libav SW で
デコードし持続 frame time を実測**してから module split を確定する。もし 2 本 10-bit が持続不能なら、
緩和策は「per-source デコードスレッド」「frame cache」「scrub 中は keyframe に落とす」等 (SW の正しさは
不変、pacing の問題)。

## アーキテクチャ不変条件との整合

- **#2 wire は blob-less**: 変更なし (video frame は IPC を渡らず daw_gui 内で完結)。
- **#6 live と export は同じ render**: むしろ強化 — デコードも single engine で SSoT 化。
- **#8 daw-ui core はドメイン知識を持たない**: renderer は「BGRA 矩形を upload」だけ残す (backend 分岐を持たない)。
- **#9 サイズ budget**: `video/` 分割で全ファイル実コード 1,000 行以内。
  `video_playback.rs` (計画時 物理 1,946 行) は解体 — as-built では物理 892 行 /
  **実コード 284 行** (r.md #76 の `python scripts/loc_budget.py --report` で実測)。
- **RT 境界**: 全経路は GUI worker / export loop 上。audio RT スレッドは動画に触れない。BGRA scratch は
  再利用 (現 `libav_decoder.rs` の pattern) で hot loop の `Vec::new()` 無し。

## 検証計画

- `make check` / `make clippy` / `make test` green。
- **実機 (必須、build/test/clippy では捕まらない)**: `daw_gui` を自分で起動し `scratch/20260512` を再生 →
  ① クラッシュ再発しないこと ② preview が正しく描画 ③ 2 本 crossfade + scrub で持続 real-time。
- import 経路: 動画 import で thumbnail / 寸法 / fps / 長さ / 音声抽出が ffprobe の値と一致すること。
- commit 前にユーザー sign-off (`feedback_confirm_before_commit`)。
