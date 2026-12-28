//! 音色 (プリセット) の帯・一覧・保存の画面。処理は `handler::fm4_preset`、状態は `ProjectEphemeral::fm4_preset`。
//!
//! - 帯: `名前 ▾` `◀` `▶` `保存`。読み込んだ後につまみを動かすと名前の後ろに `*` が付く。
//! - 一覧: 帯の直下。音色を押しても閉じず、再生も shortcut も通る (`Ui::open_overlay`) ので、鳴らしながら聴き比べ
//!   られる。↑↓ で送る。閉じるのは外クリック / Esc。
//! - 自分の音色の改名 / 削除は、行の右クリック。

use common::fm4_presets::Category;
use daw_ui_core::widgets::button::ButtonTextAlign;
use daw_ui_core::widgets::toggle_button::ToggleButtonStyle;
use daw_ui_core::{Edit, ListViewStyle, ModalStyle, Ui, WidgetId};
use daw_ui_renderer::Rect;

use super::Panel;
use super::layout::preset_cells;
use crate::app::{AppData, AppEvent, ParamSurface};
use crate::event_device::DeviceEvent;
use crate::event_fm4_preset::Fm4PresetEvent as Ev;
use crate::state::fm4_preset::{Browser, Entry, PresetKey, SaveDialog, Tab};
use crate::state::track_preset::RowAction;

const OVERLAY_ID: &str = "fm4_preset_browser";
const SAVE_ID: &str = "fm4_preset_save";
const LIST_ID: &str = "fm4_preset_list";
const W: f32 = 400.0;
const H: f32 = 360.0;
const PAD: f32 = 8.0;
const TAB_W: f32 = 104.0;
const ROW_H: f32 = 24.0;
const FONT: f32 = 12.0;

fn send(ev: Ev) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Device(DeviceEvent::Fm4Preset(ev))))
}

/// パネルの一番上の帯。
pub(super) fn draw_bar(app: &AppData, ui: &mut Ui<'_, AppData>, panel: &Panel<'_>, rect: Rect) {
    let device_id = panel.device_id;
    let cells = preset_cells(rect);
    let (name, values) = app.loaded_fm4_preset(device_id);
    // つまみは 0..=1 の f32 を通して書くので、既定値へ戻しても末尾の桁がずれる。
    let differs = |(p, v): (&crate::app::PluginParamRow, &f32)| (p.value_real - f64::from(*v)).abs() > (p.max - p.min) * 1e-6;
    let edited = panel.params.params.iter().zip(values).any(differs);
    let label = format!("{name}{}", if edited { " *" } else { "" });
    if ui.button_at_clicked_sized_aligned(panel.wid("preset", 0), "", cells.name, FONT, ButtonTextAlign::Left) {
        ui.push_edit(send(Ev::Open { device_id, anchor: cells.name, surface: panel.surface }));
    }
    let ink = app.theme.core.text;
    let text = Rect { x: cells.name.x + 8.0, y: cells.name.y + 4.0, w: cells.name.w - 28.0, h: 16.0 };
    ui.label_at_clipped(panel.wid("preset_name", 0), &label, text, FONT, ink);
    ui.label_at(panel.wid("preset_arrow", 0), "▾", cells.name.x + cells.name.w - 16.0, text.y, FONT, ink);
    for (i, (label, rect, ev)) in [
        ("◀", cells.prev, Ev::Step { device_id, by: -1 }),
        ("▶", cells.next, Ev::Step { device_id, by: 1 }),
        ("保存", cells.save, Ev::Save { device_id }),
    ]
    .into_iter()
    .enumerate()
    {
        if ui.button_at_clicked_sized(panel.wid("preset_button", i), label, rect, FONT) {
            ui.push_edit(send(ev));
        }
    }
}

