//! 内蔵 Auto Filter の画面。
//!
//! | 場所 | 見せ方 |
//! |---|---|
//! | Rack の Par ([`draw_compact`]) | 図と主なつまみは常に出し、LFO とエンベロープはタブ、サイドチェインは折りたたみ |
//! | 本体窓の中に浮かぶ画面 ([`draw_large`]) | LFO・エンベロープ・サイドチェインまで一度に |
//!
//! つまみの値の住所・変調・録音・undo は `view::native_device::knob` が持つ。ここは配置と図だけ。

pub mod graph;
pub mod layout;

use std::hash::Hash;

use common::model::{
    AutoFilterParam as P, AutoFilterSettings, FilterKind, FilterSlope, LfoQuantize, LfoWave, NativeDevice, NativeParamId,
    NativeParams, RackPanelKey,
};
use daw_ui_core::{Edit, Ui, WidgetId};
use daw_ui_renderer::{Color, Rect};

use crate::app::{AppData, AppEvent, ParamSurface};
use crate::event_device::DeviceEvent;
use crate::event_native::NativeEdit;
use crate::handler::view_model::LiveParamScope;
use crate::view::disclosure::{RevealAxis, disclosure_glyph};
use crate::view::fm4::layout::{column, stacked_cell};
use crate::view::native_device::knob::{DIM_ALPHA, dim};
use crate::view::native_device::{NativeKnobSpec, ParamOwner, native_knob_with_value, wid};
use crate::view::track_inspector::band::sub_heading;
use crate::view::track_inspector::native_panel::layout::{HEAD, HEAD_FONT};
use crate::view::track_inspector::native_panel::switch_style;
use layout::{Block, COLUMNS, Sidechain};

const FONT: f32 = 10.0;

/// 1 フレームぶんの画面の文脈。
pub struct Panel<'a> {
    dev: &'a NativeDevice,
    /// レーンを重ねた値。
    live: AutoFilterSettings,
    owner: ParamOwner<'a>,
    scope: &'a LiveParamScope,
    surface: ParamSurface,
    bg: Color,
}

impl<'a> Panel<'a> {
    /// `dev` が Auto Filter でなければ `None`。
    pub fn new(
        app: &AppData,
        dev: &'a NativeDevice,
        owner: ParamOwner<'a>,
        scope: &'a LiveParamScope,
        surface: ParamSurface,
        bg: Color,
    ) -> Option<Self> {
        let NativeParams::AutoFilter(live) = app.live_native_device(scope, owner, dev).params else { return None };
        Some(Self { dev, live, owner, scope, surface, bg })
    }

    fn wid<K: Hash>(&self, part: &'static str, key: K) -> (ParamSurface, RackPanelKey, &'static str, K) {
        wid(self.surface, RackPanelKey::Device(self.dev.id), part, key)
    }

    /// 帯の `col` 列目に、見出しつきのつまみを置く。`idle` = いまは音に効かない。
    #[allow(clippy::too_many_arguments)]
    fn knob(&self, app: &AppData, ui: &mut Ui<'_, AppData>, band: Rect, col: usize, param: P, idle: bool, dragged: bool) {
        let cell = column(band, col, COLUMNS);
        self.heading(app, ui, cell, param);
        let (rect, value) = stacked_cell(Rect { y: cell.y + HEAD, ..cell });
        let spec = NativeKnobSpec {
            surface: self.surface,
            owner: self.owner,
            device: self.dev,
            param: NativeParamId::AutoFilter(param),
            rect,
            surface_bg: self.bg,
            dimmed: idle,
            external_drag: dragged,
            scope: self.scope,
        };
        native_knob_with_value(app, ui, &spec, value);
    }

    /// 欄の中央に置く見出し。
    fn heading(&self, app: &AppData, ui: &mut Ui<'_, AppData>, cell: Rect, param: P) {
        let label = param.label();
        let x = cell.x + (cell.w - ui.measure_text(label, HEAD_FONT)) * 0.5;
        ui.label_at(self.wid("heading", param), label, x, cell.y, HEAD_FONT, app.theme.core.text_dim);
    }

