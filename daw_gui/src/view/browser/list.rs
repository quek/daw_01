//! ブラウザの一覧: 選ぶ / 開く / 入れる / 運ぶ。

use daw_ui_core::{ListViewStyle, Ui, WidgetId};
use daw_ui_renderer::{Color, Rect};

use super::{FONT, MenuItem, collection_color, drag, remove_place, send};
use crate::app::AppData;
use crate::browser_index::FileKind;
use crate::sample_facts::Order;
use crate::event_browser::{BrowserDest, BrowserEvent as Ev};
use crate::state::browser::{COLLECTIONS, Filter, ItemId, Label, PlaceIndex, Row, RowId};
use crate::view::plugin_picker::tag_color;
use crate::view::disclosure::{RevealAxis, disclosure_glyph};
use crate::widgets::select_modifier::SelectModifier;

pub const ROW_H: f32 = 22.0;
const LIST_ID: &str = "browser_list";
const INDENT: f32 = 12.0;

/// 押した行 (運び始めるかの判定と、ダブルクリックの 2 度目の離しを数えないため)。
#[derive(Default)]
struct Press {
    at: Option<((f32, f32), usize)>,
    /// 最後に押した行。ダブルクリックは同じ行を 2 度押したときだけ (行の境目で隣の 2 行を続けて押したのと見分ける)。
    last: Option<usize>,
    doubled: bool,
}

fn press<'u>(ui: &'u mut Ui<'_, AppData>) -> &'u mut Press {
    ui.widget_state(WidgetId::ROOT.child("browser_press"))
}

pub(super) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect, status: Rect) {
    let (b, p) = (&app.ui_ephemeral.browser, &app.theme.core);
    draw_status(app, ui, status);
    if b.rows.is_empty() {
        for (i, line) in empty_text(app).iter().enumerate() {
            let at = Rect { x: rect.x + 10.0, y: rect.y + 10.0 + i as f32 * 18.0, w: rect.w - 16.0, h: 16.0 };
            ui.label_at_clipped(("browser_empty", i), line, at, FONT, p.text_dim);
        }
        return;
    }
    let style = ListViewStyle { row_height: ROW_H, row_gap: 0.0, row_bg: p.panel, radius: 0.0, ..ListViewStyle::from_palette(p) };
    if b.reveal {
        crate::view::reveal_row(ui, LIST_ID, rect, b.cursor_index(), &style, |app| app.ui_ephemeral.browser.reveal = false);
    }
    let mut menu_row = None;
    let resp = ui.list_view(LIST_ID, rect, &b.rows, None, &style, |ui, row, i, at, _| {
        draw_row(app, ui, row, i, at);
        if ui.take_secondary_click_in_rect(at).is_some_and(|(x, y)| rect.contains(x, y)) {
            menu_row = Some(i);
        }
    });
    let pointer = ui.pointer();
    if let Some(i) = menu_row {
        send(ui, Ev::PointAt { row: b.rows[i].id.clone(), at: i });
    }
    row_menu(app, ui, menu_row, pointer.pos);

    let hovered = resp.hovered;
    if pointer.primary_just_pressed {
        let on_item = hovered.filter(|&i| b.rows[i].item().is_some());
        let twice = on_item.is_some() && press(ui).last == on_item;
        let doubled = twice && ui.take_double_click_press_in_rect(rect).is_some();
        *press(ui) = Press { at: hovered.zip(pointer.pos).map(|(i, pos)| (pos, i)), last: hovered, doubled };
        if doubled {
            send(ui, Ev::Activate);
        }
    }
    // 運んでいる途中で離したのは、行の click ではない。
    if let Some(i) = resp.clicked
        && ui.dragging_kind().is_none()
        && !press(ui).doubled
    {
        let modifier = SelectModifier::from_modifiers(pointer.modifiers.shift, pointer.modifiers.ctrl);
        send(ui, Ev::Click { row: b.rows[i].id.clone(), at: i, modifier });
    }
    if !pointer.primary_pressed {
        press(ui).at = None;
    } else if let (Some((from, i)), Some(pos)) = (press(ui).at, pointer.pos)
        && let Some(row) = b.rows.get(i)
        && drag::begin_if_moved(app, ui, row, from, pos)
    {
        press(ui).at = None;
    }
}

