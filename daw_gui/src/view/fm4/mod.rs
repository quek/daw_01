//! 内蔵 FM シンセ (`builtin://daw_01.fm4`) の画面。
//!
//! | 場所 | 見せ方 |
//! |---|---|
//! | Rack の Par ([`draw_compact`]) | 4 OP とフィルターの主なつまみは常に出し、エンベロープは触った行の 1 本を大きく |
//! | 本体窓の中に浮かぶ画面 ([`window`]) | 4 OP とフィルターの全部のつまみとエンベロープを一度に |
//!
//! 値の住所・変調・録音・undo は内蔵 device と同じつまみの部品 (`view::native_device::knob`) が持つ。ここは配置と図だけ。

mod algorithm;
pub mod envelope;
pub mod layout;
pub mod preset;
mod sound;

use std::hash::Hash;
use std::rc::Rc;

use common::fm4::{self, ENVS, FILTER_ENV, OPS, OpParam, PARAMS};
use common::fm4_view::{Fm4View, Sound};
use common::model::{AutomationLane, AutomationTarget, RackPanelKey};
use daw_ui_core::{Edit, ToggleButtonStyle, Ui};
use daw_ui_renderer::{Color, Rect};

use crate::app::{AppData, ParamSurface, PluginParamsInspector};
use crate::handler::view_model::LiveParamScope;
use crate::view::native_device::{ParamOwner, PluginKnobSpec, plugin_knob_with_value, plugin_param_event, wid};
use crate::view::track_inspector::native_panel::layout::HEAD_FONT;
use layout::{column, side_cell, stacked_cell};

/// OP の行に並ぶ値と見出し。
pub const TONE: [(OpParam, &str); 5] = [
    (OpParam::Ratio, "Ratio"),
    (OpParam::Fine, "Fine"),
    (OpParam::Detune, "Detune"),
    (OpParam::Level, "Level"),
    (OpParam::Velocity, "Vel"),
];
/// フィルターの行に並ぶ値と見出し。
pub const FILTER: [(u32, &str); 5] = [
    (fm4::FILTER_CUTOFF, "Cutoff"),
    (fm4::FILTER_RESO, "Reso"),
    (fm4::FILTER_ENV_AMOUNT, "Env"),
    (fm4::FILTER_KEY, "Key"),
    (fm4::FILTER_VELOCITY, "Vel"),
];
const GLOBALS: [(u32, &str); 4] =
    [(fm4::ALGORITHM, "Algorithm"), (fm4::FEEDBACK, "Feedback"), (fm4::PITCH, "Pitch"), (fm4::VOLUME, "Volume")];

/// 1 フレームぶんの画面の文脈 (値は再生中ならオートメーションを重ねたもの)。
pub struct Panel<'a> {
    device_id: u64,
    surface: ParamSurface,
    owner: ParamOwner<'a>,
    params: Rc<PluginParamsInspector>,
    values: [f32; PARAMS],
    bg: Color,
    /// 鳴っている中身 (`None` = 鳴っていない)。
    live: Option<&'a Fm4View>,
    /// 図に出す音色: 最後に弾いた音、鳴っていなければつまみの値どおりの音。
    sound: Sound,
    wave: sound::Wave,
}

fn algorithm_of(values: &[f32; PARAMS]) -> usize {
    (values[fm4::ALGORITHM as usize].round() as usize).clamp(1, fm4::ALGORITHMS) - 1
}

impl<'a> Panel<'a> {
    /// 描く直前に作る (鳴っている中身を音の側に要求する)。消えた device は `None`。
    pub fn new(app: &'a AppData, device_id: u64, surface: ParamSurface, scope: &LiveParamScope, bg: Color) -> Option<Self> {
        let params = app.plugin_params_panel(device_id)?;
        let owner = ParamOwner::resolve(app.cur.song_doc.song(), params.track_id)?;
        let mut values = [0.0; PARAMS];
        for row in &params.params {
            *values.get_mut(row.id as usize)? = row.value_real as f32;
        }
        // 再生中に動いている値だけを重ねる (値を持つだけのレーンはカーブが無く、上の値のまま)。
        if app.cur.transport.is_playing {
            for lane in owner.lanes.iter().filter(|l| lane_moves(l)) {
                if let Some(id) = param_of(&lane.target, device_id) {
                    let row = params.params.get(id as usize)?;
                    let live = app.live_lane_value(scope, owner, &lane.target, row.value_real as f32);
                    values[id as usize] = if row.stepped { live.round() } else { live };
                }
            }
        }
        if let Some(bridge) = &app.ipc.shm.fm4_view {
            bridge.request(app.cur.key, device_id);
        }
        let live = app.cur.transport.live.fm4.iter().find(|(id, _)| *id == device_id).map(|(_, view)| view);
        let sound = live.map_or_else(|| sound::at_rest(&values), |view| view.sound);
        Some(Self { device_id, surface, owner, params, values, bg, live, sound, wave: sound::Wave::of(&sound) })
    }