    /// 段階式の値を選ぶ欄。
    fn dropdown(&self, app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect, param: P, idle: bool) {
        let labels = param.step_labels().unwrap_or_default();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let now = self.live.param(param) as usize;
        let id = ("auto_filter_dropdown", app.cur.key, self.surface, self.dev.id, param);
        if let Some(i) = ui.dropdown_with_font(id, rect, labels, now, FONT)
            && i != now
        {
            ui.push_edit(self.write(param, i as f32));
        }
        if idle {
            dim(ui, rect, self.bg, 3.0, DIM_ALPHA);
        }
    }

    /// 押すたびに ON/OFF が替わるボタン。
    fn switch(&self, app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect, param: P) {
        let lit = self.live.param(param) >= 0.5;
        let edit = self.write(param, if lit { 0.0 } else { 1.0 });
        ui.toggle_button_at(self.wid("switch", param), param.label(), rect, lit, &switch_style(app), move |_| edit);
    }

    fn write(&self, param: P, value: f32) -> Edit<AppData> {
        let edit = NativeEdit::param(NativeParamId::AutoFilter(param), value);
        self.event(DeviceEvent::NativeEdit { device_id: self.dev.id, edit })
    }

    fn event(&self, event: DeviceEvent) -> Edit<AppData> {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Device(event)))
    }

    /// 種類 / 傾き / 回路 / HQ の行。
    fn draw_mode(&self, app: &AppData, ui: &mut Ui<'_, AppData>, row: Rect) {
        let l = layout::mode(row);
        self.dropdown(app, ui, l.kind, P::Kind, false);
        let slopes = self.live.kind.slopes();
        for (i, slope) in slopes.iter().enumerate() {
            let index = FilterSlope::ALL.iter().position(|s| s == slope).unwrap_or(0);
            let label = FilterSlope::LABELS[index].trim_end_matches(" dB");
            let lit = self.live.effective_slope() == *slope;
            // 選べる数に関わらず同じ幅で左から詰める。
            let edit = self.write(P::Slope, index as f32);
            ui.toggle_button_at(self.wid("slope", index), label, column(l.slopes, i, 4), lit, &switch_style(app), move |_| edit);
        }
        self.dropdown(app, ui, l.circuit, P::Circuit, !self.live.kind.uses_circuit());
        self.switch(app, ui, l.quality, P::HiQuality);
    }

    /// カットオフ / レゾナンス / Morph / Drive。`dragged` = 図の点で動かしている (横の値, 縦の値)。
    fn draw_filter(&self, app: &AppData, ui: &mut Ui<'_, AppData>, band: Rect, dragged: (bool, bool)) {
        let kind = self.live.kind;
        self.knob(app, ui, band, 0, kind.main_param(), false, dragged.0);
        self.knob(app, ui, band, 1, kind.second_param().unwrap_or(P::Res), kind == FilterKind::Resampling, dragged.1);
        self.knob(app, ui, band, 2, P::Morph, !kind.uses_morph(), false);
        self.knob(app, ui, band, 3, P::Drive, false, false);
    }

    fn draw_out(&self, app: &AppData, ui: &mut Ui<'_, AppData>, band: Rect) {
        let clip = column(band, 0, COLUMNS);
        self.switch(app, ui, centered(clip, HEAD + 3.0), P::Clip);
        self.knob(app, ui, band, 1, P::Output, false, false);
        self.knob(app, ui, band, 2, P::Mix, false, false);
    }

    fn draw_lfo(&self, app: &AppData, ui: &mut Ui<'_, AppData>, b: &Block) {
        let s = &self.live;
        let random = s.lfo_wave.is_random();
        for (i, (param, idle)) in
            [(P::LfoMode, false), (P::LfoWave, false), (P::LfoStereo, random), (P::LfoQuantize, false)].into_iter().enumerate()
        {
            let cell = column(b.fields, i, 4);
            self.heading(app, ui, Rect { y: b.heads_y, ..cell }, param);
            self.dropdown(app, ui, Rect { x: cell.x + 1.0, w: cell.w - 3.0, ..cell }, param, idle);
        }
        let shape = if s.lfo_wave == LfoWave::SampleHold { P::LfoSmooth } else { P::LfoMorph };
        let quantize = if s.lfo_quantize == LfoQuantize::SampleHold { P::LfoShRate } else { P::LfoSteps };
        let knobs = [
            (P::LfoAmt, false),
            (s.lfo_rate_param(), false),
            (shape, s.lfo_wave == LfoWave::Wander),
            (if s.lfo_spins() { P::LfoSpin } else { P::LfoPhase }, false),
            (P::LfoOffset, s.lfo_beats().is_none()),
            (quantize, s.lfo_quantize == LfoQuantize::None),
        ];
        for (col, (param, idle)) in knobs.into_iter().enumerate() {
            self.knob(app, ui, b.knobs, col, param, idle, false);
        }
    }

    fn draw_envelope(&self, app: &AppData, ui: &mut Ui<'_, AppData>, b: &Block) {
        for (col, param) in [P::EnvHold, P::EnvSh].into_iter().enumerate() {
            let cell = column(b.fields, col, COLUMNS);
            self.switch(app, ui, Rect { x: cell.x + 1.0, w: cell.w - 3.0, ..cell }, param);
        }
        for (col, param) in [P::EnvAmt, P::EnvAttack, P::EnvRelease, P::EnvShRate].into_iter().enumerate() {
            self.knob(app, ui, b.knobs, col, param, param == P::EnvShRate && !self.live.env_sh, false);
        }
    }

    fn draw_sidechain(&self, app: &AppData, ui: &mut Ui<'_, AppData>, l: &Sidechain) {
        let s = &self.live;
        let cell = |col: usize, span: f32| {
            let c = column(l.fields, col, COLUMNS);
            Rect { x: c.x + 1.0, w: c.w * span - 3.0, ..c }
        };
        self.switch(app, ui, cell(0, 1.0), P::ScFilter);
        self.dropdown(app, ui, cell(1, 2.0), P::ScKind, !s.sc_filter);
        self.switch(app, ui, cell(3, 1.0), P::ScMono);
        // 点灯 = 試聴中で、かつ効いている (OFF の device は素通しする)。
        let id = self.dev.id;
        let lit = app.cur.peph.sc_listen_device == Some(id) && !self.dev.bypassed;
        let edit = self.event(DeviceEvent::SetScListen { device_id: (!lit).then_some(id) });
        ui.toggle_button_at(self.wid("listen", ()), "Listen", cell(4, 1.0), lit, &switch_style(app), move |_| edit);
        let own = !self.wired();
        let knobs = [
            (P::ScGain, own),
            (P::ScMix, own),
            (P::ScFreq, !s.sc_filter),
            (P::ScQ, !s.sc_filter),
            (P::ScFilterGain, !s.sc_filter || !s.sc_kind.has_gain()),
        ];
        for (col, (param, idle)) in knobs.into_iter().enumerate() {
            self.knob(app, ui, l.knobs, col, param, idle, false);
        }
    }

    fn wired(&self) -> bool {
        self.dev.sidechain_input().is_some()
    }

    /// 検出に使う音の説明。
    fn source_note(&self) -> &'static str {
        if self.wired() { "外部の音で検出" } else { "自分の音で検出" }
    }

    fn section(&self, app: &AppData, ui: &mut Ui<'_, AppData>, r: Rect, label: &'static str, note: Option<&str>) {
        sub_heading(app, ui, self.wid("section", label), r.x, r.w, r.y, label, note);
    }
}

