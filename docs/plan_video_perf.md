# plan_video_perf.md — Preview window の frame-pacing

related: [plan_video.md](plan_video.md)、[plan_video_decode_unify.md](plan_video_decode_unify.md)

## 目標

debug build でも 1080p60 H.264 source を **30fps 以上** で smooth に preview する。GUI スレッドは decode で止めない。

## 形

```text
   main thread                     video-decode-worker thread
   ───────────                     ──────────────────────────
   active_sources_at(playhead)     wait_for_request()
        │ for each source:               │
        │  request(id, path, center)     ▼
        ▼                          engine.decode_at(id, path, center)
   drain_results()                       │ → BGRA frame (libav SW)
        │                                ▼
        ▼                          result_tx.send(DecodedRing)
   preview.upload_frame(id, slot, frame)
        │
        ▼
   composite (各 source の nearest slot の texture + alpha)
```

- `request` は source ごとに最新の要求だけを残す (`Mutex<HashMap<VideoSourceId, PendingRequest>>`)。scrub しても溜まらない。
- 結果は `DecodedRing` (`RingSlot { target_micros, frame }` の列)。main は `cached_rings` に最新の 1 つを持ち、
  `nearest_slot` で今の source 時刻に最も近い slot を選ぶ。
- libav の BGRA は最新 1 枚なので、ring は 1 slot (slot 0) だけを使う。
- BGRA のまま GPU へ上げる (`upload_texture_bgra`)。CPU で R と B を入れ替えない。

## Seek

`decode_at` が前回の decode 位置からの差で「前へ歩く / seek する」を選ぶ。新しい `DecodedRing` が古いものを
丸ごと置き換えるので、ring を flush する処理は無い。

## 検証

- smoke test: `cargo run -p daw_gui -- --smoke-test daw_gui/tests/fixtures/smoke_test.mp4` が exit 0。
- 実機: 1080p60 source × 30fps preview で frame-pacing を目視。diagnostic log の `main render fps` が 30 以上、
  `max_dt_ms` が 50 未満。

## 実装

[video_playback.rs](../daw_gui/src/video_playback.rs)、
[video_playback_worker.rs](../daw_gui/src/video_playback_worker.rs)、
[runner/video_plan.rs](../daw_gui/src/view/runner/video_plan.rs)、
[preview_window.rs](../daw_gui/src/view/preview_window.rs)。