/// 一覧を開いている間の ↑↓ と、行の改名 / 削除の確認の途中の Enter / Delete。欄が focus を持っていれば欄が先に
/// 受け取る。root が shortcut を配る前に呼ぶ (選んだノートやクリップの編集に渡さない)。
pub fn take_keys(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let Some(b) = app.cur.peph.fm4_preset.browser.as_ref() else { return };
    if let Some(action) = &b.row_action {
        for name in ["delete", "daw.nudge_note_down", "daw.nudge_note_up"] {
            ui.take_shortcut_count(name);
        }
        if ui.take_shortcut(crate::view::shortcuts::ENTER) {
            ui.push_edit(send(match action {
                RowAction::Rename { .. } => Ev::CommitRename,
                RowAction::ConfirmDelete(id) => Ev::Delete(*id),
            }));
        }
        return;
    }
    let by = ui.take_shortcut_count("daw.nudge_note_down") as i32 - ui.take_shortcut_count("daw.nudge_note_up") as i32;
    if by != 0 {
        ui.push_edit(send(Ev::Move(by)));
    }
}

/// 一覧と保存の画面。root が毎フレーム呼ぶ (持ち主のパネルが消えても、ここで閉じる)。
pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>) {
    draw_browser(app, ui);
    draw_save(app, ui);
}

/// 一覧の矩形 (名前の欄の下。入らなければ左 / 上へ寄せる)。
#[must_use]
pub fn browser_rect(anchor: Rect, screen: (f32, f32)) -> Rect {
    let x = anchor.x.min(screen.0 - W - 4.0).max(0.0);
    let y = (anchor.y + anchor.h + 2.0).min(screen.1 - H - 4.0).max(0.0);
    Rect { x, y, w: W, h: H }
}

/// 一覧の中の配置。
pub struct BrowserLayout {
    pub search: Rect,
    pub tabs: Rect,
    pub list: Rect,
}

#[must_use]
pub fn browser_layout(rect: Rect) -> BrowserLayout {
    let search = Rect { x: rect.x + PAD, y: rect.y + PAD, w: rect.w - 2.0 * PAD, h: ROW_H };
    let y = search.y + ROW_H + PAD;
    let h = rect.y + rect.h - PAD - y;
    let list_x = rect.x + 2.0 * PAD + TAB_W;
    BrowserLayout {
        search,
        tabs: Rect { x: rect.x + PAD, y, w: TAB_W, h },
        list: Rect { x: list_x, y, w: rect.x + rect.w - PAD - list_x, h },
    }
}

/// 一覧の行の高さ (間を含む)。
pub const LIST_PITCH: f32 = ROW_H + 2.0;

fn draw_browser(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let browser = app.cur.peph.fm4_preset.browser.as_ref();
    let opener_shown = |b: &&Browser| b.surface != ParamSurface::DeviceWindow || app.device_window_open(b.device_id);
    let Some(b) = browser.filter(|b| app.is_fm4(b.device_id)).filter(opener_shown) else {
        if ui.is_overlay_open(OVERLAY_ID) {
            ui.close_overlay(OVERLAY_ID);
        }
        if browser.is_some() {
            ui.push_edit(send(Ev::Close));
        }
        return;
    };
    let screen = ui.screen();
    let rect = browser_rect(b.anchor, (screen.width as f32, screen.height as f32));
    if !ui.is_overlay_open(OVERLAY_ID) {
        ui.open_overlay(OVERLAY_ID);
    }
    ui.update_popup_anchor(("overlay", OVERLAY_ID), rect);
    ui.popup_layer(("overlay", OVERLAY_ID), |ui| {
        let p = &app.theme.core;
        ui.panel_with_border("fm4_preset_bg", rect, p.panel_raised, p.border, 1.0, 6.0);
        browser_body(app, ui, b, &browser_layout(rect));
    });
    if ui.take_shortcut("escape") {
        // 行の改名 / 削除の確認の途中なら、それだけをやめる。
        if b.row_action.is_some() {
            ui.push_edit(send(Ev::CancelRowAction));
        } else {
            ui.close_overlay(OVERLAY_ID);
        }
    }
    if !ui.is_overlay_open(OVERLAY_ID) {
        ui.push_edit(send(Ev::Close));
    }
}

