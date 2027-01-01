//! 設定 window の「トラックの色」ページ: トラック名から自動で付ける色の表 (`track_color_rules`)。
//!
//! 行は「つまむ所 + 色 + 探す語 + ✕」。上の行ほど優先し、ドラッグで並べ替える。語は Enter か欄の外を押して決める。

use daw_ui_core::{DragListRow, DragListSlot, DragListStyle, Edit, TextInputStyle, Ui, WidgetId};
use daw_ui_renderer::{Rect, RectCommand};

use super::page::{Page, ROW_H};
use crate::app::{AppData, ColorPickerTarget};
use crate::track_color_rules::{ColorRule, RuleRow, TrackColorRules};
use crate::view::track_color;

const GAP: f32 = 4.0;
const GRIP_W: f32 = 14.0;

/// 1 行の中の置き場所。
struct RowLayout {
    swatch: Rect,
    words: Rect,
    remove: Rect,
}

fn row_layout(row: Rect) -> RowLayout {
    let swatch = Rect { x: row.x + GRIP_W, w: ROW_H, ..row };
    let remove = Rect { x: row.x + row.w - ROW_H, w: ROW_H, ..row };
    let x = swatch.x + swatch.w + GAP;
    RowLayout { swatch, words: Rect { x, w: (remove.x - GAP - x).max(0.0), ..row }, remove }
}

fn change(f: impl FnOnce(&mut TrackColorRules) + Send + 'static) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| app.edit_track_color_rules(f))
}

pub(super) fn draw(ui: &mut Ui<'_, AppData>, pg: &mut Page<'_>) {
    let app = pg.app;
    let rules = &app.ui_prefs.track_color_rules;
    pg.heading(ui, "track_colors", "名前から自動で付ける色", true);
    let rect = pg.full_row();
    ui.checkbox_at("settings_track_colors_on", rect, rules.enabled, "トラック名に合わせて色を付ける", |on| {
        change(move |r| r.enabled = on)
    });
    pg.hint(
        ui,
        "track_colors_hint",
        "名前に語が入っているトラックに、その行の色が付きます。上の行ほど優先します。語は「、」で区切ります。\
         自分で色を選んだトラックは変わりません (トラックの右クリックの「色を自動に戻す」で、自動に戻ります)。",
    );

    let rows = rules.rows();
    let list = Rect { x: pg.x, y: pg.y, w: pg.w, h: rows.len() as f32 * (ROW_H + GAP) };
    pg.y += list.h;
    let heights: Vec<_> = rows.iter().map(|_| DragListRow { height: ROW_H, draggable: true, block_len: 1 }).collect();
    let slots: Vec<_> = (0..=rows.len()).map(|after_row| DragListSlot { after_row, indent: 0.0 }).collect();
    let p = &app.theme.core;
    let style = DragListStyle { row_gap: GAP, drop_indicator_color: p.accent, drop_indicator_h: 2.0 };
    let resp = ui.drag_list("settings_track_colors", list, &heights, &slots, None, &style, |_, _| true, |ui, i, rect, _, dragging| {
        if dragging {
            ui.panel(("settings_track_color_drag", rows[i].id), rect, p.accent_wash, 3.0);
        }
        draw_row(app, ui, &rows[i], rect);
    });
    if let Some((from, slot)) = resp.dropped {
        let id = rows[from].id;
        ui.push_edit(change(move |r| r.move_before(id, slot)));
    }

    let rect = pg.full_row();
    let add = Rect { w: 90.0, ..rect };
    ui.button_at("settings_track_color_add", "行を追加", add, || {
        change(|r| r.push(ColorRule { words: String::new(), color: track_color::derived_palette_color(r.rows().len() as u32 + 1) }))
    });
    let reset = Rect { x: add.x + add.w + GAP * 2.0, w: 140.0, ..rect };
    ui.button_at("settings_track_color_reset", "はじめの表に戻す", reset, || change(TrackColorRules::reset));
}

fn draw_row(app: &AppData, ui: &mut Ui<'_, AppData>, row: &RuleRow, rect: Rect) {
    let p = &app.theme.core;
    let id = row.id;
    let l = row_layout(rect);
    // つまむ所の印 (行のどこでもつまめる)。
    for i in 0..3 {
        let y = rect.y + rect.h * 0.5 - 5.0 + 4.0 * i as f32;
        ui.panel(("settings_track_color_grip", id, i), Rect { x: rect.x + 2.0, y, w: 8.0, h: 1.0 }, p.text_faint, 0.0);
    }
    // 語を書き足す欄なので、押しても全選択しない (打った字で全部消えない)。
    let style = TextInputStyle { select_all_on_focus: false, ..ui.text_input_style() };
    let typed = ui.text_input_at(("settings_track_color_words", id), l.words, &row.rule.words, &style, |_| {
        Edit::mutate(|_: &mut AppData| {})
    });
    if let Some(words) = typed.committed_text.filter(|w| *w != row.rule.words) {
        ui.push_edit(change(move |r| r.set_words(id, words)));
    }
    let hovered = ui.hovers(l.swatch);
    ui.push_rect(RectCommand {
        rect: l.swatch,
        fill: track_color::to_renderer(row.rule.color),
        border: if hovered { p.text } else { p.border },
        border_width: 1.0,
        radius: [3.0; 4],
        clip_rect: None,
    });
    if ui.primary_click(WidgetId::ROOT.child((b"settings_track_color_swatch", id)), hovered).clicked {
        let anchor = l.swatch;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.open_color_picker(ColorPickerTarget::TrackColorRule(id), anchor);
        }));
    }
    if ui.button_at_clicked(("settings_track_color_remove", id), "✕", l.remove) {
        ui.push_edit(change(move |r| r.remove(id)));
    }
}
