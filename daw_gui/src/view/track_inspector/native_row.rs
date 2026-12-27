//! chain list の内蔵 device の行 (`名前 + 小表示 + [SC▾] [Par] [Mix] [x]`) とその直下の展開 (SC パネル /
//! Par)、および master の末尾 (「フェーダー後」の区切り + 固定の Limiter 行)
//! (Q3 / Q9 / Q10 / Q15、`docs/plan_rack_native_devices.md` §10.5)。
//!
//! 行のボタン列は右から plugin 行と同じ x に揃える。組み込みは × を出さず列だけ空ける (Q10: 組み込みと
//! 足した分は × の有無で見分ける)。ON/OFF のボタンは置かない (Q15: `Q` / 右クリック / 小表示の
//! ダブルクリック)。OFF の行は小表示を描かず、名前の直後に「オフ」の札を出す (r.md #158 仕様 10: 組み込みの
//! Comp / EQ は信号の流れを見せるためにいつも行があるので、灰色の小表示だと「使えない部品」に見える。札の位置は
//! plugin / Parallel の行と同じ規則 — 縦に並べてもガタつかない)。

use common::model::{
    GR_METER_RANGE_DB, MASTER_TRACK_ID, NativeDevice, NativeKind, NativeParams, RackPanelKey,
};
use daw_ui_core::{Edit, Ui, WidgetId};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, NativeRowEntry, ParamSurface};
use crate::event_device::DeviceEvent;
use crate::event_native::MasterLimiterEdit;
use crate::handler::bypass_target::BypassTarget;
use crate::view::auto_filter;
use crate::view::native_device::{
    CurveLook, EqCurveSource, LIMITER_GR_SEGMENTS, draw_eq_curve, draw_gr_horizontal, draw_gr_segments, wid,
};

use super::chain_list::{ROW_GAP, ROW_H, RowCtx, draw_row_bg, draw_row_name};
use super::layout::{ROW_NAME_X, expansion_inset, expansion_rect};
use super::mix_knob::MIX_COL_W;
use super::native_panel::{self, PanelCtx, layout};
use super::plugin_row::{draw_sidechain_panel, expansion_cols, expansion_rule};
use super::vocab;

/// ボタン列 (plugin 行と同じ寸法)。
const BTN_X_W: f32 = 26.0;
const BTN_PAR_W: f32 = 44.0;
const BTN_SC_W: f32 = 34.0;
const BTN_GAP: f32 = 2.0;
/// 小表示の幅 (Q9)、EQ カーブの高さ、GR バーの太さ。
const MINI_W: f32 = 80.0;
/// これより狭ければ小表示を描かない。
const MINI_MIN_W: f32 = 16.0;
const MINI_CURVE_H: f32 = 18.0;
const MINI_GR_H: f32 = 8.0;
/// 小表示とボタン列の間。
const MINI_GAP: f32 = 4.0;
/// master 末尾の「フェーダー後」の区切りの高さ。
const DIVIDER_H: f32 = 16.0;

