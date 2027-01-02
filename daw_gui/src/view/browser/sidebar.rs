//! ブラウザの左の欄: コレクション / ライブラリ / 場所。

use std::path::Path;

use daw_ui_core::{Ui, WidgetId, text_input_wid};
use daw_ui_renderer::{Color, Rect};

use super::{FONT, MenuItem, collection_color, edit, remove_place, send};
use crate::app::AppData;
use crate::browser_index::place_name;
use crate::browser_rows::DEVICE_CATEGORIES;
use crate::event_browser::BrowserEvent as Ev;
use crate::state::browser::{Label, PlaceIndex};

pub const ROW_H: f32 = 20.0;
const HEADING_H: f32 = 22.0;
const RENAME_ID: &str = "browser_collection_name";

enum Entry {
    Heading(&'static str),
    Label(Label),
    AddPlace,
}

impl Entry {
    fn height(&self) -> f32 {
        if matches!(self, Self::Heading(_)) { HEADING_H } else { ROW_H }
    }
}

fn entries(app: &AppData) -> Vec<Entry> {
    let collections = (0u8..).zip(&app.ui_prefs.browser.collections).map(|(n, _)| Label::Collection(n));
    let library = [Label::All]
        .into_iter()
        .chain(DEVICE_CATEGORIES.map(Label::Devices))
        .chain([Label::Presets, Label::Samples, Label::Midi, Label::Visuals, Label::ThisProject]);
    let places = app.ui_prefs.browser.places.iter().cloned().map(Label::Place);
    let mut out = vec![Entry::Heading("コレクション")];
    out.extend(collections.map(Entry::Label));
    out.push(Entry::Heading("ライブラリ"));
    out.extend(library.map(Entry::Label));
    out.push(Entry::Heading("場所"));
    out.extend(places.map(Entry::Label));
    out.push(Entry::AddPlace);
    out
}

pub(super) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    let p = &app.theme.core;
    ui.panel("browser_sidebar_bg", rect, p.header, 0.0);
    let entries = entries(app);
    let content_h = entries.iter().map(Entry::height).sum::<f32>() + 4.0;
    let bar_w = if content_h > rect.h { daw_ui_core::SCROLLBAR_W } else { 0.0 };
    ui.scroll_area("browser_sidebar", rect, (rect.w, content_h), |ui, (_, off)| {
        let mut y = rect.y - off;
        for (i, entry) in entries.iter().enumerate() {
            let row = Rect { x: rect.x, y, w: rect.w - bar_w, h: entry.height() };
            y += row.h;
            if y < rect.y || row.y > rect.y + rect.h {
                continue;
            }
            match entry {
                Entry::Heading(text) => ui.label_at(("browser_heading", i), text, row.x + 6.0, row.y + 7.0, 10.0, p.text_faint),
                Entry::Label(label) => label_row(app, ui, i, label, row, rect),
                Entry::AddPlace => {
                    if row_button(app, ui, i, row, rect, false) {
                        send(ui, Ev::PickPlaces);
                    }
                    ui.label_at_clipped(("browser_add_place", 0), "+ フォルダを追加", text_rect(row, 6.0), FONT, p.text_dim);
                    crate::view::hint::show(ui, row, "素材のフォルダを足す (ファイルマネージャから落としてもよい)");
                }
            }
        }
    });
}

fn text_rect(row: Rect, left: f32) -> Rect {
    Rect { x: row.x + left, y: row.y + 3.0, w: (row.w - left - 4.0).max(1.0), h: 16.0 }
}

/// 行の地を塗り、押されたかを返す。
fn row_button(app: &AppData, ui: &mut Ui<'_, AppData>, i: usize, row: Rect, viewport: Rect, selected: bool) -> bool {
    let p = &app.theme.core;
    let inside = ui.pointer().pos.is_some_and(|(x, y)| row.contains(x, y) && viewport.contains(x, y));
    let fill = match (selected, inside) {
        (true, _) => p.control_active,
        (_, true) => p.control_hover,
        _ => Color::TRANSPARENT,
    };
    ui.panel(("browser_side_row", i), row, fill, 0.0);
    ui.primary_click(WidgetId::ROOT.child(("browser_side_row", i)), inside).clicked
}

fn label_row(app: &AppData, ui: &mut Ui<'_, AppData>, i: usize, label: &Label, row: Rect, viewport: Rect) {
    let (b, p) = (&app.ui_ephemeral.browser, &app.theme.core);
    if let (Label::Collection(n), Some((at, name))) = (label, &b.renaming)
        && n == at
    {
        rename_field(ui, name, row);
        return;
    }
    if row_button(app, ui, i, row, viewport, b.label == *label) {
        send(ui, Ev::Show(label.clone()));
    }
    let mut ink = p.text;
    let (name, left): (String, f32) = match label {
        Label::Collection(n) => {
            let chip = Rect { x: row.x + 7.0, y: row.y + 6.0, w: 9.0, h: 9.0 };
            ui.panel(("browser_collection_chip", i), chip, collection_color(*n), 2.0);
            (app.ui_prefs.browser.collections[usize::from(*n)].clone(), 22.0)
        }
        Label::Place(root) => {
            if b.places.get(root).is_some_and(PlaceIndex::gone) {
                ink = p.text_faint;
            }
            let path = root.display().to_string();
            crate::view::hint::show_with(ui, row, move || Some(path.into()));
            (place_name(root), 8.0)
        }
        _ => (library_label(label).to_string(), 8.0),
    };
    ui.label_at_clipped(("browser_side_label", i), &name, text_rect(row, left), FONT, ink);
    let items: Vec<MenuItem> = match label {
        Label::Collection(n) => vec![("名前を変更".into(), Ev::BeginRenameCollection(*n))],
        Label::Place(root) => place_menu(root),
        _ => return,
    };
    let labels: Vec<&str> = items.iter().map(|(label, _)| label.as_str()).collect();
    let open_at = ui.take_secondary_click_in_rect(row).filter(|&(x, y)| viewport.contains(x, y));
    ui.context_menu_at(("browser_side_menu", i), open_at, &labels, |i, ui| send(ui, items[i].1.clone()));
}

fn place_menu(root: &Path) -> Vec<MenuItem> {
    vec![
        ("フォルダを開く".into(), Ev::OpenFolder(root.into())),
        ("読み直す".into(), Ev::Rescan),
        remove_place(root),
    ]
}

fn rename_field(ui: &mut Ui<'_, AppData>, name: &str, row: Rect) {
    let rect = Rect { x: row.x + 2.0, w: row.w - 4.0, ..row };
    let style = ui.text_input_style();
    // 描き始めたフレームに focus を取り、全選択して始まる。
    let resp = ui.text_input_at_focused(RENAME_ID, rect, name, &style, |new| edit(Ev::SetCollectionName(new)));
    if resp.committed || resp.blurred {
        send(ui, Ev::CommitCollectionName);
    } else if !resp.focused && !ui.is_focused(text_input_wid(RENAME_ID)) {
        send(ui, Ev::CancelRenameCollection);
    }
}

/// 分類の名前 (コレクションと場所のほか)。
fn library_label(label: &Label) -> &'static str {
    match label {
        Label::All => "すべて",
        Label::Devices(category) => crate::browser_rows::category_label(*category),
        Label::Presets => "プリセット",
        Label::Samples => "サンプル",
        Label::Midi => "MIDI",
        Label::Visuals => "画像と動画",
        Label::ThisProject => "この曲の素材",
        Label::Collection(_) | Label::Place(_) => "",
    }
}
