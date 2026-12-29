//! 録っている最中の波形: engine が録りながら送ってくる山 ([`TAKE_PEAK_FRAMES`] フレームごと) を並べる。アレンジの録音中の区間と、
//! セルの録音が同じこれで描く。

use common::audio_take::TAKE_PEAK_FRAMES;

use super::*;

/// 波形の振れ幅 (高さに対する割合)。
const WAVE_HEIGHT: f32 = 0.9;

/// 波形の横の位置決め: 左端が WAV の `frame0` で、右へ 1px ごとに `frames_per_px` 進む。
#[derive(Clone, Copy)]
pub(super) struct WaveMap {
    pub frame0: f64,
    pub frames_per_px: f64,
}

/// `r` の中に、画面の 1px ごとに 1 本の縦線で波形を描く (`visible` の中だけ)。`rim` = 上下の縁 (どんな色の上にも乗る所で付ける)。
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn push_take_wave(hctx: &mut HeavyCtx<'_, '_, AppData>, (ink, rim): (Color, Option<Color>), r: Rect, visible: Rect, map: WaveMap, peaks: &[u8]) {
    let bucket = f64::from(TAKE_PEAK_FRAMES);
    let mid = r.y + r.h * 0.5;
    let half = r.h * 0.5 * WAVE_HEIGHT;
    let right = (r.x + r.w).min(visible.x + visible.w);
    let mut x = r.x.max(visible.x).floor();
    while x < right {
        let from = map.frame0 + f64::from((x - r.x).max(0.0)) * map.frames_per_px;
        let k0 = (from / bucket) as usize;
        if k0 >= peaks.len() {
            break;
        }
        let k1 = (((from + map.frames_per_px) / bucket).ceil() as usize).clamp(k0 + 1, peaks.len());
        let peak = peaks[k0..k1].iter().copied().max().unwrap_or(0);
        let h = (f32::from(peak) / 255.0 * half).max(0.5);
        if let Some(rim) = rim {
            push_filled_rect(hctx, Rect { x, y: mid - h - 1.0, w: 1.0, h: h * 2.0 + 2.0 }, rim);
        }
        push_filled_rect(hctx, Rect { x, y: mid - h, w: 1.0, h: h * 2.0 }, ink);
        x += 1.0;
    }
}