fn empty_text(app: &AppData) -> [&'static str; 2] {
    let b = &app.ui_ephemeral.browser;
    if b.filter != Filter::default() {
        return ["見つかりません", "絞り込みは × か Esc で外せます"];
    }
    if !b.query.trim().is_empty() {
        return ["見つかりません", ""];
    }
    match &b.label {
        Label::Collection(_) => ["まだ何も入っていません", "行を選んで 1〜7 のキーで入れます"],
        Label::Place(root) if b.places.get(root).is_some_and(PlaceIndex::gone) => ["フォルダが見つかりません", "繋いでから ↻ で読み直します"],
        Label::Samples | Label::Midi | Label::Visuals if app.ui_prefs.browser.places.is_empty() => {
            ["素材のフォルダがありません", "左の「+ フォルダを追加」で足します"]
        }
        _ if b.is_scanning() => ["", ""],
        Label::ThisProject => ["素材はまだありません", ""],
        _ => ["何もありません", ""],
    }
}

fn draw_status(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    let (b, p) = (&app.ui_ephemeral.browser, &app.theme.core);
    let cut = b.places.values().any(|place| place.index.as_ref().is_some_and(|i| i.truncated));
    let unheard: usize = b.places.values().map(|place| place.unheard).sum();
    let flat = !b.query.trim().is_empty() || b.filter != Filter::default() || b.order != Order::Best;
    let text = if b.is_scanning() {
        "フォルダを読んでいます…".to_string()
    } else if b.collecting_presets && b.plugin_presets.is_empty() && matches!(b.label, Label::All | Label::Presets) {
        "プラグインのプリセットを集めています…".to_string()
    } else if b.hidden_hits > 0 && matches!(b.order, Order::Random(_)) {
        format!("{} 件から {} 件を選びました", b.rows.len() + b.hidden_hits, b.rows.len())
    } else if b.hidden_hits > 0 {
        format!("{} 件 (ほか {} 件。語を足すと絞れます)", b.rows.len(), b.hidden_hits)
    } else if flat {
        format!("{} 件", b.rows.len())
    } else if cut {
        "ファイルが多すぎるので、一部だけ出しています".to_string()
    } else if b.selected.len() > 1 {
        format!("{} 個を選択中", b.selected.len())
    } else {
        String::new()
    };
    let text = if unheard > 0 { format!("{text}{}音を調査中: 残り {unheard}", if text.is_empty() { "" } else { "  " }) } else { text };
    let at = Rect { x: rect.x + 8.0, y: rect.y + 3.0, w: (rect.w - 12.0).max(1.0), h: 14.0 };
    ui.label_at_clipped("browser_status", &text, at, 10.0, p.text_dim);
}

fn draw_row(app: &AppData, ui: &mut Ui<'_, AppData>, row: &Row, i: usize, at: Rect) {
    let (b, p) = (&app.ui_ephemeral.browser, &app.theme.core);
    let (mut ink, mut dim) = (p.text, p.text_dim);
    if b.selected.contains(&row.id) {
        // キーを受け取らない間は、選んであることだけを見せる。
        let fill = if b.focused { p.accent } else { p.control_active };
        ui.panel(("browser_row_sel", i), at, fill, 0.0);
        ink = p.ink_for(fill);
        dim = ink;
    } else if row.missing.is_some() {
        ink = p.text_faint;
    }
    let x = at.x + 6.0 + f32::from(row.depth) * INDENT;
    if let Some(open) = row.expanded {
        ui.label_at(("browser_row_mark", i), disclosure_glyph(!open, RevealAxis::Block), x, at.y + 6.0, 9.0, dim);
    } else if let Some(item) = row.item() {
        ui.panel(("browser_row_kind", i), Rect { x: x + 1.0, y: at.y + 7.0, w: 8.0, h: 8.0 }, kind_color(app, item), 2.0);
    }
    let mut right = at.x + at.w - 4.0;
    let tags = row.item().map_or(0, |item| app.ui_prefs.browser.tags(item));
    for n in (0..COLLECTIONS as u8).rev().filter(|n| tags & (1 << n) != 0).take(3) {
        right -= 9.0;
        // 選んだ行の塗りの上でも形が分かるように、字の色で縁取る。
        ui.panel_with_border(("browser_row_tag", i, n), Rect { x: right, y: at.y + 7.0, w: 7.0, h: 8.0 }, collection_color(n), ink, 0.5, 1.5);
    }
    // BPM とキーは、行どうしで縦にそろえる。
    if let Some(f) = row.facts.filter(|f| f.bpm.is_some() || f.key.is_some()) {
        let about = |guessed: bool| if guessed { "~" } else { "" };
        let key = f.key.map(|k| format!("{}{}", about(f.key_guessed), k.label())).unwrap_or_default();
        let bpm = f.bpm.map(|b| format!("{}{b:.0}", about(f.bpm_guessed))).unwrap_or_default();
        for (n, (text, w)) in [(key, 42.0), (bpm, 30.0)].into_iter().enumerate() {
            right -= w;
            ui.label_at_clipped(("browser_row_facts", i, n), &text, Rect { x: right, y: at.y + 5.5, w: w - 2.0, h: 14.0 }, 10.0, dim);
        }
    }
    let text = Rect { x: x + 14.0, y: at.y + 4.0, w: (right - x - 20.0).max(1.0), h: 16.0 };
    let detail = row.missing.unwrap_or(&row.detail);
    let name_w = ui.measure_text(&row.name, FONT);
    ui.label_at_clipped(("browser_row_name", i), &row.name, text, FONT, ink);
    let rest = text.w - name_w - 10.0;
    if !detail.is_empty() && rest > 24.0 {
        let at = Rect { x: text.x + name_w + 10.0, y: text.y + 1.5, w: rest, h: 14.0 };
        ui.label_at_clipped(("browser_row_detail", i), detail, at, 10.0, dim);
    }
    if name_w > text.w || !detail.is_empty() {
        let full = if detail.is_empty() { row.name.clone() } else { format!("{}  ({detail})", row.name) };
        crate::view::hint::show_with(ui, at, move || Some(full.into()));
    }
}

