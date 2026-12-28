//! エンベロープの図と、図の点の直接操作。
//!
//! 横は秒ではなく**つまみの値**に比例させる (1 ms〜10 秒の対数)。秒に比例させると短い Attack が掴めない。リリースの
//! 始まりは固定 = Decay を動かしてもリリースの形が横へ逃げない。
//!
//! 縦は、オペレーターが dB (底 = -60 dB)、フィルターが Cutoff を動かす割合。どちらも聞こえ方に比例する目盛なので、
//! 線の下がり方がそのまま音の下がり方に見える。振幅のまま描くと、-60 dB まで一定の速さで消えていく音の線が最初の
//! 1/3 で底まで落ち、Decay を 100 倍にしても図がほとんど変わらない。

use common::fm4::{self, ENVS, FILTER_ENV, OpParam};
use common::fm4_view::VoiceView;
use common::meter::{METER_DB_MIN, db_to_norm, linear_to_norm};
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
/// 目盛の数字の大きさ。
const SCALE_FONT: f32 = 8.0;

/// `from` から `to` へ近づく指数の、時間 `t` での大きさ (`t` = 1 で差が -60 dB)。
fn falling(from: f32, to: f32, t: f32) -> f32 {
    to + (from - to) * 10f32.powf(-3.0 * t)
}

/// エンベロープ `env` の値 (0..=100) ↔ 図の座標。描画と点の逆写像が同じ 1 つを通す。
#[derive(Debug, Clone, Copy)]
pub struct EnvAxes {
    inner: Rect,
    unit: f32,
    env: usize,
}

impl EnvAxes {
    #[must_use]
    pub fn new(rect: Rect, env: usize) -> Self {
        let inner =
            Rect { x: rect.x + MARGIN, y: rect.y + MARGIN, w: rect.w - 2.0 * MARGIN, h: rect.h - 2.0 * MARGIN };
        Self { inner, unit: inner.w / SPANS.iter().sum::<f32>(), env }
    }

    fn at_height(&self, height: f32) -> f32 {
        self.inner.y + self.inner.h * (1.0 - height)
    }

    /// 大きさ (0..=1) の縦の位置。
    fn y(&self, level: f32) -> f32 {
        self.at_height(if self.env == FILTER_ENV { level } else { linear_to_norm(level) })
    }

    /// [`Self::y`] の逆を、高さ (0..=1) から。
    fn level(&self, height: f32) -> f32 {
        if self.env == FILTER_ENV { height } else { common::dsp::db_to_amp(METER_DB_MIN * (1.0 - height)) }
    }

    fn bottom(&self) -> f32 {
        self.at_height(0.0)
    }

    fn release_x(&self) -> f32 {
        self.inner.x + self.unit * (SPANS[0] + SPANS[1] + SPANS[2] + SPANS[3])
    }

    /// 掴める点: ピーク (Attack) / 保持の始まり (Decay・Sustain) / 終わり (Release)。
    #[must_use]
    pub fn points(&self, [a, d, s, r]: [f32; 4]) -> [(f32, f32); 3] {
        let peak = self.inner.x + self.unit * SPANS[0] * a * 0.01;
        let hold = peak + self.unit * (SPANS[1] + SPANS[2] * d * 0.01);
        // Decay の時間が経った所の線の上。Sustain との差がまだ -60 dB 残っていて、小さな Sustain ではそれが見える。
        let held = self.y(falling(1.0, s * 0.01, 1.0));
        [(peak, self.y(1.0)), (hold, held), (self.release_x() + self.unit * SPANS[4] * r * 0.01, self.bottom())]
    }

