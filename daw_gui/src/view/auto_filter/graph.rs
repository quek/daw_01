//! フィルタの曲線 (+ 通った後の音のスペクトラム) と、掴んで動かす点。
//!
//! 曲線は音と同じ設計 (`common::dsp::auto_filter::Design`) から描く。LFO・エンベロープ・変調で動いている間は、
//! 動いた後の曲線を左右 1 本ずつ重ねる。

use common::dsp::amp_to_dbfs;
use common::dsp::auto_filter::Design;
use common::model::{AutoFilterParam, AutoFilterSettings, FilterKind, NativeParamId, NativeParams};
use daw_ui_core::{Edit, Ui, XyAxes};
use daw_ui_renderer::{Color, Rect};

use super::Panel;
use crate::app::{AppData, AppEvent};
use crate::event_device::DeviceEvent;
use crate::event_native::NativeEdit;
use crate::view::native_device::INACTIVE_ALPHA;
use crate::view::track_inspector::native_panel::handle_style;
use crate::view::native_device::curve::{CURVE_SR, CurveAxes, CurveLook, draw_backdrop, draw_line};

/// 点が端で隠れないように空ける幅。
const MARGIN: f32 = 7.0;

/// 図の点の座標系: 横 = LFO が動かす値、縦 = レゾナンス (か母音)。
#[derive(Clone, Copy)]
pub struct PointAxes {
    rect: Rect,
    main: AutoFilterParam,
    second: Option<AutoFilterParam>,
}

impl PointAxes {
    #[must_use]
    pub fn new(rect: Rect, kind: FilterKind) -> Self {
        Self { rect, main: kind.main_param(), second: kind.second_param() }
    }

    #[must_use]
    pub fn point(&self, s: &AutoFilterSettings) -> (f32, f32) {
        let r = self.rect;
        let norm = |p: AutoFilterParam| p.range().to_norm(f64::from(s.param(p))) as f32;
        let x = match self.main {
            AutoFilterParam::Freq => CurveAxes::filter().freq_to_x(r, s.param(self.main)),
            main => r.x + MARGIN + norm(main) * (r.w - 2.0 * MARGIN),
        };
        let y = self.second.map_or(0.5, norm);
        (x, r.y + r.h - MARGIN - y * (r.h - 2.0 * MARGIN))
    }

    #[must_use]
    pub fn main_at(&self, x: f32) -> f32 {
        let r = self.rect;
        match self.main {
            AutoFilterParam::Freq => CurveAxes::filter().x_to_freq(r, x),
            main => main.range().from_norm(f64::from((x - r.x - MARGIN) / (r.w - 2.0 * MARGIN))) as f32,
        }
    }

    #[must_use]
    pub fn second_at(&self, y: f32) -> f32 {
        let r = self.rect;
        let norm = (r.y + r.h - MARGIN - y) / (r.h - 2.0 * MARGIN);
        self.second.map_or(0.0, |p| p.range().from_norm(f64::from(norm)) as f32)
    }
}

/// `s` を `motion` だけ動かした曲線。
fn curve(ui: &mut Ui<'_, AppData>, rect: Rect, s: &AutoFilterSettings, motion: f32, color: Color, width: f32) {
    let design = Design::new(s, motion, CURVE_SR);
    // 山が等間隔に並ぶ Comb は、点が粗いと高域の山が欠ける。
    let points = if s.kind == FilterKind::Comb { rect.w * 2.0 } else { rect.w * 0.5 };
    let axes = CurveAxes::filter();
    draw_line(ui, rect, &axes, points as usize, color, width, |hz| {
        let db = amp_to_dbfs(design.magnitude(hz, CURVE_SR));
        if db < -axes.db_range { f32::NEG_INFINITY } else { db }
    });
}

/// 行の小さい曲線。
pub fn draw_mini(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect, s: &AutoFilterSettings) {
    curve(ui, rect, s, 0.0, app.theme.daw.strip_eq_curve, 1.0);
}