fn kind_color(app: &AppData, item: &ItemId) -> Color {
    let (p, daw) = (&app.theme.core, &app.theme.daw);
    let of_device = |id: &str| {
        let entry = app.ui_ephemeral.plugin_picker_entries.iter().find(|e| e.id == id);
        entry.and_then(|e| e.categories.first()).map_or(p.text_faint, |c| tag_color(*c, &app.theme))
    };
    match item {
        ItemId::Device(id) | ItemId::PluginPreset { plugin_id: id, .. } => of_device(id),
        ItemId::Fm4(_) | ItemId::TrackPreset(_) => daw.tag_instrument,
        ItemId::File(_) => match item.file_kind() {
            Some(FileKind::Audio) => p.waveform_for(p.panel, daw_ui_core::theme::WaveformInk::Normal),
            Some(FileKind::Midi) => daw.tag_midi,
            Some(FileKind::Video | FileKind::Image) => daw.tag_video,
            Some(FileKind::Project) | None => p.text,
        },
    }
}

/// 行の右クリックのメニュー。開いたフレームは選択がまだ変わっていないので、押した行 `opened` から項目を決める。
fn row_menu(app: &AppData, ui: &mut Ui<'_, AppData>, opened: Option<usize>, pos: Option<(f32, f32)>) {
    if opened.is_none() && !ui.is_context_menu_open("browser_row_menu") {
        return;
    }
    let b = &app.ui_ephemeral.browser;
    let Some(row) = opened.or(b.cursor_index()).and_then(|i| b.rows.get(i)) else { return };
    let items = menu_items(app, row);
    let labels: Vec<&str> = items.iter().map(|(label, _)| label.as_str()).collect();
    ui.context_menu_at("browser_row_menu", opened.and(pos), &labels, |i, ui| send(ui, items[i].1.clone()));
}

fn menu_items(app: &AppData, row: &Row) -> Vec<MenuItem> {
    let prefs = &app.ui_prefs.browser;
    let folder = match &row.id {
        RowId::Folder(path) => {
            let place = if prefs.places.contains(path) {
                remove_place(path)
            } else {
                ("ブラウザの場所に追加".into(), Ev::AddPlaces(vec![path.clone()]))
            };
            return vec![("フォルダを開く".into(), Ev::OpenFolder(path.clone())), place];
        }
        RowId::Group(_) => return vec![("開く / 閉じる".into(), Ev::Activate)],
        RowId::Item(ItemId::File(path)) => Some(path.clone()),
        RowId::Item(_) => None,
    };
    let mut items: Vec<MenuItem> = Vec::new();
    let kind = row.item().and_then(ItemId::file_kind);
    if kind == Some(FileKind::Project) {
        items.push(("曲を開く".into(), Ev::Activate));
    } else if row.missing.is_none() {
        items.extend([
            ("選択中のトラックに追加".into(), Ev::AddSelected(BrowserDest::Selected)),
            ("新しいトラックに追加".into(), Ev::AddSelected(BrowserDest::NewTrack)),
        ]);
    }
    if matches!(kind, Some(FileKind::Audio | FileKind::Midi | FileKind::Video)) {
        items.push(("試聴 / 停止".into(), Ev::TogglePreview));
    }
    let tags = row.item().map_or(0, |item| prefs.tags(item));
    for (n, name) in (0u8..).zip(&prefs.collections) {
        let label = format!("{}  [{}]", crate::view::checked(name, tags & (1 << n) != 0), n + 1);
        items.push((label, Ev::ToggleTag(n)));
    }
    if let Some(path) = folder {
        items.push(("入っているフォルダを開く".into(), Ev::OpenFolder(path)));
    }
    items
}
