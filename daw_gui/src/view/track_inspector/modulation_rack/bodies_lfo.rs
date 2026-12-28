//! LFO / ADSR 本体 (`bodies.rs` から分割、 不変条件 9)。 r.md #116 の LFO 追加行 (Shape / Jitter /
//! Smooth / Steps / Delay / Fade In) と r.md #117 の ADSR 本体。 共通のツマミ idiom
//! (`mod_param_field` / `mod_rate_full` / `mod_retrigger_toggle` / `preview_series`) は `bodies.rs`。

use common::model::ModParam;
use daw_ui_core::widgets::knob::KNOB_UNITS_PER_PX;
use daw_ui_core::{Edit, ScrubCurve, ScrubableNumberFormat, ScrubableNumberStyle, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, ModSourceRow};
use crate::view::track_inspector::scrub_style;

use super::bodies::{
    ModParamField, mod_param_field, mod_rate_full, mod_retrigger_toggle, preview_series, series_refs,
};
use super::preview::{MovedSource, Series, owner_track_voices};
use super::{MOD_CANVAS_H, ModBodyCtx, ROW_H, ROW_PITCH};

/// ADSR の 1 回分「押して (A + D + [`ADSR_PREVIEW_HOLD_SECS`]) 離す (R)」 (r.md #117)。時間は秒。
#[derive(Clone, Copy)]
struct AdsrPress {
    /// `[Attack ms, Decay ms, Sustain, Release ms]`。
    knobs: [f32; 4],
}

/// ADSR プレビューで sustain を見せる保持時間 (秒)。
const ADSR_PREVIEW_HOLD_SECS: f64 = 0.25;

impl AdsrPress {
    /// 離すまでの時間。
    fn gate(self) -> f64 {
        let [a, d, ..] = self.knobs;
        (f64::from(a.max(0.0)) + f64::from(d.max(0.0))) * 1e-3 + ADSR_PREVIEW_HOLD_SECS
    }

    /// 鳴り終わるまでの時間。
    fn total(self) -> f64 {
        self.gate() + f64::from(self.knobs[3].max(0.0)) * 1e-3
    }

    fn value(self, on: f64, released: Option<f64>) -> f32 {
        let [a, d, s, r] = self.knobs;
        common::modulators::adsr_env(a, d, s, r, on, released)
    }

    /// `width` 秒を `n+1` 点で。
    fn line(self, width: f64, n: usize) -> Vec<(f32, f32)> {
        (0..=n)
            .map(|i| {
                let f = i as f32 / n as f32;
                let t = f64::from(f) * width;
                (f, self.value(t, (t > self.gate()).then_some(t - self.gate())))
            })
            .collect()
    }

    /// r.md #117: ボイス 1 つのカーソル `(位置, 今の値)`。 押している間は A + D を進み sustain の保持区間の端で止まり、
    /// 離したら R 区間を進む。 値はそのボイスの実際の包絡。
    fn cursor(self, width: f64, secs: f64, v: common::audio_bridge::VoiceSnapshot) -> (f32, f32) {
        let on = secs - v.on_secs;
        let released = v.off_secs.map(|off| (secs - off).max(0.0));
        let x = released.map_or(on.min(self.gate()), |r| self.gate() + r);
        ((x / width).clamp(0.0, 1.0) as f32, self.value(on, released))
    }
}

/// ADSR のプレビュー `(線, 薄く重ねる設定のままの形, 鳴っているノートごとの点)`。
///
/// 変調かレーンがつまみを動かしているときも、時間窓にはしないで 1 回分の形のまま、いま効いている値で描く。ノートの値は
/// 「いまのつまみ × 押してからの時間」なので、点は線の上に乗る。
pub(super) fn adsr_preview(cx: &ModBodyCtx<'_>, sid: u32, c: &common::model::AdsrConfig) -> (Series, Vec<Series>, Vec<(f32, f32)>) {
    let still = AdsrPress { knobs: [c.attack_ms, c.decay_ms, c.sustain, c.release_ms] };
    let now = MovedSource::at_playhead(cx, sid).map(|moved| AdsrPress { knobs: moved.params().adsr() });
    let width = still.total().max(now.map_or(0.0, AdsrPress::total)).max(1e-3);
    let front = now.unwrap_or(still);
    let cursors = owner_track_voices(cx.app, sid, cx.secs).map(|v| front.cursor(width, cx.secs, v)).collect();
    (front.line(width, 160), now.map(|_| still.line(width, 160)).into_iter().collect(), cursors)
}