    fn wid<K: Hash>(&self, part: &'static str, key: K) -> (ParamSurface, RackPanelKey, &'static str, K) {
        wid(self.surface, RackPanelKey::Device(self.device_id), part, key)
    }

    fn value(&self, id: u32) -> f32 {
        self.values[id as usize]
    }

    /// いま選ばれているアルゴリズム (0 始まり)。
    fn algorithm(&self) -> usize {
        algorithm_of(&self.values)
    }

    /// エンベロープが音に効くか (`false` = 切ってあるフィルター)。
    fn env_in_use(&self, env: usize) -> bool {
        env != FILTER_ENV || self.value(fm4::FILTER_TYPE) > 0.0
    }

    fn envelope(&self, env: usize) -> [f32; 4] {
        envelope::STAGES.map(|(p, _)| self.value(fm4::env_param(env, p)))
    }

    /// 変調を足したエンベロープ (どれも変調されていなければ `None`)。
    fn modulated_envelope(&self, app: &AppData, env: usize) -> Option<[f32; 4]> {
        let base = self.envelope(env);
        let moved: [Option<f64>; 4] = std::array::from_fn(|i| {
            app.modulated_plain(self.owner, &target(self.device_id, fm4::env_param(env, envelope::STAGES[i].0)), f64::from(base[i]))
        });
        moved.iter().any(Option::is_some).then(|| std::array::from_fn(|i| moved[i].map_or(base[i], |v| v as f32)))
    }

    /// 変調かオートメーションが効いているエンベロープ。
    fn moving_envelopes(&self) -> [bool; ENVS] {
        let routed = self.owner.routings.iter().filter(|r| r.enabled).map(|r| &r.target);
        let automated = self.owner.lanes.iter().filter(|l| lane_moves(l)).map(|l| &l.target);
        let mut moving = [false; ENVS];
        for (env, _) in routed.chain(automated).filter_map(|t| param_of(t, self.device_id)).filter_map(fm4::env_of) {
            moving[env] = true;
        }
        moving
    }

    fn knob(&self, app: &AppData, ui: &mut Ui<'_, AppData>, id: u32, (rect, value_rect): (Rect, Rect), bg: Color, external_drag: bool) {
        let Some(param) = self.params.params.get(id as usize) else { return };
        plugin_knob_with_value(
            app,
            ui,
            &PluginKnobSpec {
                surface: self.surface,
                owner: self.owner,
                device_id: self.device_id,
                param,
                plain: self.value(id),
                rect,
                value_rect,
                surface_bg: bg,
                external_drag,
            },
        );
    }

    /// つまみの右に見出しと数値欄を置いたセル。
    fn side(&self, app: &AppData, ui: &mut Ui<'_, AppData>, id: u32, name: &str, col: Rect, external_drag: bool) {
        let (knob, label, value) = side_cell(col);
        ui.label_at(self.wid("side_label", id), name, label.x, label.y, HEAD_FONT, app.theme.core.text_dim);
        self.knob(app, ui, id, (knob, value), self.bg, external_drag);
    }

    /// 列の中央に置く見出し (`row` = 同じ見出しを持つ行を分ける名前)。
    fn heading(&self, app: &AppData, ui: &mut Ui<'_, AppData>, (row, name): (&'static str, &'static str), col: Rect, y: f32) {
        let x = col.x + (col.w - ui.measure_text(name, HEAD_FONT)) * 0.5;
        ui.label_at(self.wid("heading", (row, name)), name, x, y, HEAD_FONT, app.theme.core.text_dim);
    }
}

/// `target` が `device_id` の param ならその id。
fn param_of(target: &AutomationTarget, device_id: u64) -> Option<u32> {
    match target {
        AutomationTarget::PluginParam { device_id: d, param_id, .. } if *d == device_id => Some(*param_id),
        _ => None,
    }
}

/// 値を持つだけでなく、カーブで動かすレーンか。
fn lane_moves(lane: &AutomationLane) -> bool {
    lane.enabled && !(lane.clips.is_empty() && lane.session_clips.is_empty())
}