fn browser_body(app: &AppData, ui: &mut Ui<'_, AppData>, b: &Browser, l: &BrowserLayout) {
    let p = &app.theme.core;
    // 検索欄は押すまで focus を取らない (Space の再生などをそのまま通す)。
    let resp = ui.text_input_at("fm4_preset_search", l.search, &b.query, &ui.text_input_style(), |new| send(Ev::SetQuery(new)));
    if b.query.is_empty() && !resp.focused {
        ui.label_at("fm4_preset_search_hint", "検索", l.search.x + 8.0, l.search.y + 5.0, FONT, p.text_dim);
    }
    let by = i32::from(resp.nav_down) - i32::from(resp.nav_up);
    if by != 0 {
        ui.push_edit(send(Ev::Move(by)));
    }
    let tabs = [Tab::All].into_iter().chain(Category::ALL.map(Tab::Category)).chain([Tab::Mine]);
    let style = ToggleButtonStyle { font_size: FONT, radius: 3.0, ..ToggleButtonStyle::from_palette(p) };
    for (i, tab) in tabs.enumerate() {
        let label = match tab {
            Tab::All => "すべて",
            Tab::Category(c) => c.label(),
            Tab::Mine => "自分の音",
        };
        let rect = Rect { y: l.tabs.y + i as f32 * LIST_PITCH, h: ROW_H, ..l.tabs };
        let _ = ui.toggle_button_at(("fm4_preset_tab", i), label, rect, b.tab == tab, &style, move |_| send(Ev::SetTab(tab)));
    }
    let visible = b.visible(&app.ui_prefs.fm4_presets);
    if visible.is_empty() {
        let msg = if b.tab == Tab::Mine && b.query.is_empty() { "まだありません。「保存」で追加できます" } else { "(該当する音色なし)" };
        ui.label_at("fm4_preset_empty", msg, l.list.x + 4.0, l.list.y + 5.0, FONT, p.text_dim);
        return;
    }
    let current = app.current_fm4_preset(b.device_id, &visible);
    let style = ListViewStyle { row_height: ROW_H, row_gap: LIST_PITCH - ROW_H, row_bg: p.panel_raised, ..ListViewStyle::from_palette(p) };
    if b.reveal {
        if let Some(i) = current {
            ui.reveal_list_row(LIST_ID, l.list, i, &style);
        }
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            if let Some(b) = &mut app.cur.peph.fm4_preset.browser {
                b.reveal = false;
            }
        }));
    }
    let mut acting = false;
    let resp = ui.list_view(LIST_ID, l.list, &visible, current, &style, |ui, entry, _, row, selected| {
        acting |= preset_row(app, ui, b, entry, row, selected);
    });
    if b.row_action.is_some() && !acting {
        ui.push_edit(send(Ev::CancelRowAction));
    }
    if let Some(entry) = resp.clicked.and_then(|i| visible.get(i))
        && b.row_action.is_none()
    {
        ui.push_edit(send(Ev::Load(entry.key)));
    }
}

/// 改名 / 削除の確認を続ける行なら `true` (外を押したら続けない)。
fn preset_row(app: &AppData, ui: &mut Ui<'_, AppData>, b: &Browser, entry: &Entry<'_>, row: Rect, selected: bool) -> bool {
    let p = &app.theme.core;
    let ink = if selected { p.ink_on_accent() } else { p.text };
    let wid = |part: &'static str| (part, entry.key);
    let text = Rect { x: row.x + 8.0, y: row.y + 4.0, w: row.w - 16.0, h: 16.0 };
    let PresetKey::User(id) = entry.key else {
        ui.label_at_clipped(wid("fm4_preset_row"), entry.name, text, FONT, ink);
        return false;
    };
    let ptr = ui.pointer();
    let pressed_outside = ptr.primary_just_pressed && !ptr.pos.is_some_and(|(x, y)| row.contains(x, y));
    let action_w = 48.0;
    let right = Rect { x: row.x + row.w - action_w - 2.0, y: row.y + 2.0, w: action_w, h: ROW_H - 4.0 };
    let left = Rect { x: right.x - action_w - 4.0, ..right };
    let (ok, cancel) = match &b.row_action {
        Some(RowAction::Rename { id: at, name }) if *at == id => {
            let input = Rect { x: row.x + 2.0, y: row.y + 1.0, w: left.x - row.x - 6.0, h: ROW_H - 2.0 };
            let input_id = wid("fm4_preset_rename");
            let resp = ui.text_input_at_focused(input_id, input, name, &ui.text_input_style(), |new| send(Ev::SetRename(new)));
            // 行の地を押しても欄が keyboard を持ち続ける (打った文字を shortcut にしない。`chord_popup` と同じ)。
            if !pressed_outside {
                ui.set_focus(WidgetId::ROOT.child((b"text_input", &input_id)));
            }
            if resp.committed {
                ui.push_edit(send(Ev::CommitRename));
            }
            (("決定", Ev::CommitRename), ("やめる", Ev::CancelRowAction))
        }
        Some(RowAction::ConfirmDelete(at)) if *at == id => {
            let ask = format!("削除: {}", entry.name);
            ui.label_at_clipped(wid("fm4_preset_ask"), &ask, Rect { w: left.x - text.x - 4.0, ..text }, FONT, ink);
            (("削除", Ev::Delete(id)), ("やめる", Ev::CancelRowAction))
        }
        _ => {
            ui.label_at_clipped(wid("fm4_preset_row"), entry.name, text, FONT, ink);
            ui.context_menu_for(row, &["名前を変更", "削除..."], move |i, ui| {
                ui.push_edit(send(if i == 0 { Ev::BeginRename(id) } else { Ev::AskDelete(id) }));
            });
            return false;
        }
    };
    for (slot, rect, (label, ev)) in [(0, left, ok), (1, right, cancel)] {
        if ui.button_at_clicked_sized(("fm4_preset_row_button", entry.key, slot), label, rect, 11.0) {
            ui.push_edit(send(ev));
        }
    }
    !pressed_outside
}

