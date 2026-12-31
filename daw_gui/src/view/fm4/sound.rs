//! エンベロープの図に重ねる、音そのものの絵: 1 周期の波形・フィルターの曲線・ボイスごとの点。
//!
//! 音声は受け取らない。鳴っている音の値 (`common::fm4_view`) か、無音ならつまみの値から、発音部と同じ式で計算する。
//! エンベロープ (線 = 時間) と見分けが付くよう、波形は塗り、フィルターは塗りの上の細い線にする。

use common::fm4::{self, CARRIERS, FEEDBACK_TURNS, FILTER_TYPE, MOD_TURNS, MODULATORS, OPS, OpParam, PARAMS};
use common::fm4_view::Sound;
use common::meter::linear_to_norm;
use daw_ui_core::{Ui, polyline};
use daw_ui_renderer::{Color, LineSegment, Rect};

use super::algorithm::disc;
use super::envelope::{EnvAxes, stroke};
use super::{Panel, env_color};
use crate::app::AppData;
use crate::view::native_device::curve::sound_rate;

/// 波形 1 周期の点の数。
const POINTS: usize = 256;
/// 図の高さに収めるフィルターの倍率 [dB] (上端、下端)。
const FILTER_DB: (f32, f32) = (24.0, -36.0);

/// 1 周期 (鍵の高さ) の波形。
pub(super) struct Wave {
    /// オペレーターごとの出力 (-1..=1)。
    ops: [[f32; POINTS]; OPS],
    /// 音に出る波形 (フィルターを通す前)。
    mix: [f32; POINTS],
}

impl Wave {
    pub(super) fn of(s: &Sound) -> Self {
        let mut ops = [[0.0f32; POINTS]; OPS];
        for op in (0..OPS).rev().filter(|&op| s.amp[op] > 0.0) {
            let sources = MODULATORS[s.algorithm][op];
            let turns = |ops: &[[f32; POINTS]; OPS], i: usize| {
                let sum: f32 = (op + 1..OPS).filter(|m| sources & (1 << m) != 0).map(|m| ops[m][i]).sum();
                s.ratio[op] * i as f32 / POINTS as f32 + sum * MOD_TURNS
            };
            let sin = |turns: f32| (turns * std::f32::consts::TAU).sin() * s.amp[op];
            if op == OPS - 1 && s.feedback > 0.0 {
                // 自己変調は直前の 2 点の平均。鳴り始めの形を見せないよう、1 周期ぶん先に回しておく。
                let (mut y1, mut y2) = (0.0, 0.0);
                for lap in 0..2 {
                    for i in 0..POINTS {
                        let y = sin(turns(&ops, i) + s.ratio[op] * lap as f32 + (y1 + y2) * 0.5 * s.feedback * FEEDBACK_TURNS);
                        (y2, y1) = (y1, y);
                        ops[op][i] = y;
                    }
                }
            } else {
                for i in 0..POINTS {
                    ops[op][i] = sin(turns(&ops, i));
                }
            }
        }
        let carriers = CARRIERS[s.algorithm];
        let scale = fm4::carrier_gain(s.algorithm);
        let mix = std::array::from_fn(|i| {
            (0..OPS).filter(|op| carriers & (1 << op) != 0).map(|op| ops[op][i]).sum::<f32>() * scale
        });
        Self { ops, mix }
    }
}

/// つまみの値どおりに鳴らした音 (最も強く弾き、エンベロープが頂点のとき。鍵盤への追従は、弾く鍵が無いので含めない)。
pub(super) fn at_rest(values: &[f32; PARAMS]) -> Sound {
    let value = |id: u32| values[id as usize];
    let op = |op: usize, p: OpParam| value(fm4::op_param(op, p));
    let steep = value(fm4::FILTER_SLOPE) > 0.5;
    Sound {
        algorithm: super::algorithm_of(values),
        ratio: std::array::from_fn(|i| fm4::op_ratio(op(i, OpParam::Ratio), op(i, OpParam::Fine), op(i, OpParam::Detune))),
        amp: std::array::from_fn(|i| fm4::level_amp(op(i, OpParam::Level))),
        feedback: value(fm4::FEEDBACK) * 0.01,
        filter: (value(FILTER_TYPE).round() as usize).min(fm4::FILTER_TYPES.len() - 1),
        steep,
        cutoff: (value(fm4::FILTER_CUTOFF) + value(fm4::FILTER_ENV_AMOUNT)).clamp(0.0, 100.0),
        damping: fm4::filter_damping(steep, value(fm4::FILTER_RESO)),
    }
}

