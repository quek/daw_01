//! track header の音量フェーダー (名前の下の横帯 + つまみ): press / ドラッグ / 確定 / 描画。
//!
//! 操作はミキサーのフェーダーと同じ: つかんだ所からの相対移動 (押しただけでは変わらない)、
//! Ctrl で 1/10、ダブルクリックで 0dB。値は `FADER_SCALE` 上の位置 (0..1) で持つ。

use crate::widgets::release_rewind::{RewindAxes, accept_release_pos};
use super::*;
use crate::view::FADER_SCALE;
use common::fader::{SILENCE_DB, amp_to_frac, frac_to_amp, frac_to_db};
use daw_ui_core::widgets::xy_point::FINE_DRAG_SCALE;

/// 帯の下にはみ出してつかめる幅 (px)。上は M/S/R の下端まで。
const GRAB_BELOW: f32 = 6.0;
const THUMB_W: f32 = 6.0;

/// 行の中のフェーダーの場所 (描画と press が同じものを見る)。
#[derive(Clone, Copy, Debug)]
pub(super) struct FaderRects {
    /// 見える帯。
    pub(super) band: Rect,
    /// つかめる範囲。帯より上下に広く、行からは出ない。
    pub(super) grab: Rect,
}

impl FaderRects {
    /// `top` = 帯の上の物 (M/S/R) の下端。
    pub(super) fn new(band: Rect, top: f32, row: Rect) -> Self {
        let bottom = (band.y + band.h + GRAB_BELOW).min(row.y + row.h);
        Self { band, grab: Rect { y: top, h: (bottom - top).max(0.0), ..band } }
    }
}

/// フェーダーのドラッグ。
#[derive(Clone, Copy, Debug)]
pub(super) struct TrackVolumeDragSession {
    pub(super) track_id: u32,
    /// press 時の値 (Esc で戻す先)。
    pub(super) initial: f32,
    /// 今の値。
    pub(super) value: f32,
    /// 相対移動の基準。Ctrl を押し離ししたら取り直す (値を飛ばさない)。
    anchor_value: f32,
    anchor_x: f32,
    /// press 時の x (release frame の巻き戻し検知)。
    press_x: f32,
    ctrl: bool,
    band_w: f32,
}

impl TrackVolumeDragSession {
    pub(super) fn new(track_id: u32, value: f32, x: f32, ctrl: bool, band_w: f32) -> Self {
        Self {
            track_id,
            initial: value,
            value,
            anchor_value: value,
            anchor_x: x,
            press_x: x,
            ctrl,
            band_w: band_w.max(1.0),
        }
    }

    /// ポインタに追従し、値が変わったかを返す。release frame は巻き戻った位置と先に離れた Ctrl を拾わない。
    pub(super) fn advance(&mut self, x: f32, ctrl: bool, is_release: bool) -> bool {
        if !accept_release_pos(is_release, RewindAxes::X { cur: x, anchor: self.press_x }) {
            return false;
        }
        if !is_release && ctrl != self.ctrl {
            self.ctrl = ctrl;
            self.anchor_value = self.value;
            self.anchor_x = x;
        }
        let scale = if self.ctrl { FINE_DRAG_SCALE } else { 1.0 };
        let before = self.value;
        self.value = (self.anchor_value + (x - self.anchor_x) / self.band_w * scale).clamp(0.0, 1.0);
        self.value != before
    }
}

/// 音量 `amp` のときのつまみの位置 (`FADER_SCALE` の上の 0..1)。
pub(super) fn position(amp: f32) -> f32 {
    amp_to_frac(f64::from(amp)) as f32
}

pub(super) fn set_volume(track: u32, frac: f32) -> Edit<AppData> {
    let amp = frac_to_amp(f64::from(frac)) as f32;
    Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::SetTrackVolume { track, amp }))
}