/// OP / フィルターの色 (`alpha` 倍に薄める)。
fn env_color(app: &AppData, env: usize, alpha: f32) -> Color {
    let c = app.theme.daw.fm_env(env);
    c.with_alpha(c.a * alpha)
}

fn target(device_id: u64, param_id: u32) -> AutomationTarget {
    AutomationTarget::PluginParam { device_id, param_id, legacy_device_index: None }
}

/// 画面に出ていない値が動いている印。
fn hidden_mark(app: &AppData, ui: &mut Ui<'_, AppData>, at: (f32, f32)) {
    algorithm::node(ui, at, 2.0, app.theme.daw.automation_lane, true);
}

/// フィルターの種類の欄の id (`Ui::is_dropdown_open` にも渡す)。
pub(super) fn filter_type_id(app: &AppData, surface: ParamSurface, device_id: u64) -> impl Hash + use<> {
    ("fm4_filter_type", app.cur.key, surface, device_id)
}

/// フィルターの種類と傾き (行の左端の列 `col`) と、その上の行の名前。`mark` = 画面に出ていない値が動いている。
fn draw_filter_mode(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, col: Rect, mark: bool) {
    const FONT: f32 = 10.0;
    let (kind_rect, slope_rect) = layout::filter_mode(col);
    let y = col.y - layout::HEADING;
    ui.label_at(panel.wid("filter_name", ()), "Filter", kind_rect.x, y, HEAD_FONT, app.theme.core.text);
    if mark {
        hidden_mark(app, ui, (kind_rect.x + kind_rect.w - 4.0, y + layout::HEADING * 0.5));
    }
    let device_id = panel.device_id;
    let write = move |id: u32, value: f32| {
        Edit::mutate(move |app: &mut AppData| app.handle_event(plugin_param_event(device_id, id, value)))
    };
    let kind = panel.value(fm4::FILTER_TYPE).round() as usize;
    let id = filter_type_id(app, panel.surface, device_id);
    if let Some(i) = ui.dropdown_with_font(id, kind_rect, &fm4::FILTER_TYPES, kind, FONT)
        && i != kind
    {
        ui.push_edit(write(fm4::FILTER_TYPE, i as f32));
    }
    let steep = panel.value(fm4::FILTER_SLOPE) > 0.5;
    let style = ToggleButtonStyle { radius: 3.0, font_size: FONT, ..ToggleButtonStyle::from_palette(&app.theme.core) };
    let label = if steep { "24 dB" } else { "12 dB" };
    ui.toggle_button_at(panel.wid("filter_slope", ()), label, slope_rect, false, &style, move |_| {
        write(fm4::FILTER_SLOPE, if steep { 0.0 } else { 1.0 })
    });
}

/// Rack の Par (高さは [`layout::COMPACT_H`])。
pub fn draw_compact(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, rect: Rect) {
    let l = layout::compact(rect);
    preset::draw_bar(app, ui, panel, l.preset);
    let selected = app.fm4_selected_env(panel.device_id);
    algorithm::draw_picker(app, ui, panel, l.algorithms);
    for (i, (id, name)) in GLOBALS.into_iter().enumerate() {
        panel.side(app, ui, id, name, column(l.globals, i, GLOBALS.len()), false);
    }
    for (i, (_, name)) in TONE.into_iter().enumerate() {
        panel.heading(app, ui, ("", name), column(l.heads, i + 1, layout::OP_COLUMNS), l.heads.y);
    }
    let [r1, r2, r3, r4] = l.ops;
    let rows = [r1, r2, r3, r4, l.filter];
    select_pressed_row(app, ui, panel, &rows);
    let selected_bg = app.theme.core.panel_raised;
    ui.panel(panel.wid("op_selected", ()), rows[selected], selected_bg, 3.0);
    let mut marks = panel.moving_envelopes();
    marks[selected] = false;
    let [m1, m2, m3, m4, filter_mark] = marks;
    algorithm::draw_wiring(app, ui, panel, &l.ops, [m1, m2, m3, m4]);
    for (op, cells) in l.cells.into_iter().enumerate() {
        let bg = if op == selected { selected_bg } else { panel.bg };
        for (i, (param, _)) in TONE.into_iter().enumerate() {
            panel.knob(app, ui, fm4::op_param(op, param), stacked_cell(column(cells, i + 1, layout::OP_COLUMNS)), bg, false);
        }
    }
    let filter_bg = if selected == FILTER_ENV { selected_bg } else { panel.bg };
    draw_filter_mode(app, ui, panel, column(l.filter_cells, 0, layout::OP_COLUMNS), filter_mark);
    for (i, (id, name)) in FILTER.into_iter().enumerate() {
        let col = column(l.filter_cells, i + 1, layout::OP_COLUMNS);
        panel.heading(app, ui, ("filter", name), col, col.y - layout::HEADING);
        panel.knob(app, ui, id, stacked_cell(col), filter_bg, false);
    }
    let heading = ["OP1 ENVELOPE", "OP2 ENVELOPE", "OP3 ENVELOPE", "OP4 ENVELOPE", "FILTER ENVELOPE"][selected];
    let head = l.env_head;
    crate::view::track_inspector::band::sub_heading(app, ui, panel.wid("env_head", ()), head.x, head.w, head.y, heading, None);
    let drags = envelope::draw(app, ui, panel, l.envelope, selected, true);
    for (i, (param, name)) in envelope::STAGES.into_iter().enumerate() {
        panel.side(app, ui, fm4::env_param(selected, param), name, column(l.adsr, i, envelope::STAGES.len()), drags[i]);
    }
}