/// LFO 本体 (プレビュー / shape / rate / φ / Pulse width / retrigger)。
pub(super) fn draw_lfo_body(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    src: &ModSourceRow,
    c: &common::model::LfoConfig,
    mut y: f32,
) -> (f32, bool) {
    use crate::app::ModSourceEdit as E;
    let (sid, lx, p) = (src.id, cx.lx, &cx.app.theme.core);
    let mut drag = false;

    let (fg, ghosts, cursors) = preview_series(cx, src);
    ui.signal_preview(
        ("inspector_lfo_prev", sid),
        Rect { x: lx, y, w: cx.row_w, h: MOD_CANVAS_H },
        &fg,
        &series_refs(&ghosts),
        &cursors,
        cx.editor,
    );
    y += MOD_CANVAS_H + 4.0;

    // row A: shape + rate(+Hz)
    let shapes = ["Sin", "Tri", "SawU", "SawD", "Sqr", "Pulse"];
    let ssel = match c.shape {
        common::model::LfoShape::Sine => 0,
        common::model::LfoShape::Triangle => 1,
        common::model::LfoShape::SawUp => 2,
        common::model::LfoShape::SawDown => 3,
        common::model::LfoShape::Square => 4,
        common::model::LfoShape::Pulse { .. } => 5,
    };
    // Pulse の現 width を保持して shape 切替時に維持。
    let cur_width = if let common::model::LfoShape::Pulse { width } = c.shape { width } else { 0.5 };
    if let Some(pick) = ui.dropdown(
        ("inspector_lfo_shape", sid),
        Rect { x: lx, y, w: 56.0, h: ROW_H },
        &shapes,
        ssel,
    ) {
        let shape = match pick {
            0 => common::model::LfoShape::Sine,
            1 => common::model::LfoShape::Triangle,
            2 => common::model::LfoShape::SawUp,
            3 => common::model::LfoShape::SawDown,
            4 => common::model::LfoShape::Square,
            _ => common::model::LfoShape::Pulse { width: cur_width },
        };
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::EditModSource { id: sid, edit: E::LfoShape(shape) });
        }));
    }
    drag |= mod_rate_full(ui, cx, lx + 62.0, y, &c.rate, sid);
    y += ROW_PITCH;

    // row B: φ phase + (Pulse width) + retrig
    ui.label_at(("inspector_lfo_ph_lbl", sid), "\u{03c6}", lx, y + 4.0, 10.0, p.text);
    drag |= mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::LfoPhase,
            rect: Rect { x: lx + 12.0, y, w: 50.0, h: ROW_H },
            default_plain: 0.0,
            unit: "",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::EditModSource {
                        id: sid,
                        edit: E::LfoPhase(v as f32),
                    });
                })
            },
        },
    );
    let mut next_x = lx + 68.0;
    if matches!(c.shape, common::model::LfoShape::Pulse { .. }) {
        ui.label_at(("inspector_lfo_w_lbl", sid), "w", next_x, y + 4.0, 10.0, p.text);
        drag |= draw_lfo_width_field(ui, cx, sid, next_x + 12.0, y);
        next_x += 64.0;
    }
    mod_retrigger_toggle(ui, Rect { x: next_x, y, w: 56.0, h: ROW_H }, &c.retrigger, sid, cx.beat);
    y += ROW_PITCH;

    // row C (r.md #116): Shape / Jitter / Smooth — どれも変調先になるツマミ (`mod_param_field`)。
    let knobs = [
        LfoKnob { label_key: "inspector_lfo_shp_lbl", label: "Shp", param: ModParam::LfoShapeAmt, default_plain: 0.5, make: E::LfoShapeAmt },
        LfoKnob { label_key: "inspector_lfo_jit_lbl", label: "Jit", param: ModParam::LfoJitter, default_plain: 0.0, make: E::LfoJitter },
        LfoKnob { label_key: "inspector_lfo_smo_lbl", label: "Smo", param: ModParam::LfoSmooth, default_plain: 0.0, make: E::LfoSmooth },
    ];
    let mut x = lx;
    for k in knobs {
        ui.label_at((k.label_key, sid), k.label, x, y + 4.0, 10.0, p.text);
        let mk = k.make;
        drag |= mod_param_field(
            ui,
            cx,
            ModParamField {
                sid,
                param: k.param,
                rect: Rect { x: x + 22.0, y, w: 46.0, h: ROW_H },
                default_plain: k.default_plain,
                unit: "",
                on_change: &move |v| {
                    let edit = mk(v as f32);
                    Edit::mutate(move |app: &mut AppData| {
                        app.handle_event(AppEvent::EditModSource { id: sid, edit: edit.clone() });
                    })
                },
            },
        );
        x += 22.0 + 46.0 + 8.0;
    }
    y += ROW_PITCH;

    // row D (r.md #116): Steps (段数) / Delay / Fade In (拍) — 設定値 (変調先ではない)。
    ui.label_at(("inspector_lfo_steps_lbl", sid), "Steps", lx, y + 4.0, 10.0, p.text);
    drag |= lfo_plain_field(
        ui,
        cx,
        ("inspector_lfo_steps", sid),
        Rect { x: lx + 32.0, y, w: 36.0, h: ROW_H },
        f64::from(c.steps),
        STEPS_SCALE,
        &move |v| E::LfoSteps(v.round().clamp(0.0, 255.0) as u8),
    );
    ui.label_at(("inspector_lfo_dly_lbl", sid), "Dly", lx + 74.0, y + 4.0, 10.0, p.text);
    drag |= lfo_plain_field(
        ui,
        cx,
        ("inspector_lfo_delay", sid),
        Rect { x: lx + 96.0, y, w: 46.0, h: ROW_H },
        f64::from(c.delay_beats),
        BEATS_SCALE,
        &move |v| E::LfoDelay(v as f32),
    );
    ui.label_at(("inspector_lfo_fade_lbl", sid), "Fade", lx + 148.0, y + 4.0, 10.0, p.text);
    drag |= lfo_plain_field(
        ui,
        cx,
        ("inspector_lfo_fade", sid),
        Rect { x: lx + 174.0, y, w: 46.0, h: ROW_H },
        f64::from(c.fade_in_beats),
        BEATS_SCALE,
        &move |v| E::LfoFadeIn(v as f32),
    );
    (y + ROW_PITCH, drag)
}