/// 図。戻り値 = 点で動かしている (横の値, 縦の値)。
pub(super) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, rect: Rect) -> (bool, bool) {
    let p = &app.theme.core;
    let active = !panel.dev.bypassed;
    let s = &panel.live;
    ui.panel(panel.wid("curve_well", ()), rect, p.inset_bg, 2.0);
    let look = CurveLook { active, spectrum_db: app.device_spectrum_db(panel.dev.id) };
    draw_backdrop(app, ui, rect, &CurveAxes::filter(), &look);
    let line = app.theme.daw.strip_eq_curve;
    curve(ui, rect, s, 0.0, if active { line } else { line.with_alpha(line.a * INACTIVE_ALPHA) }, 1.5);
    if active && let Some((moved, motion)) = panel.moved(app) {
        for (c, alpha) in [(1, 0.5), (0, 0.9)] {
            // 左右が同じ動きなら 1 本。
            if c == 1 && motion[0] == motion[1] {
                continue;
            }
            curve(ui, rect, &moved, motion[c], p.modulation_live.with_alpha(p.modulation_live.a * alpha), 1.0);
        }
    }
    // ◉ (変調の待受) 中は値を動かさない (深さは下のつまみで付ける)。
    if app.cur.peph.armed_mod_source.is_some() {
        return (false, false);
    }
    let axes = PointAxes::new(rect, s.kind);
    let device_id = panel.dev.id;
    let lock = if axes.second.is_some() { XyAxes::BOTH } else { XyAxes::HORIZONTAL };
    let style = handle_style(p, active);
    let from = axes.point(s);
    let resp = ui.xy_point_at(panel.wid("point", ()), rect, from, lock, false, &style, move |to| {
        let XyAxes { x, y } = XyAxes::moved(from, to);
        let main = x.then(|| (axes.main, axes.main_at(to.0)));
        let second = axes.second.filter(|_| y).map(|p| (p, axes.second_at(to.1)));
        let edits: Vec<_> = main.into_iter().chain(second).map(|(p, v)| (NativeParamId::AutoFilter(p), v)).collect();
        Edit::mutate(move |app: &mut AppData| {
            if !edits.is_empty() {
                app.handle_event(AppEvent::Device(DeviceEvent::NativeEdit { device_id, edit: NativeEdit::Params(edits) }));
            }
        })
    });
    (resp.moved.x, resp.moved.y)
}

impl Panel<'_> {
    /// 変調・LFO・エンベロープで動いた後の値と、左右のカットオフの動き。動いていなければ `None`。
    fn moved(&self, app: &AppData) -> Option<(AutoFilterSettings, [f32; 2])> {
        let s = &self.live;
        let mut params = NativeParams::AutoFilter(*s);
        let mut modulated = false;
        let shaping = [Some(s.kind.main_param()), s.kind.second_param(), Some(AutoFilterParam::Morph)];
        for p in shaping.into_iter().flatten() {
            let id = NativeParamId::AutoFilter(p);
            let target = common::model::AutomationTarget::NativeParam { device_id: self.dev.id, param: id };
            if let Some(v) = app.modulated_plain(self.owner, &target, f64::from(s.param(p))) {
                modulated |= params.set(id, v as f32);
            }
        }
        let motion = app.cur.transport.live.filter_motion(self.dev.id);
        let NativeParams::AutoFilter(moved) = params else { return None };
        (modulated || motion != [0.0; 2]).then_some((moved, motion))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 点の座標から値へ戻すと元の値になる (点を掴んだだけで値が動かない)。
    #[test]
    fn the_point_maps_back_to_the_values() {
        let rect = Rect { x: 20.0, y: 300.0, w: 328.0, h: 96.0 };
        for &kind in FilterKind::ALL {
            let s = AutoFilterSettings { kind, freq_hz: 440.0, dj_pct: -30.0, pitch_st: 7.0, res_pct: 35.0, formant_pct: 60.0, ..Default::default() };
            let axes = PointAxes::new(rect, kind);
            let at = axes.point(&s);
            let main = s.param(kind.main_param());
            assert!((axes.main_at(at.0) - main).abs() < main.abs() * 1e-3 + 1e-3, "{kind:?}");
            if let Some(p) = kind.second_param() {
                assert!((axes.second_at(at.1) - s.param(p)).abs() < 1e-2, "{kind:?}");
            }
        }
    }
}
