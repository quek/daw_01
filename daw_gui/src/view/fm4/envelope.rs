//! エンベロープの図と、図の点の直接操作。
//!
//! 横は秒ではなく**つまみの値**に比例させる (1 ms〜10 秒の対数)。秒に比例させると短い Attack が掴めない。リリースの
//! 始まりは固定 = Decay を動かしてもリリースの形が横へ逃げない。
//!
//! 縦は振幅で、Sustain のつまみの値に比例する (50% がちょうど真ん中)。線の形は音と同じ: Attack は直線、
//! Decay / Release は -60 dB までの指数。

use common::fm4::{self, ENVS, OpParam};
use common::fm4_view::VoiceView;
use daw_ui_core::polyline::{flatten, segments};
use daw_ui_core::{Edit, Ui, XyAxes, XyPointStyle};
use daw_ui_renderer::{Color, LineBatch, LineSegment, Rect};

use super::{Panel, env_color, sound};
use crate::app::AppData;
use crate::view::native_device::plugin_param_event;

/// エンベロープの 4 つの値 (この順で `[f32; 4]` に並べる) と見出し。
pub const STAGES: [(OpParam, &str); 4] = [
    (OpParam::Attack, "Attack"),
    (OpParam::Decay, "Decay"),
    (OpParam::Sustain, "Sustain"),
    (OpParam::Release, "Release"),
];

/// 図の縁から線までの余白 (端の点の丸が欠けない)。
const MARGIN: f32 = 8.0;
/// 横幅の割り当て: Attack / (ピークと Decay の点の最小の間) / Decay / 保持の最小 / Release。
const SPANS: [f32; 5] = [80.0, 10.0, 100.0, 20.0, 97.0];
/// Sustain がこれを下回るとリリースの線が底に潰れて読めないので、上端から落ちる目安の線を添える。
const FLAT_SUSTAIN: f32 = 5.0;

/// `from` から `to` へ近づく指数の、時間 `t` での大きさ (`t` = 1 で差が -60 dB)。
fn falling(from: f32, to: f32, t: f32) -> f32 {
    to + (from - to) * 10f32.powf(-3.0 * t)
}

/// 値 (0..=100) ↔ 図の座標。描画と点の逆写像が同じ 1 つを通す。
#[derive(Debug, Clone, Copy)]
pub struct EnvAxes {
    inner: Rect,
    unit: f32,
}

impl EnvAxes {
    #[must_use]
    pub fn new(rect: Rect) -> Self {
        let inner =
            Rect { x: rect.x + MARGIN, y: rect.y + MARGIN, w: rect.w - 2.0 * MARGIN, h: rect.h - 2.0 * MARGIN };
        Self { inner, unit: inner.w / SPANS.iter().sum::<f32>() }
    }

    /// 大きさ (0..=1) の縦の位置。
    fn y(&self, level: f32) -> f32 {
        self.inner.y + self.inner.h * (1.0 - level)
    }

    fn bottom(&self) -> f32 {
        self.y(0.0)
    }

    fn release_x(&self) -> f32 {
        self.inner.x + self.unit * (SPANS[0] + SPANS[1] + SPANS[2] + SPANS[3])
    }

    /// 掴める点: ピーク (Attack) / 保持の始まり (Decay・Sustain) / 終わり (Release)。
    #[must_use]
    pub fn points(&self, [a, d, s, r]: [f32; 4]) -> [(f32, f32); 3] {
        let peak = self.inner.x + self.unit * SPANS[0] * a * 0.01;
        let hold = peak + self.unit * (SPANS[1] + SPANS[2] * d * 0.01);
        [(peak, self.y(1.0)), (hold, self.y(s * 0.01)), (self.release_x() + self.unit * SPANS[4] * r * 0.01, self.bottom())]
    }

    /// ボイスの、エンベロープ `env` の図の上の位置 (途中で離した音は Sustain より高い所から落ちるので、リリースの線から
    /// 外れる)。
    pub(super) fn voice(&self, values: [f32; 4], v: &VoiceView, env: usize) -> (f32, f32) {
        let level = v.env[env];
        let [peak, hold, end] = self.points(values);
        let (start, off) = (self.inner.x, self.release_x());
        // [`falling`] の逆: `from` から `to` への線を、いまの高さまで進んだ時間。
        let fallen = |from: f32, to: f32| {
            let left = (level - to) / (from - to);
            if from > to { (-left.max(f32::MIN_POSITIVE).log10() / 3.0).max(0.0) } else { f32::INFINITY }
        };
        let x = if v.released {
            off + (end.0 - off) * fallen(v.released_from[env], 0.0).min(1.0)
        } else if v.attacking & (1 << env) != 0 {
            start + (peak.0 - start) * level
        } else {
            (peak.0 + (hold.0 - peak.0) * fallen(1.0, values[2] * 0.01)).min(off)
        };
        (x, self.y(level))
    }