/// 内蔵 device の行 (26px) を描く。
pub(super) fn draw_native_row(app: &AppData, ui: &mut Ui<'_, AppData>, ctx: &RowCtx<'_>, entry: &NativeRowEntry, row: Rect) {
    let p = &app.theme.core;
    let id = entry.device_id;
    let key = RackPanelKey::Device(id);
    let popup_open = ctx.popup_open;
    let btn_h = ROW_H - 4.0;
    let by = row.y + 2.0;
    let mut right = row.x + row.w - BTN_X_W;
    // [x] (足した分だけ。組み込みは列を空ける)。
    if !entry.builtin {
        ui.button_at(wid(ParamSurface::Rack, key, "remove", ()), "x", Rect { x: right, y: by, w: BTN_X_W, h: btn_h }, move || {
            Edit::mutate(move |app: &mut AppData| {
                if !popup_open {
                    app.handle_event(AppEvent::Device(DeviceEvent::RemoveDevices { device_ids: vec![id] }));
                }
            })
        });
    }
    // Mix の列 (r.md #151。ノブは chain list が描く)
    right -= MIX_COL_W;
    // [Par]
    right -= BTN_PAR_W + BTN_GAP;
    ui.button_at(wid(ParamSurface::Rack, key, "par", ()), "Par", Rect { x: right, y: by, w: BTN_PAR_W, h: btn_h }, move || {
        Edit::mutate(move |app: &mut AppData| {
            if !popup_open {
                app.handle_event(AppEvent::Device(DeviceEvent::ToggleRackPanel(key)));
            }
        })
    });
    // [GUI]: 本体窓の中に浮かぶ大きな画面 (内蔵シンセと同じ)。
    let has_window = app.own_window(id).is_some() && app.is_live_device(id);
    if has_window {
        right -= BTN_PAR_W + BTN_GAP;
        let r = Rect { x: right, y: by, w: BTN_PAR_W, h: btn_h };
        ui.toggle_button_at(wid(ParamSurface::Rack, key, "window", ()), "GUI", r, app.device_window_open(id), &ctx.keys_style, move |_| {
            Edit::mutate(move |app: &mut AppData| {
                if !popup_open {
                    app.handle_event(AppEvent::Device(DeviceEvent::ToggleDeviceWindow { device_id: id }));
                }
            })
        });
    }
    // [SC▾] (サイドチェインを受ける種類、Q19)。配線済みは ON 色。
    if entry.kind.accepts_sidechain() {
        right -= BTN_SC_W + BTN_GAP;
        let open = app.cur.peph.open_sidechain_panel == Some(id);
        let r = Rect { x: right, y: by, w: BTN_SC_W, h: btn_h };
        ui.toggle_button_at(wid(ParamSurface::Rack, key, "sc", ()), if open { "SC\u{25B4}" } else { "SC\u{25BE}" }, r, entry.sc_wired || open, &ctx.keys_style, move |_| {
            Edit::mutate(move |app: &mut AppData| {
                if !popup_open {
                    app.cur.peph.open_sidechain_panel = if app.cur.peph.open_sidechain_panel == Some(id) { None } else { Some(id) };
                }
            })
        });
    }
    // 名前 (「Comp」 / 「Comp 2」、OFF は text_dim — disabled の text_faint にはしない)。
    let name_x = row.x + ROW_NAME_X;
    // [GUI] のある行は狭いので、小表示は名前の残りに収める。
    let mini_w = if has_window {
        let name_w = ui.measure_text(&entry.name, ui.control_font_size()) + 12.0;
        (right - MINI_GAP - name_x - name_w).clamp(0.0, MINI_W)
    } else {
        MINI_W
    };
    right -= mini_w + MINI_GAP;
    // 小表示 (EQ 系と Auto Filter はミニカーブ、Comp 系は横 GR バー)。OFF の行は小表示を描かず、名前の直後に「オフ」の札
    // (plugin / Parallel の行と同じ位置)。ダブルクリックで ON/OFF (Q15): 小表示の位置と、OFF なら札の上。
    // 単クリックは drag_list の click (選択) に流す。
    let mini_hit = Rect { x: right, y: row.y + 2.0, w: mini_w, h: ROW_H - 4.0 };
    if !entry.bypassed && mini_w >= MINI_MIN_W {
        draw_mini(app, ui, ctx, entry, mini_hit);
    }
    let name_w = (right - 6.0 - name_x).max(1.0);
    let tag = draw_row_name(app, ui, wid(ParamSurface::Rack, key, "name", ()), &entry.name, name_x, row.y, name_w, p.text, entry.bypassed);
    if !popup_open && double_clicked(ui, mini_hit, tag) {
        let bypassed = !entry.bypassed;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::Device(DeviceEvent::SetDevicesBypassed { device_ids: vec![id], bypassed }));
        }));
    }
}

/// 小表示の位置か「オフ」の札の上でダブルクリックしたか (ON/OFF の切り替え、Q15)。
fn double_clicked(ui: &mut Ui<'_, AppData>, mini: Rect, tag: Option<Rect>) -> bool {
    let on_mini = ui.take_double_click_in_rect(mini).is_some();
    let on_tag = tag.is_some_and(|t| ui.take_double_click_in_rect(t).is_some());
    on_mini || on_tag
}