/// 列 `cell` の中央、上端から `dy` 下に置くボタン。
fn centered(cell: Rect, dy: f32) -> Rect {
    use crate::view::track_inspector::native_panel::layout::{SWITCH_H, SWITCH_W};
    Rect { x: cell.x + (cell.w - SWITCH_W) * 0.5, y: cell.y + dy, w: SWITCH_W, h: SWITCH_H }
}

/// Rack の Par (高さは [`layout::compact_height`])。戻り値 = 図の矩形。
pub fn draw_compact(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, rect: Rect) -> Rect {
    let l = layout::compact(rect);
    let id = panel.dev.id;
    let look = &app.cur.view.look;
    let dragged = graph::draw(app, ui, panel, l.graph);
    panel.draw_mode(app, ui, l.mode);
    panel.draw_filter(app, ui, l.filter, dragged);

    let envelope = look.auto_filter_envelope.contains(&id);
    for (i, label) in ["LFO", "Envelope"].into_iter().enumerate() {
        let show = i == 1;
        ui.toggle_button_at(panel.wid("tab", i), label, column(l.tabs, i, 2), show == envelope, &switch_style(app), move |_| {
            Edit::mutate(move |app: &mut AppData| {
                let tabs = &mut app.cur.view.look.auto_filter_envelope;
                if show { tabs.insert(id) } else { tabs.remove(&id) };
            })
        });
    }
    if envelope {
        panel.draw_envelope(app, ui, &l.block);
    } else {
        panel.draw_lfo(app, ui, &l.block);
    }

    panel.section(app, ui, l.out_heading, "OUT", None);
    panel.draw_out(app, ui, l.out);
    let open = look.auto_filter_sidechain.contains(&id);
    draw_sidechain_heading(app, ui, panel, l.sidechain_heading, open);
    if open {
        panel.draw_sidechain(app, ui, &l.sidechain);
    }
    l.graph
}