/// r.md #117: ADSR 本体 (プレビュー + `A [ms] D [ms] S [0..1] R [ms]`、 全部変調先)。
/// retrigger 欄は無い (常にノート起点)。
pub(super) fn draw_adsr_body(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    src: &ModSourceRow,
    c: &common::model::AdsrConfig,
    mut y: f32,
) -> (f32, bool) {
    use crate::app::ModSourceEdit as E;
    let (sid, lx, p) = (src.id, cx.lx, &cx.app.theme.core);
    let mut drag = false;
    let (fg, ghosts, cursors) = adsr_preview(cx, sid, c);
    ui.signal_preview(
        ("inspector_adsr_prev", sid),
        Rect { x: lx, y, w: cx.row_w, h: MOD_CANVAS_H },
        &fg,
        &series_refs(&ghosts),
        &cursors,
        cx.editor,
    );
    y += MOD_CANVAS_H + 4.0;
    let knobs = [
        LfoKnob { label_key: "inspector_adsr_a_lbl", label: "A", param: ModParam::AdsrAttack, default_plain: 10.0, make: E::AdsrAttack },
        LfoKnob { label_key: "inspector_adsr_d_lbl", label: "D", param: ModParam::AdsrDecay, default_plain: 200.0, make: E::AdsrDecay },
        LfoKnob { label_key: "inspector_adsr_s_lbl", label: "S", param: ModParam::AdsrSustain, default_plain: 0.7, make: E::AdsrSustain },
        LfoKnob { label_key: "inspector_adsr_r_lbl", label: "R", param: ModParam::AdsrRelease, default_plain: 300.0, make: E::AdsrRelease },
    ];
    let mut x = lx;
    for k in knobs {
        ui.label_at((k.label_key, sid), k.label, x, y + 4.0, 10.0, p.text);
        let mk = k.make;
        let unit = if k.param == ModParam::AdsrSustain { "" } else { "ms" };
        drag |= mod_param_field(
            ui,
            cx,
            ModParamField {
                sid,
                param: k.param,
                rect: Rect { x: x + 10.0, y, w: 46.0, h: ROW_H },
                default_plain: k.default_plain,
                unit,
                on_change: &move |v| {
                    let edit = mk(v as f32);
                    Edit::mutate(move |app: &mut AppData| {
                        app.handle_event(AppEvent::EditModSource { id: sid, edit: edit.clone() });
                    })
                },
            },
        );
        x += 10.0 + 46.0 + 6.0;
    }
    (y + ROW_PITCH, drag)
}