fn draw_save(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let Some(d) = app.cur.peph.fm4_preset.save.as_ref() else {
        if ui.is_modal_open(SAVE_ID) {
            ui.close_modal(SAVE_ID);
        }
        return;
    };
    if !ui.is_modal_open(SAVE_ID) {
        ui.open_modal(SAVE_ID);
    }
    let style = ModalStyle::from_palette(&app.theme.core);
    ui.modal(SAVE_ID, (440.0, 224.0), &style, Some(Box::new(|| send(Ev::CloseSave))), |ui, panel| save_body(app, ui, panel, d));
}

fn save_body(app: &AppData, ui: &mut Ui<'_, AppData>, panel: Rect, d: &SaveDialog) {
    let p = &app.theme.core;
    let (x, w) = (panel.x + 12.0, panel.w - 24.0);
    ui.label_at("fm4_save_title", "音色を保存", x, panel.y + 12.0, 16.0, p.text);
    let input = Rect { x, y: panel.y + 42.0, w, h: 26.0 };
    let resp = ui.text_input_at_focused("fm4_save_name", input, &d.name, &ui.text_input_style(), |new| send(Ev::SetName(new)));
    if d.name.is_empty() {
        ui.label_at("fm4_save_hint", "名前", input.x + 8.0, input.y + 6.0, 13.0, p.text_dim);
    }
    ui.label_at("fm4_save_category", "種類", x, input.y + 34.0, FONT, p.text_dim);
    let style = ToggleButtonStyle { font_size: FONT, radius: 3.0, ..ToggleButtonStyle::from_palette(p) };
    let chip_w = w / 5.0;
    for (i, c) in Category::ALL.into_iter().enumerate() {
        let rect = Rect {
            x: x + (i % 5) as f32 * chip_w,
            y: input.y + 52.0 + (i / 5) as f32 * 26.0,
            w: chip_w - 4.0,
            h: 22.0,
        };
        let _ = ui.toggle_button_at(("fm4_save_chip", i), c.label(), rect, d.category == c, &style, move |_| send(Ev::SetCategory(c)));
    }
    if d.confirm_overwrite {
        ui.label_at("fm4_save_exists", "同じ名前の音色があります。上書きしますか？", x, input.y + 110.0, FONT, p.text);
    }
    let cancel = Rect { x: x + w - 90.0, y: panel.y + panel.h - 38.0, w: 90.0, h: 26.0 };
    let ok = Rect { x: cancel.x - 106.0, w: 100.0, ..cancel };
    if ui.button_at_clicked("fm4_save_ok", if d.confirm_overwrite { "上書き保存" } else { "保存" }, ok) || resp.committed {
        ui.push_edit(send(Ev::ConfirmSave));
    }
    if ui.button_at_clicked("fm4_save_cancel", "キャンセル", cancel) {
        ui.push_edit(send(Ev::CloseSave));
    }
}
