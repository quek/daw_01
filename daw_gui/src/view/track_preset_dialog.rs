//! トラックプリセットの保存 / 一覧のダイアログ (`docs/plan_track_preset.md`)。`plugin_picker.rs` と同じ
//! `Ui::modal` + 検索欄 + `Ui::list_view` の構成。開閉は `ui_ephemeral.track_preset_dialog` が SSoT。

use daw_ui_core::{Edit, ListViewStyle, ModalStyle, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::event_track_preset::TrackPresetEvent as Ev;
use crate::state::track_preset::{BrowseDialog, RowAction, SaveDialog, TrackPresetDialog};
use crate::track_preset_store::PresetEntry;

const MODAL_ID: &str = "track_preset_dialog";
const PAD: f32 = 12.0;
const TITLE_H: f32 = 36.0;
const INPUT_H: f32 = 26.0;
const BUTTON_W: f32 = 76.0;
const GAP: f32 = 6.0;

fn send(ev: Ev) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::TrackPreset(ev)))
}

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let dialog = app.ui_ephemeral.track_preset_dialog.as_ref();
    let Some(dialog) = dialog else {
        if ui.is_modal_open(MODAL_ID) {
            ui.close_modal(MODAL_ID);
        }
        return;
    };
    if !ui.is_modal_open(MODAL_ID) {
        ui.open_modal(MODAL_ID);
    }
    let size = match dialog {
        TrackPresetDialog::Save(_) => (420.0, 150.0),
        TrackPresetDialog::Browse(_) => (600.0, 460.0),
    };
    let style = ModalStyle::from_palette(&app.theme.core);
    ui.modal(MODAL_ID, size, &style, Some(Box::new(|| send(Ev::Close))), |ui, panel| match dialog {
        TrackPresetDialog::Save(d) => save_body(app, ui, panel, d),
        TrackPresetDialog::Browse(d) => browse_body(app, ui, panel, d),
    });
}

fn save_body(app: &AppData, ui: &mut Ui<'_, AppData>, panel: Rect, d: &SaveDialog) {
    let p = &app.theme.core;
    let (x, w) = (panel.x + PAD, panel.w - PAD * 2.0);
    let title = format!("トラックをプリセットに保存 ({} トラック)", d.track_ids.len());
    ui.label_at("tp_save_title", &title, x, panel.y + PAD, 16.0, p.text);
    let input = Rect { x, y: panel.y + TITLE_H + GAP, w, h: INPUT_H };
    let resp = ui.text_input_at_focused("tp_save_name", input, &d.name, &ui.text_input_style(), |new| send(Ev::SetName(new)));
    if d.confirm_overwrite {
        ui.label_at("tp_save_exists", "同じ名前のプリセットがあります。上書きしますか？", x, input.y + INPUT_H + 8.0, 12.0, p.text);
    }
    let button_y = panel.y + panel.h - PAD - INPUT_H;
    let cancel = Rect { x: panel.x + panel.w - PAD - BUTTON_W, y: button_y, w: BUTTON_W, h: INPUT_H };
    let save = Rect { x: cancel.x - GAP - 100.0, w: 100.0, ..cancel };
    let label = if d.confirm_overwrite { "上書き保存" } else { "保存" };
    if ui.button_at_clicked("tp_save_ok", label, save) || resp.committed {
        ui.push_edit(send(Ev::ConfirmSave));
    }
    if ui.button_at_clicked("tp_save_cancel", "キャンセル", cancel) {
        ui.push_edit(send(Ev::Close));
    }
}