/// r.md #116: LFO 本体の行 C のツマミ 1 本 (Shape / Jitter / Smooth) の記述。
struct LfoKnob {
    label_key: &'static str,
    label: &'static str,
    param: ModParam,
    default_plain: f64,
    make: fn(f32) -> crate::app::ModSourceEdit,
}

/// 設定値の欄の書式と目盛。
#[derive(Clone, Copy)]
struct FieldScale {
    format: ScrubableNumberFormat,
    curve: ScrubCurve,
    range: (f64, f64),
    sensitivity: f32,
}

const STEPS_SCALE: FieldScale = FieldScale {
    format: ScrubableNumberFormat::Integer,
    curve: ScrubCurve::Linear,
    range: (0.0, common::model::LFO_STEPS_MAX as f64),
    sensitivity: 0.05,
};

/// Delay / Fade In の拍。短い所ほど細かく動く。左へ引き切ると 0 (無し)。
const BEATS_SCALE: FieldScale = FieldScale {
    format: ScrubableNumberFormat::SignificantZeroLabeled { digits: 3, zero: "0" },
    curve: ScrubCurve::Log,
    range: (1.0 / 64.0, common::model::LFO_TIME_BEATS_MAX as f64),
    sensitivity: KNOB_UNITS_PER_PX,
};

/// r.md #116: LFO の **変調先にならない** 設定値の欄 (Steps / Delay / Fade In、 既定は 0)。 undo bracket は
/// 呼び側の `any_mod_drag` (`ScrubGesture::ModRack`) に乗せる。 戻り値 = ドラッグ / 入力中か。
fn lfo_plain_field(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    id: (&'static str, u32),
    rect: Rect,
    value: f64,
    scale: FieldScale,
    make: &dyn Fn(f64) -> crate::app::ModSourceEdit,
) -> bool {
    let sid = id.1;
    let style = ScrubableNumberStyle {
        range: Some(scale.range),
        curve: scale.curve,
        sensitivity: scale.sensitivity,
        ..scrub_style(&cx.app.theme)
    };
    let resp = ui.scrubable_number_at(
        id,
        rect,
        value,
        0.0,
        scale.format,
        &style,
        move |v| {
            let edit = make(v);
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::EditModSource { id: sid, edit: edit.clone() });
            })
        },
        None,
        None,
    );
    resp.dragging || resp.editing_text
}

/// Pulse の duty (`w`) 欄。 **`draw_lfo_body` の `if` の中に置かない** — 閉包 + 構造体
/// リテラルが重なってインデントが 7 段に届き、 1 関数 6 段の budget を割る (不変条件 9)。
fn draw_lfo_width_field(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    sid: u32,
    x: f32,
    y: f32,
) -> bool {
    use crate::app::ModSourceEdit as E;
    mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::LfoPulseWidth,
            rect: Rect { x, y, w: 46.0, h: ROW_H },
            default_plain: 0.5,
            unit: "",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::EditModSource {
                        id: sid,
                        edit: E::LfoShape(common::model::LfoShape::Pulse { width: v as f32 }),
                    });
                })
            },
        },
    )
}

