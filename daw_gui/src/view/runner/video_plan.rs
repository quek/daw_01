//! 映像の「何を映すか」を映像の fps で組み直す (`docs/plan_daw_screen_mv.md` P1) と、decode worker が
//! 返したフレームを開いている窓の texture へ上げる。runner の 1 フレームから呼ぶ。

use std::time::Instant;

use super::RunnerState;
use crate::video_compositor::CachedRingSlot;

pub(super) fn drive_video_plan(state: &mut RunnerState) {
    // Step 1: always drain results first, even on throttled
    // frames. Decoded frames are precious — uploading them is
    // cheap (GPU memcpy) and keeps the texture fresh.
    drain_preview_worker_results(state);

    // Throttle the request side. Use a small floor (24fps =
    // ~41ms) so a malformed project framerate (0 / NaN) still
    // permits some decoding.
    let frame_interval_ms = {
        let fps = state.app.cur.song_doc.song().video_framerate.max(1.0);
        (1000.0 / fps).round().max(33.0) as u64
    };
    let now = Instant::now();
    if let Some(last) = state.last_preview_drive_at
        && now.duration_since(last).as_millis() < frame_interval_ms as u128
    {
        return;
    }
    state.last_preview_drive_at = Some(now);

    let Some(playhead_beat) = state.app.cur.transport.playhead_beat else {
        state.video_plan = crate::video_compositor::FramePlan::default();
        return;
    };
    // 何を映すかは 1 回だけ組み、preview と本体の重ね表示が同じものを描く
    // (`docs/plan_daw_screen_mv.md` P1)。
    if let Some(scopes) = state.app.ipc.shm.device_scope.as_deref() {
        state.vis_live.poll(scopes, state.app.pk());
    }
    state.video_plan = crate::video_compositor::build_frame_plan(
        &state.app,
        &state.cached_rings,
        &state.playback_worker,
        &mut state.vis_live,
        playhead_beat,
    );
}

/// docs/plan_video_perf.md P4: drain the worker's ring snapshots
/// and upload each ring slot into the preview window's
/// per-`(source_id, slot_idx)` texture cache, then record the
/// ring slot metadata in `state.cached_rings` so the composite
/// pass can pick the slot nearest to the current playhead.
/// Idempotent / cheap when the worker is idle.
fn drain_preview_worker_results(state: &mut RunnerState) {
    let rings = state.playback_worker.drain_results();
    if rings.is_empty() {
        return;
    }
    for ring in rings {
        let source_id = ring.source_id;
        let mut cached: Vec<CachedRingSlot> = Vec::with_capacity(ring.slots.len());
        for slot in &ring.slots {
            let t_upload_start = std::time::Instant::now();
            // libav is a 1-frame-latest BGRA sink, so the worker only fills
            // slot 0 (docs/plan_video_decode_unify.md).
            let (frame_bytes, w, h, slot_idx) = (
                slot.frame.bgra.len(),
                slot.frame.width,
                slot.frame.height,
                0_u8,
            );
            // texture は窓 (Device) ごと。開いている側すべてへ同じ key で上げる。
            if let Some(preview) = state.preview.as_mut() {
                preview.compositor.upload_frame(&mut preview.renderer, source_id, slot_idx, &slot.frame);
            }
            if let Some(screen) = state.screen_compositor.as_mut() {
                screen.upload_frame(&mut state.renderer, source_id, slot_idx, &slot.frame);
            }
            cached.push(CachedRingSlot {
                target_micros: slot.target_micros,
                slot_idx,
                width: w,
                height: h,
            });
            if slot.target_micros > 0 && state.preview_upload_log_remaining > 0 {
                state.preview_upload_log_remaining =
                    state.preview_upload_log_remaining.saturating_sub(1);
                let upload_ms = t_upload_start.elapsed().as_millis() as u64;
                tracing::info!(
                    video_source_id = source_id,
                    source_micros = slot.target_micros,
                    variant = "bgra",
                    slot_idx,
                    width = w,
                    height = h,
                    frame_bytes,
                    upload_ms,
                    "preview upload timing"
                );
            }
        }
        // Keep cached slots ordered by `target_micros` so the
        // nearest-slot binary search in `nearest_ring_slot` works.
        cached.sort_by_key(|s| s.target_micros);
        state.cached_rings.insert(source_id, cached);
    }
}