/// 波形 (`op` = そのオペレーターの出力、`None` = 音に出る波形)。
pub(super) fn draw_wave(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, well: Rect, op: Option<usize>) {
    let wave = op.map_or(&panel.wave.mix, |op| &panel.wave.ops[op]);
    let ink = op.map_or(app.theme.core.text, |op| env_color(app, op, 1.0));
    let (fill, line) = if panel.live.is_some() { (0.11, 0.36) } else { (0.06, 0.18) };
    let (mid, half) = (well.y + well.h * 0.5, well.h * 0.5 - 4.0);
    let step = well.w / POINTS as f32;
    let y = |i: usize| mid - half * wave[i.min(POINTS - 1)].clamp(-1.0, 1.0);
    let bars = (0..POINTS).map(|i| {
        let x = well.x + step * (i as f32 + 0.5);
        LineSegment { a: [x, mid], b: [x, y(i)], color: ink.with_alpha(fill) }
    });
    stroke(ui, bars, step, well);
    let outline: [_; POINTS + 1] = std::array::from_fn(|i| (well.x + step * i as f32, y(i)));
    stroke(ui, polyline::segments(&outline, ink.with_alpha(line)), 1.0, well);
}

/// フィルターの曲線 (横 = 20 Hz〜20 kHz の対数、縦 = dB)。切ってあれば描かない。
pub(super) fn draw_filter(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, well: Rect) {
    let s = &panel.sound;
    if s.filter == 0 {
        return;
    }
    let rate = sound_rate(app);
    let rate = rate * fm4::oversampling(rate) as f32;
    // 横の位置 → 音のフィルター (台形則) で見た高さ。高い所ほど詰まる。
    let warped = |t: f32| {
        let turns = fm4::cutoff_hz(f64::from(t) * 100.0) as f32 / rate;
        (std::f32::consts::PI * turns.min(fm4::CUTOFF_RATE_LIMIT)).tan()
    };
    let corner = s.cutoff * 0.01;
    let y = |t: f32| {
        let db = common::dsp::amp_to_db(fm4::filter_gain(s.filter, s.steep, s.damping, warped(t) / warped(corner)));
        well.y + well.h * ((FILTER_DB.0 - db) / (FILTER_DB.0 - FILTER_DB.1)).clamp(-0.1, 1.1)
    };
    let x = |t: f32| well.x + well.w * t;
    let mut line = vec![(well.x, y(0.0))];
    // 山の先 (折れ点) には必ず点を置く。
    for (from, to) in [(0.0, corner), (corner, 1.0)] {
        polyline::flatten(|u| y(from + (to - from) * u as f32), (x(from), y(from)), (x(to), y(to)), &mut line);
    }
    let color = env_color(app, fm4::FILTER_ENV, if panel.live.is_some() { 0.85 } else { 0.45 });
    stroke(ui, polyline::segments(&line, color), 1.0, well);
}

/// 鳴っているボイスの点。`with_others` なら、図に重ねたほかの行の点も小さく出す。
pub(super) fn draw_dots(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, axes: &EnvAxes, env: usize, with_others: bool) {
    let Some(live) = panel.live else { return };
    let mut row = |e: usize, r: f32, fill: Color, border: Color| {
        if !panel.env_in_use(e) {
            return;
        }
        let values = panel.modulated_envelope(app, e).unwrap_or_else(|| panel.envelope(e));
        for v in live.voices() {
            disc(ui, axes.voice(values, v, e), r, fill, border, 1.0);
        }
    };
    for other in (0..fm4::ENVS).filter(|&e| with_others && e != env) {
        let c = env_color(app, other, 0.8);
        row(other, 2.0, c, c);
    }
    row(env, 3.5, app.theme.core.text, env_color(app, env, 1.0));
}

/// オペレーター `op` のいまの強さ (0..=1)。鳴っていなければ `None`。
pub(super) fn strength(panel: &Panel<'_>, op: usize) -> Option<f32> {
    // 耳に近い目盛 (メーターと同じ、-60 dB で 0)。
    panel.live.map(|l| linear_to_norm(l.sound.amp[op]))
}

#[cfg(test)]
mod tests {
    use common::fm4_view::VoiceView;

    use super::*;