    /// 点ごとの可動範囲 (値の 0..=100 の幅。点が線から離れない)。
    fn reach(&self, i: usize, peak: f32) -> Rect {
        let (x, w) = match i {
            0 => (self.inner.x, SPANS[0]),
            1 => (peak + self.unit * SPANS[1], SPANS[2]),
            _ => (self.release_x(), SPANS[4]),
        };
        Rect { x, w: self.unit * w, ..self.inner }
    }

    fn attack_at(&self, x: f32) -> f32 {
        ((x - self.inner.x) / (self.unit * SPANS[0]) * 100.0).clamp(0.0, 100.0)
    }

    fn decay_at(&self, x: f32, peak: f32) -> f32 {
        (((x - peak) / self.unit - SPANS[1]) / SPANS[2] * 100.0).clamp(0.0, 100.0)
    }

    fn sustain_at(&self, y: f32) -> f32 {
        ((self.bottom() - y) / self.inner.h * 100.0).clamp(0.0, 100.0)
    }

    fn release_at(&self, x: f32) -> f32 {
        ((x - self.release_x()) / (self.unit * SPANS[4]) * 100.0).clamp(0.0, 100.0)
    }
}

/// 大きさ `from` で離した後の線を、離した点の積んである `line` に足す。
fn release(axes: &EnvAxes, end: f32, from: f32, line: &mut Vec<(f32, f32)>) {
    let y = |t: f32| axes.y(falling(from, 0.0, t));
    flatten(|t| y(t as f32), (axes.release_x(), y(0.0)), (end, y(1.0)), line);
}

fn curve(axes: &EnvAxes, values: [f32; 4]) -> Vec<(f32, f32)> {
    let [peak, hold, end] = axes.points(values);
    let off = axes.release_x();
    let mut line = vec![(axes.inner.x, axes.bottom()), peak];
    // Decay の時間が経っても、離すまで Sustain へ近づき続ける。
    let held = |x: f32| falling(1.0, values[2] * 0.01, (x - peak.0) / (hold.0 - peak.0));
    flatten(|t| axes.y(held(peak.0 + (off - peak.0) * t as f32)), peak, (off, axes.y(held(off))), &mut line);
    release(axes, end.0, held(off), &mut line);
    line
}

pub(super) fn stroke(ui: &mut Ui<'_, AppData>, segments: impl Iterator<Item = LineSegment>, width: f32, clip: Rect) {
    ui.push_lines(LineBatch { segments: segments.collect(), line_width_px: width, clip_rect: Some(clip) });
}