/// カーソルが `rect` の見えている部分の上か (スクロールで隠れた所は除く)。
fn pointer_over(ui: &Ui<'_, AppData>, rect: Rect) -> bool {
    ui.pointer().pos.is_some_and(|(x, y)| rect.contains(x, y) && ui.current_clip_rect().is_none_or(|c| c.contains(x, y)))
}

/// 行のどこを押しても (つまみや欄でも) その行のエンベロープを下に出す。
fn select_pressed_row(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, rows: &[Rect; ENVS]) {
    if !ui.pointer().primary_just_pressed || ui.has_open_popups() {
        return;
    }
    let Some(env) = rows.iter().position(|r| pointer_over(ui, *r)) else { return };
    let device_id = panel.device_id;
    if env != app.fm4_selected_env(device_id) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.cur.view.look.fm4_selected_env.insert(device_id, env);
        }));
    }
}

/// 浮かぶ画面の中身 (大きさは [`layout::LARGE_W`] × [`layout::LARGE_H`])。
pub fn draw_large(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, rect: Rect) {
    let l = layout::large(rect);
    preset::draw_bar(app, ui, panel, l.preset);
    algorithm::draw_picker(app, ui, panel, l.algorithms);
    for (i, (id, name)) in GLOBALS.into_iter().enumerate() {
        let col = column(l.globals, i, GLOBALS.len());
        panel.heading(app, ui, ("", name), col, l.globals_head_y);
        panel.knob(app, ui, id, stacked_cell(col), panel.bg, false);
    }
    for (i, (_, name)) in TONE.into_iter().enumerate() {
        panel.heading(app, ui, ("", name), column(l.ops[0].tone, i, TONE.len()), l.heads_y);
    }
    for (i, (_, name)) in envelope::STAGES.into_iter().enumerate() {
        panel.heading(app, ui, ("", name), column(l.ops[0].adsr, i, 4), l.heads_y);
    }
    let heads: [Rect; OPS] = std::array::from_fn(|op| l.ops[op].head);
    algorithm::draw_wiring(app, ui, panel, &heads, [false; OPS]);
    for (env, r) in l.ops.iter().chain([&l.filter]).enumerate() {
        ui.panel(panel.wid("op_rule", env), Rect { h: 1.0, ..r.row }, app.theme.core.border, 0.0);
        for i in 0..TONE.len() {
            let id = if env == FILTER_ENV { FILTER[i].0 } else { fm4::op_param(env, TONE[i].0) };
            panel.knob(app, ui, id, stacked_cell(column(r.tone, i, TONE.len())), panel.bg, false);
        }
        let drags = envelope::draw(app, ui, panel, r.envelope, env, false);
        for (i, (param, _)) in envelope::STAGES.into_iter().enumerate() {
            panel.knob(app, ui, fm4::env_param(env, param), stacked_cell(column(r.adsr, i, 4)), panel.bg, drags[i]);
        }
    }
    draw_filter_mode(app, ui, panel, l.filter.mode, false);
    for (i, (_, name)) in FILTER.into_iter().enumerate() {
        panel.heading(app, ui, ("filter", name), column(l.filter.tone, i, FILTER.len()), l.filter.tone.y - layout::HEADING);
    }
}