/// 押すとサイドチェインを開閉する見出し。
fn draw_sidechain_heading(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, r: Rect, open: bool) {
    let p = &app.theme.core;
    let id = panel.dev.id;
    let inside = !ui.has_open_popups() && ui.pointer().pos.is_some_and(|(x, y)| r.contains(x, y)) && ui.hovers(r);
    if ui.primary_click(WidgetId::ROOT.child(panel.wid("sidechain_fold", ())), inside).clicked {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            let folds = &mut app.cur.view.look.auto_filter_sidechain;
            if !folds.remove(&id) {
                folds.insert(id);
            }
        }));
    }
    let ink = if inside { p.text } else { p.text_dim };
    let y = r.y + 3.0;
    ui.label_at(panel.wid("sidechain_glyph", ()), disclosure_glyph(!open, RevealAxis::Block), r.x, y, FONT, ink);
    ui.label_at(panel.wid("sidechain_label", ()), "サイドチェイン", r.x + 14.0, y, FONT, ink);
    let note = panel.source_note();
    let w = ui.measure_text(note, FONT);
    ui.label_at(panel.wid("sidechain_note", ()), note, r.x + r.w - w, y, FONT, p.text_dim);
}

/// 浮かぶ画面の中身 (大きさは [`layout::large_size`])。
pub fn draw_large(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, rect: Rect) {
    let l = layout::large(rect);
    panel.draw_mode(app, ui, l.mode);
    let dragged = graph::draw(app, ui, panel, l.graph);
    panel.draw_filter(app, ui, l.filter, dragged);
    panel.draw_out(app, ui, l.out);
    panel.section(app, ui, l.lfo_heading, "LFO", None);
    panel.draw_lfo(app, ui, &l.lfo);
    panel.section(app, ui, l.envelope_heading, "ENVELOPE", None);
    panel.draw_envelope(app, ui, &l.envelope);
    panel.section(app, ui, l.sidechain_heading, "SIDECHAIN", Some(panel.source_note()));
    panel.draw_sidechain(app, ui, &l.sidechain);
}