fn browse_body(app: &AppData, ui: &mut Ui<'_, AppData>, panel: Rect, d: &BrowseDialog) {
    let p = &app.theme.core;
    let (x, w) = (panel.x + PAD, panel.w - PAD * 2.0);
    ui.label_at("tp_title", "トラックプリセットを追加", x, panel.y + PAD, 16.0, p.text);
    let close = Rect { x: panel.x + panel.w - PAD - 32.0, y: panel.y + PAD - 2.0, w: 32.0, h: 24.0 };
    if ui.button_at_clicked("tp_close", "\u{2715}", close) {
        // x は行の改名 / 確認の途中でもダイアログごと閉じる (`Close` だけだと途中の操作をやめるだけ)。
        ui.push_edit(send(Ev::CancelRowAction));
        ui.push_edit(send(Ev::Close));
    }
    let visible = d.visible();
    let search = Rect { x, y: panel.y + TITLE_H + GAP, w, h: INPUT_H };
    // 改名の入力欄が出ている間は、検索欄は focus を取りに行かない (Enter / ↑↓ も改名のもの)。
    if matches!(d.row_action, Some(RowAction::Rename { .. })) {
        ui.label_at("tp_search_idle", &d.query, search.x + 8.0, search.y + 6.0, 13.0, p.text);
    } else {
        let resp = ui.text_input_at_focused("tp_search", search, &d.query, &ui.text_input_style(), |new| send(Ev::SetQuery(new)));
        if d.query.is_empty() {
            ui.label_at("tp_search_hint", "名前 / トラック名で検索", search.x + 8.0, search.y + 6.0, 13.0, p.text);
        }
        if resp.nav != 0 {
            ui.push_edit(send(Ev::MoveCursor(resp.nav)));
        }
        if resp.committed && let Some(entry) = visible.get(d.cursor) {
            ui.push_edit(send(Ev::Insert(entry.id)));
        }
    }
    let list_y = search.y + INPUT_H + GAP;
    let list = Rect { x, y: list_y, w, h: panel.y + panel.h - PAD - list_y };
    if visible.is_empty() {
        let msg = if d.presets.is_empty() {
            "まだありません。トラック名の右クリック →「トラックをプリセットに保存...」で保存できます"
        } else {
            "(該当するプリセットなし)"
        };
        ui.label_at("tp_empty", msg, list.x, list.y + 8.0, 12.0, p.text);
        return;
    }
    let style = ListViewStyle { row_height: 40.0, radius: 3.0, ..ListViewStyle::from_palette(p) };
    if d.reveal {
        super::reveal_row(ui, "tp_list", list, Some(d.cursor), &style, |app| {
            if let Some(TrackPresetDialog::Browse(d)) = &mut app.ui_ephemeral.track_preset_dialog {
                d.reveal = false;
            }
        });
    }
    let resp = ui.list_view("tp_list", list, &visible, Some(d.cursor), &style, |ui, entry, _, row, selected| {
        preset_row(app, ui, d, entry, row, selected);
    });
    if let Some(entry) = resp.clicked.and_then(|i| visible.get(i))
        && d.row_action.is_none()
    {
        ui.push_edit(send(Ev::Insert(entry.id)));
    }
}

/// 1 行を描く。右側に行の操作のボタンが 2 つ (行のほかの所のクリック = 追加)。
fn preset_row(app: &AppData, ui: &mut Ui<'_, AppData>, d: &BrowseDialog, entry: &PresetEntry, row: Rect, selected: bool) {
    let p = &app.theme.core;
    let ink = if selected { p.ink_on_accent() } else { p.text };
    let id = entry.id;
    let key = id.to_string();
    let right = Rect { x: row.x + row.w - GAP - BUTTON_W, y: row.y + 8.0, w: BUTTON_W, h: 24.0 };
    let left = Rect { x: right.x - GAP - BUTTON_W, ..right };
    let text_w = left.x - GAP - (row.x + 10.0);
    let text_at = |dy: f32| Rect { x: row.x + 10.0, y: row.y + dy, w: text_w, h: 18.0 };
    let (left_ev, right_ev) = match &d.row_action {
        Some(RowAction::Rename { id: at, name }) if *at == id => {
            let input = Rect { x: row.x + 6.0, y: row.y + 7.0, w: text_w, h: INPUT_H };
            let resp = ui.text_input_at_focused(("tp_rename", &key), input, name, &ui.text_input_style(), |new| send(Ev::SetRename(new)));
            if resp.committed {
                ui.push_edit(send(Ev::CommitRename));
            }
            (("決定", Ev::CommitRename), ("やめる", Ev::CancelRowAction))
        }
        Some(RowAction::ConfirmDelete(at)) if *at == id => {
            let ask = format!("「{}」を削除しますか？", entry.name);
            ui.label_at_clipped(("tp_ask", &key), &ask, text_at(12.0), 13.0, ink);
            (("削除", Ev::Delete(id)), ("やめる", Ev::CancelRowAction))
        }
        _ => {
            ui.label_at_clipped(("tp_name", &key), &entry.name, text_at(4.0), 13.0, ink);
            let tracks = format!("{} トラック: {}", entry.tracks.len(), entry.tracks.join(" / "));
            ui.label_at_clipped(("tp_tracks", &key), &tracks, text_at(22.0), 11.0, ink);
            (("名前変更", Ev::BeginRename(id)), ("削除...", Ev::AskDelete(id)))
        }
    };
    for (slot, rect, (label, ev)) in [(0, left, left_ev), (1, right, right_ev)] {
        if ui.button_at_clicked(("tp_row_button", &key, slot), label, rect) {
            ui.push_edit(send(ev));
        }
    }
}