/// `env` (OP かフィルター) のエンベロープを、音の絵 ([`sound`]) に重ねて描き、点の操作を処理する。
///
/// `with_others` (Rack の Par) なら他の行も薄い線で後ろに重ね、音の絵は全部出す。そうでなければ (行ごとに図がある) その
/// 行の分だけ: OP はその OP の波形、フィルターは音に出る波形と曲線。
///
/// 戻り値 = このフレームに図の側で動かしている値 ([`STAGES`] 順、つまみのジェスチャーと 1 本に OR する)。
pub(super) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, rect: Rect, env: usize, with_others: bool) -> [bool; 4] {
    let p = &app.theme.core;
    ui.panel(panel.wid("env_well", env), rect, p.inset_bg, 3.0);
    let axes = EnvAxes::new(rect);
    ui.panel(panel.wid("env_floor", env), Rect { y: axes.bottom(), h: 1.0, ..rect }, p.grid_line, 0.0);
    ui.panel(panel.wid("env_release", env), Rect { x: axes.release_x(), w: 1.0, ..rect }, p.grid_line, 0.0);
    sound::draw_wave(app, ui, panel, rect, (!with_others && env < fm4::OPS).then_some(env));
    if with_others || env == fm4::FILTER_ENV {
        sound::draw_filter(app, ui, panel, rect);
    }
    // 切ってあるフィルターは薄く。
    let color = |env: usize, alpha: f32| env_color(app, env, if panel.env_in_use(env) { alpha } else { alpha * 0.35 });
    for other in (0..ENVS).filter(|&e| with_others && e != env && panel.env_in_use(e)) {
        stroke(ui, segments(&curve(&axes, panel.envelope(other)), color(other, 0.35)), 1.0, rect);
    }
    let values = panel.envelope(env);
    let points = axes.points(values);
    if values[2] < FLAT_SUSTAIN {
        let mut hint = vec![(axes.release_x(), axes.y(1.0))];
        release(&axes, points[2].0, 1.0, &mut hint);
        stroke(ui, segments(&hint, color(env, 0.3)), 1.0, rect);
    }
    stroke(ui, segments(&curve(&axes, values), color(env, 1.0)), 2.0, rect);
    if let Some(moved) = panel.modulated_envelope(app, env) {
        stroke(ui, segments(&curve(&axes, moved), p.modulation_live), 1.0, rect);
    }
    // ◉ (変調の待受) 中は値を動かさない (深さは下のつまみで付ける)。
    let drags =
        if app.cur.peph.armed_mod_source.is_some() { [false; 4] } else { draw_points(app, ui, panel, &axes, env, points, color(env, 1.0)) };
    sound::draw_dots(app, ui, panel, &axes, env, with_others);
    drags
}

/// 掴める点。戻り値は [`draw`] と同じ。
fn draw_points(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    panel: &Panel<'_>,
    &axes: &EnvAxes,
    env: usize,
    points: [(f32, f32); 3],
    fill: Color,
) -> [bool; 4] {
    let style = XyPointStyle { fill, ..XyPointStyle::from_palette(&app.theme.core) };
    let mut drags = [false; 4];
    let device_id = panel.device_id;
    let peak_x = points[0].0;
    for (i, (from, lock)) in points.into_iter().zip([XyAxes::HORIZONTAL, XyAxes::BOTH, XyAxes::HORIZONTAL]).enumerate() {
        let resp = ui.xy_point_at(panel.wid("env_point", (env, i)), axes.reach(i, peak_x), from, lock, false, &style, move |to| {
            let XyAxes { x: moved_x, y: moved_y } = XyAxes::moved(from, to);
            let edits = match i {
                0 => [moved_x.then(|| (OpParam::Attack, axes.attack_at(to.0))), None],
                1 => [
                    moved_x.then(|| (OpParam::Decay, axes.decay_at(to.0, peak_x))),
                    moved_y.then(|| (OpParam::Sustain, axes.sustain_at(to.1))),
                ],
                _ => [moved_x.then(|| (OpParam::Release, axes.release_at(to.0))), None],
            };
            Edit::mutate(move |app: &mut AppData| {
                for (param, value) in edits.into_iter().flatten() {
                    app.handle_event(plugin_param_event(device_id, fm4::env_param(env, param), value));
                }
            })
        });
        // 動いた軸の値だけを「掴んでいる」とみなす (横に動かしただけの Sustain を録音しない)。
        match i {
            0 => drags[0] = resp.moved.x,
            1 => (drags[1], drags[2]) = (resp.moved.x, resp.moved.y),
            _ => drags[3] = resp.moved.x,
        }
    }
    drags
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 点の座標から値へ戻すと元の値になる (点を掴んだだけで値が動かない)。
    #[test]
    fn points_map_back_to_the_values() {
        let axes = EnvAxes::new(Rect { x: 20.0, y: 300.0, w: 323.0, h: 88.0 });
        assert_eq!(axes.points([12.0, 86.0, 50.0, 60.0])[1].1, 344.0, "Sustain 50% は図の真ん中");
        for values in [[0.0, 0.0, 0.0, 0.0], [12.0, 86.0, 20.0, 60.0], [100.0, 100.0, 100.0, 100.0]] {
            let [peak, hold, end] = axes.points(values);
            let back = [axes.attack_at(peak.0), axes.decay_at(hold.0, peak.0), axes.sustain_at(hold.1), axes.release_at(end.0)];
            for (a, b) in values.iter().zip(back) {
                assert!((a - b).abs() < 0.01, "{values:?} -> {back:?}");
            }
            assert!(hold.0 < axes.release_x() && end.0 >= axes.release_x() - 0.01);
        }
    }
}