/// 行の小表示 (ON の行だけ — OFF の行は札なので、ここは常に「効いている」見た目で描く)。値はレーンを重ねた
/// live 値 (§12.2)。
fn draw_mini(app: &AppData, ui: &mut Ui<'_, AppData>, ctx: &RowCtx<'_>, entry: &NativeRowEntry, area: Rect) {
    let id = entry.device_id;
    let key = RackPanelKey::Device(id);
    match entry.kind {
        NativeKind::Eq | NativeKind::ToneEq => {
            let Some(dev) = row_native(app, ctx, id) else { return };
            let live = live_device(app, ctx, dev);
            let Some(src) = EqCurveSource::from_params(&live.params) else { return };
            let rect = Rect { y: area.y + (area.h - MINI_CURVE_H) * 0.5, h: MINI_CURVE_H, ..area };
            ui.panel(wid(ParamSurface::Rack, key, "mini_well", ()), rect, app.theme.core.inset_bg, 2.0);
            draw_eq_curve(app, ui, rect, &src, &CurveLook { active: true, spectrum_db: None });
        }
        NativeKind::Comp | NativeKind::BusComp => {
            let rect = Rect { y: area.y + (area.h - MINI_GR_H) * 0.5, h: MINI_GR_H, ..area };
            let gr = app.cur.transport.live.native_gr.get(id);
            draw_gr_horizontal(app, ui, wid(ParamSurface::Rack, key, "mini_gr", ()), rect, gr, true, GR_METER_RANGE_DB, None);
        }
        NativeKind::AutoFilter => {
            let Some(dev) = row_native(app, ctx, id) else { return };
            let NativeParams::AutoFilter(s) = live_device(app, ctx, dev).params else { return };
            let rect = Rect { y: area.y + (area.h - MINI_CURVE_H) * 0.5, h: MINI_CURVE_H, ..area };
            ui.panel(wid(ParamSurface::Rack, key, "mini_well", ()), rect, app.theme.core.inset_bg, 2.0);
            auto_filter::graph::draw_mini(app, ui, rect, &s);
        }
        // Reverb / Delay は行に小表示を持たない (名前と ON/OFF だけ)。
        NativeKind::Reverb | NativeKind::Delay => {}
    }
}

/// 行の device。行は表示中のチェーン (カーソルトラック) から組まれているので、全トラックの木を先頭から
/// 走査せず、そのチェーンの中だけを探す (行ごとに毎フレーム呼ばれる)。
fn row_native<'a>(app: &'a AppData, ctx: &RowCtx<'_>, id: u64) -> Option<&'a NativeDevice> {
    let chain = app.cur.song_doc.song().fx_chain_by_track_id(ctx.cursor_tid?)?;
    common::model::native_in(chain, id)
}

/// レーンを重ねた表示値 (持ち主の store が引けなければ Song の値)。
fn live_device(app: &AppData, ctx: &RowCtx<'_>, dev: &NativeDevice) -> NativeDevice {
    match ctx.owner {
        Some(owner) => app.live_native_device(ctx.scope, owner, dev),
        None => *dev,
    }
}

/// Par の高さ (Auto Filter だけは折りたたみで変わる)。
pub(super) fn panel_height(app: &AppData, entry: &NativeRowEntry) -> f32 {
    layout::panel_height(entry.kind, app.cur.view.look.auto_filter_sidechain.contains(&entry.device_id))
}