/// フェーダーの上の press。ダブルクリックなら 0dB に、そうでなければドラッグを始める。
pub(super) fn press(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>, t: &ArrangementTrack, grab: Rect, x: f32) {
    if ui.take_double_click_press_in_rect(grab).is_some() {
        ui.push_edit(set_volume(t.id, FADER_SCALE.db_to_frac(0.0)));
        return;
    }
    let value = position(t.volume);
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    state.track_volume_drag =
        Some(TrackVolumeDragSession::new(t.id, value, x, f.pointer.modifiers.ctrl, grab.w));
}

/// ドラッグを 1 フレーム進め、変わった値を model へ流す (離したフレームも同じ)。
pub(super) fn advance(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let Some((x, _)) = f.pointer.pos else { return };
    let state: &mut ArrangementState = ui.widget_state(f.wid);
    let Some(tv) = state.track_volume_drag.as_mut() else { return };
    if tv.advance(x, f.pointer.modifiers.ctrl, f.pointer.primary_just_released) {
        let edit = set_volume(tv.track_id, tv.value);
        ui.push_edit(edit);
    }
}

/// 溝・塗り・0dB の目印・つまみ。`active` = ポインタが乗っている / ドラッグ中。
pub(super) fn draw(ui: &mut Ui<'_, AppData>, track_id: u32, band: Rect, frac: f32, active: bool, style: &ArrangementStyle) {
    const RADIUS: f32 = 2.0;
    let tip = band.w * frac;
    ui.panel(("arr_tvol_track", track_id), band, style.track_volume_band_track, RADIUS);
    if tip > 0.0 {
        ui.panel(("arr_tvol_fill", track_id), Rect { w: tip, ..band }, style.track_volume_band_fill, RADIUS);
    }
    // 0dB は帯の外へ 1px はみ出させ、塗りの上でも溝の上でも目盛りと読めるようにする。
    let zero_x = (band.x + band.w * FADER_SCALE.db_to_frac(0.0)).round();
    ui.panel(
        ("arr_tvol_zero", track_id),
        Rect { x: zero_x, y: band.y - 1.0, w: 1.0, h: band.h + 2.0 },
        style.track_volume_band_zero,
        0.0,
    );
    let w = if active { THUMB_W + 2.0 } else { THUMB_W };
    let thumb_x = (band.x + tip - w * 0.5).clamp(band.x, (band.x + band.w - w).max(band.x));
    let p = ui.palette();
    let (fill, border) = (if active { p.handle_active } else { p.handle }, p.inset_bg);
    ui.push_rect(RectCommand {
        rect: Rect { x: thumb_x, y: band.y - 1.0, w, h: band.h + 2.0 },
        fill,
        border,
        border_width: 1.0,
        radius: [RADIUS; 4],
        clip_rect: None,
    });
}

/// ドラッグ中だけ、つまみの上に出す dB の読み (`+0.0 dB`)。行の中に収める。
/// 名前や M/S/R に重なるので、行の他の物を全部描いた後に呼ぶ。
pub(super) fn draw_readout(ui: &mut Ui<'_, AppData>, row: Rect, band: Rect, frac: f32) {
    const FONT: f32 = 10.0;
    let db = frac_to_db(f64::from(frac));
    let text: Arc<str> = if db > SILENCE_DB {
        Arc::from(format!("{db:+.1} dB"))
    } else {
        Arc::from("-inf dB")
    };
    let w = ui.measure_text(&text, FONT) + 6.0;
    let h = FONT * 1.3 + 2.0;
    let tip_x = band.x + band.w * frac;
    let chip = Rect {
        x: (tip_x - w * 0.5).clamp(row.x, (row.x + row.w - w).max(row.x)),
        y: (band.y - h - 2.0).max(row.y),
        w,
        h,
    };
    let p = ui.palette();
    let (bg, fg) = (p.inset_bg, p.text);
    let border = p.border;
    ui.push_rect(RectCommand {
        rect: chip,
        fill: bg,
        border,
        border_width: 1.0,
        radius: [2.0; 4],
        clip_rect: Some(row),
    });
    ui.push_text(GlyphArea {
        text,
        left: chip.x + 3.0,
        top: chip.y + 1.0,
        font_size: FONT,
        line_height: FONT * 1.3,
        color: fg,
        clip_rect: Some(chip),
        ..GlyphArea::default()
    });
}