    fn sound() -> Sound {
        Sound { algorithm: 7, ratio: [1.0; OPS], amp: [1.0, 0.0, 0.0, 0.0], damping: 1.414, ..Sound::default() }
    }

    /// OP1 だけなら正弦波。OP2 を足すと形が変わる。振り切っても値は有限で、範囲に収まる。
    #[test]
    fn the_wave_follows_the_wiring() {
        let plain = Wave::of(&sound());
        assert!((plain.mix[POINTS / 4] - 0.5).abs() < 1e-3, "4 本の搬送の 1 本 = 1/√4");
        let fm = Wave::of(&Sound { algorithm: 4, amp: [1.0, 0.5, 0.0, 0.0], ..sound() });
        let i = POINTS / 8;
        let turns = 0.125 + 0.5 * (std::f32::consts::TAU * 0.125).sin() * MOD_TURNS;
        let expected = (turns * std::f32::consts::TAU).sin() / 2f32.sqrt();
        assert!((fm.mix[i] - expected).abs() < 1e-3, "{} / {expected}", fm.mix[i]);
        let loud = Wave::of(&Sound { algorithm: 4, amp: [1.0; OPS], feedback: 1.0, ratio: [32.0; OPS], ..sound() });
        assert!(loud.mix.iter().all(|v| v.is_finite() && v.abs() <= 1.5));
    }

    #[test]
    #[ignore = "計測 (合否なし)"]
    fn load() {
        let s = Sound { algorithm: 0, amp: [1.0; OPS], feedback: 0.5, ..sound() };
        let start = std::time::Instant::now();
        (0..10_000).for_each(|_| {
            std::hint::black_box(Wave::of(std::hint::black_box(&s)));
        });
        println!("波形 1 枚 {:.1} us", start.elapsed().as_secs_f64() * 100.0);
    }

    /// 点は attack / decay / 保持 / release で左から右へ、線の上を進む。押している間は離す位置まで進んで待つ。Decay の途中で
    /// 離した音も、リリースの線の始まりから進む。
    #[test]
    fn dots_move_rightwards_along_the_line() {
        let axes = EnvAxes::new(Rect { x: 0.0, y: 0.0, w: 323.0, h: 88.0 });
        let values = [40.0, 60.0, 50.0, 60.0];
        let v = |level: f32, attacking: u8, decayed: f32, from: Option<f32>| VoiceView {
            env: [level; fm4::ENVS],
            decayed: [decayed; fm4::ENVS],
            released_from: [from.unwrap_or(0.0); fm4::ENVS],
            attacking,
            released: from.is_some(),
        };
        let at = |v: VoiceView| axes.voice(values, &v, 0);
        let stages = [
            v(0.1, 1, 0.0, None), v(0.9, 1, 0.0, None), v(0.97, 0, 0.01, None), v(0.6, 0, 0.23, None),
            v(0.5005, 0, 1.0, None), v(0.5, 0, 1.2, None), v(0.5, 0, 4.0, None),
            v(0.7, 0, 0.2, Some(0.8)), v(0.1, 0, 0.2, Some(0.8)), v(0.0, 0, 0.2, Some(0.8)),
        ]
        .map(at);
        assert!(stages.windows(2).all(|w| w[0].0 < w[1].0), "{stages:?}");
        let [_, hold, end] = axes.points(values);
        assert!((stages[4].0 - hold.0).hypot(stages[4].1 - hold.1) < 0.1, "Decay の時間が経った点: {stages:?} / {hold:?}");
        // どの高さで離しても、押し続けて待っていた所から始まり、終わりの点で終わる。
        for from in [0.8, 0.5] {
            let start = at(v(from, 0, 0.2, Some(from)));
            assert!((start.0 - stages[6].0).hypot(start.1 - stages[6].1) < 0.1, "{from}: {start:?} / {stages:?}");
        }
        assert_eq!(stages[9].0, end.0);
        // どのつまみの値でも、止めた時間 (`shown_decay`) で離す位置まで着く。
        for (a, d) in (0..=100).flat_map(|a| (0..=100).map(move |d| (a as f32, d as f32))) {
            let shown = common::fm4_view::shown_decay(f32::INFINITY, fm4::env_seconds(d));
            let x = axes.voice([a, d, 50.0, 60.0], &v(0.5, 0, shown, None), 0).0;
            assert!((x - stages[6].0).abs() < 0.01, "Attack {a} / Decay {d}: {x}");
        }
    }
}