/// 内蔵 device の行の直下の展開 (SC パネル → Par)。
pub(super) fn draw_native_expansions(app: &AppData, ui: &mut Ui<'_, AppData>, ctx: &RowCtx<'_>, entry: &NativeRowEntry, content: Rect) {
    let id = entry.device_id;
    // 行の直下に先に積んだ展開の高さ (y は `layout::expansion_rect` の 1 本で決める、plugin 行と同じ)。
    let mut above = 0.0;
    if ctx.sc_open == Some(id) && ctx.sc_panel_h > 0.0 {
        let rect = expansion_rect(content, above, ctx.sc_panel_h);
        claim_expansion_press(ui, rect, ("sc", id), ctx.popup_open);
        draw_sidechain_panel(app, ui, id, ctx.sc_ports, &expansion_cols(ctx, rect), rect.y);
        above += ctx.sc_panel_h;
    }
    let key = RackPanelKey::Device(id);
    if !app.rack_panel_open(key) {
        return;
    }
    let Some(dev) = row_native(app, ctx, id) else { return };
    let Some(owner) = ctx.owner else { return };
    let full = expansion_rect(content, above, panel_height(app, entry));
    // スクロールで隠れている間は組み立てない (掴んだまま送っている間は、ジェスチャーを切らないよう描く)。
    if ui.current_clip_rect().is_some_and(|c| c.intersect(full).h <= 0.0) && ui.press_owner().is_none() {
        return;
    }
    let bg = draw_panel_bg(app, ui, key, full, ctx.popup_open);
    if above > 0.0 {
        // SC パネルの下に続く Par (plugin 行と同じ境目)。
        expansion_rule(app, ui, ("par", key), full);
    }
    let rect = expansion_inset(full);
    let live = app.live_native_device(ctx.scope, owner, dev);
    let panel = PanelCtx { dev, live, owner, scope: ctx.scope, rect, bg, eq_scopes: ctx.eq_scopes };
    native_panel::draw_native_panel(app, ui, &panel);
}

/// Par の面を塗り、余白の press を名乗る (`full` = 行幅いっぱいの展開。中身は `expansion_inset(full)`)。面は
/// 帯の本文と同じ `panel` (行の背景を Par にかけないので、見た目は「背景なし」と揃う) — 塗るのは、つまみの
/// リングのくり抜き色を行の hover に左右されない固定の面にするため。戻り値 = 面の色。
pub(super) fn draw_panel_bg(app: &AppData, ui: &mut Ui<'_, AppData>, key: RackPanelKey, full: Rect, popup_open: bool) -> daw_ui_renderer::Color {
    let bg = app.theme.core.panel;
    ui.panel(wid(ParamSurface::Rack, key, "panel_bg", ()), Rect { h: (full.h - 1.0).max(0.0), ..expansion_inset(full) }, bg, 2.0);
    claim_expansion_press(ui, full, ("par", key), popup_open);
    bg
}

/// 展開部の余白で押した press を名乗る (§10.5)。子 widget (つまみ / 点 / ボタン) は後から名乗るので
/// 子が勝ち、行の drag_list は次のフレームで session を捨てる — 行を掴めるのはヘッダ 26px だけになる
/// (余白を縦に動かしたら行が動く、を防ぐ)。
pub(super) fn claim_expansion_press(ui: &mut Ui<'_, AppData>, rect: Rect, key: impl std::hash::Hash, popup_open: bool) {
    let pointer = ui.pointer();
    if pointer.primary_just_pressed && !popup_open && pointer.pos.is_some_and(|(px, py)| rect.contains(px, py)) {
        ui.claim_press(WidgetId::ROOT.child((b"rack_expansion_bg", &key)));
    }
}