    /// ボイスの図の上の位置 (途中で離した音は Sustain より高い所から落ちるので、リリースの線から外れる)。
    pub(super) fn voice(&self, values: [f32; 4], v: &VoiceView) -> (f32, f32) {
        let env = self.env;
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
        let held = self.level((self.bottom() - y) / self.inner.h);
        let rest = falling(1.0, 0.0, 1.0);
        ((held - rest) / (1.0 - rest) * 100.0).clamp(0.0, 100.0)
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
    let start = (axes.inner.x, axes.y(0.0));
    let mut line = vec![start];
    // Attack は振幅が時間に比例して上がる。
    flatten(|t| axes.y(t as f32), start, peak, &mut line);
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
    let axes = EnvAxes::new(rect, env);
    ui.panel(panel.wid("env_floor", env), Rect { y: axes.bottom(), h: 1.0, ..rect }, p.grid_line, 0.0);
    ui.panel(panel.wid("env_release", env), Rect { x: axes.release_x(), w: 1.0, ..rect }, p.grid_line, 0.0);
    if env != FILTER_ENV {
        for (db, label) in [(-20.0, "-20"), (-40.0, "-40 dB")] {
            let y = axes.at_height(db_to_norm(db));
            ui.panel(panel.wid("env_db", (env, label)), Rect { y, h: 1.0, ..rect }, p.grid_line, 0.0);
            let x = rect.x + rect.w - ui.measure_text(label, SCALE_FONT) - 3.0;
            ui.label_at(panel.wid("env_db_label", (env, label)), label, x, y - SCALE_FONT * 1.3, SCALE_FONT, p.text_dim);
        }
    }
    sound::draw_wave(app, ui, panel, rect, (!with_others && env < fm4::OPS).then_some(env));
    if with_others || env == fm4::FILTER_ENV {
        sound::draw_filter(app, ui, panel, rect);
    }
    // 切ってあるフィルターは薄く。
    let color = |env: usize, alpha: f32| env_color(app, env, if panel.env_in_use(env) { alpha } else { alpha * 0.35 });
    for other in (0..ENVS).filter(|&e| with_others && e != env && panel.env_in_use(e)) {
        let line = curve(&EnvAxes::new(rect, other), panel.envelope(other));
        stroke(ui, segments(&line, color(other, 0.35)), 1.0, rect);
    }
    let values = panel.envelope(env);
    let points = axes.points(values);
    // Release の時間は頂点から底までの長さ。Sustain から落ちる線は先に底へ着くので、頂点から落ちる線も薄く添える。
    let mut full = vec![(axes.release_x(), axes.y(1.0))];
    release(&axes, points[2].0, 1.0, &mut full);
    stroke(ui, segments(&full, color(env, 0.3)), 1.0, rect);
    stroke(ui, segments(&curve(&axes, values), color(env, 1.0)), 2.0, rect);
    if let Some(moved) = panel.modulated_envelope(app, env) {
        stroke(ui, segments(&curve(&axes, moved), p.modulation_live), 1.0, rect);
    }
    // ◉ (変調の待受) 中は値を動かさない (深さは下のつまみで付ける)。
    let drags =
        if app.cur.peph.armed_mod_source.is_some() { [false; 4] } else { draw_points(app, ui, panel, &axes, env, points, color(env, 1.0)) };
    sound::draw_dots(app, ui, panel, rect, env, with_others);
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
        for axes in [0, FILTER_ENV].map(|env| EnvAxes::new(Rect { x: 20.0, y: 300.0, w: 323.0, h: 88.0 }, env)) {
            for values in [[0.0, 0.0, 0.0, 0.0], [12.0, 86.0, 20.0, 60.0], [12.0, 86.0, 0.1, 60.0], [100.0, 100.0, 100.0, 100.0]] {
                let [peak, hold, end] = axes.points(values);
                let back = [axes.attack_at(peak.0), axes.decay_at(hold.0, peak.0), axes.sustain_at(hold.1), axes.release_at(end.0)];
                for (a, b) in values.iter().zip(back) {
                    assert!((a - b).abs() < 0.01, "{values:?} -> {back:?}");
                }
                assert!(hold.0 < axes.release_x() && end.0 >= axes.release_x() - 0.01);
            }
        }
    }
}