/// master の末尾 (drag_list の外): 「フェーダー後」の区切り → 固定の Limiter 行 (+ 開いていれば Par)。
/// 掴めず落とし先にもならないことが「drag_list の外に描く」で構造的に決まる (Q3)。
/// 戻り値 = (消費後の y、Limiter 行 (Par 込み) の上にカーソルがあれば `Q` の宛先)。
pub(super) fn draw_master_tail(app: &AppData, ui: &mut Ui<'_, AppData>, ctx: &RowCtx<'_>, x: f32, w: f32, mut y: f32) -> (f32, Option<BypassTarget>) {
    debug_assert_eq!(ctx.cursor_tid, Some(MASTER_TRACK_ID));
    let p = &app.theme.core;
    // ---- 区切り (入力は取らない) ----
    y += ROW_GAP;
    let label = vocab::POST_FADER;
    let font = 10.0;
    let tw = ui.measure_text(label, font);
    let mid = y + DIVIDER_H * 0.5;
    let gap = 6.0;
    let lx = x + (w - tw) * 0.5;
    ui.panel("rack_post_fader_rule_l", Rect { x, y: mid.floor(), w: (lx - gap - x).max(0.0), h: 1.0 }, p.border, 0.0);
    ui.panel("rack_post_fader_rule_r", Rect { x: lx + tw + gap, y: mid.floor(), w: (x + w - (lx + tw + gap)).max(0.0), h: 1.0 }, p.border, 0.0);
    ui.label_at("rack_post_fader_label", label, lx, mid - font * 0.6, font, p.text_dim);
    y += DIVIDER_H + ROW_GAP;

    // ---- Limiter 行 ----
    let key = RackPanelKey::MasterLimiter;
    let open = app.rack_panel_open(key);
    let par_h = if open { layout::limiter_panel_height() } else { 0.0 };
    let row = Rect { x, y, w, h: ROW_H + par_h };
    // Q の宛先は Par 込みの行全体、見た目の背景と hover は見出しだけ (chain list の行と同じ)。
    let hovered = ui.hovers(row);
    let head = Rect { h: ROW_H, ..row };
    draw_row_bg(ui, ("master_limiter", ()), head, false, ui.hovers(head), false, p);
    let on = app.cur.song_doc.song().master_limiter.on;
    let popup_open = ctx.popup_open;
    let btn_h = ROW_H - 4.0;
    let by = y + 2.0;
    let mut right = x + w - BTN_X_W; // × の列は空ける (組み込みと同じ見分け)
    right -= MIX_COL_W; // Mix の列も空ける (Limiter は Mix を持たない。Par の列を上の行と揃える)
    right -= BTN_PAR_W + BTN_GAP;
    ui.button_at(wid(ParamSurface::Rack, key, "par", ()), "Par", Rect { x: right, y: by, w: BTN_PAR_W, h: btn_h }, move || {
        Edit::mutate(move |app: &mut AppData| {
            if !popup_open {
                app.handle_event(AppEvent::Device(DeviceEvent::ToggleRackPanel(key)));
            }
        })
    });
    right -= MINI_W + MINI_GAP;
    let mini_hit = Rect { x: right, y: y + 2.0, w: MINI_W, h: ROW_H - 4.0 };
    if on {
        let seg = Rect { y: y + (ROW_H - MINI_GR_H) * 0.5, h: MINI_GR_H, ..mini_hit };
        draw_gr_segments(app, ui, wid(ParamSurface::Rack, key, "mini_gr", ()), seg, app.cur.transport.live.master_limiter_gr, true, LIMITER_GR_SEGMENTS);
    }
    // 名前と、OFF なら直後に札 (内蔵 device の行と同じ)。
    let name_x = x + ROW_NAME_X;
    let tag = draw_row_name(app, ui, wid(ParamSurface::Rack, key, "name", ()), "Limiter", name_x, y, (right - 6.0 - name_x).max(1.0), p.text, !on);
    if !popup_open && double_clicked(ui, mini_hit, tag) {
        ui.push_edit(limiter_on_edit(!on));
    }
    // 右クリックは「有効化 / 無効化」だけ (動かせず消せない)。
    let labels = [if on { "無効化" } else { "有効化" }];
    ui.context_menu_for(head, &labels, move |_, ui| {
        ui.push_edit(limiter_on_edit(!on));
    });
    if open {
        let full = Rect { x, y: y + ROW_H, w, h: par_h };
        let bg = draw_panel_bg(app, ui, key, full, popup_open);
        native_panel::draw_limiter_panel(app, ui, expansion_inset(full), bg, ctx.scope);
    }
    let hover = hovered.then_some(BypassTarget::MasterLimiter);
    (y + row.h, hover)
}

fn limiter_on_edit(on: bool) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::Device(DeviceEvent::MasterLimiterEdit(MasterLimiterEdit::On(on))));
    })
}
