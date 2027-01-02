//! Font picker (modal overlay)。Text クリップのフォントを「プラグインピッカーと
//! 同じように」検索付きモーダルで選ぶ (`docs/plan_font_picker.md`)。
//!
//! plugin_picker.rs を下敷きにしつつ、 **各行をそのフォント自身で描画**するため
//! row callback で `ui.push_text(GlyphArea { font_family: Some(name), .. })` を呼ぶ
//! (`label_at` は default フォント固定なので使わない)。↑↓ / ホバーで、選んでいる
//! テキストクリップ全部がキャンバス上で即ライブプレビューされる (画面だけの仮の書体
//! `FontPickerState::preview()`)。曲を書き換えるのは確定だけで、Esc / 外クリックなら何も残らない。
//! 見たい字幕に被るので、タイトルの帯を掴んで動かせる (位置は `UiPrefs::font_picker_pos` が覚える)。

use daw_ui_core::{Edit, ListViewStyle, ModalStyle, Ui};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::{Color, GlyphArea, Rect};

use super::floating_window::{self, CLOSE_W, TITLE_H};
use super::root::MENU_H;
use crate::app::{AppData, AppEvent};

const PANEL_W: f32 = 460.0;
const PANEL_H: f32 = 480.0;
const SEARCH_H: f32 = 26.0;
const ROW_FONT: f32 = 15.0;

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, screen: PhysicalSize) {
    // `peph.font_picker` の有無を modal 可視性の SSoT にする (plugin_picker と同 idiom)。
    // commit / cancel がそれを落としたフレームで modal を閉じる。
    let state = app.cur.peph.font_picker.as_ref();
    if state.is_some() && !ui.is_modal_open("font_picker") {
        ui.open_modal("font_picker");
    } else if state.is_none() && ui.is_modal_open("font_picker") {
        ui.close_modal("font_picker");
    }
    let Some(state) = state else {
        return;
    };

    // スタイルは const にできない (runtime テーマを読めない、 r.md #48)。 パレット既定を
    // ベースに、 このピッカー固有の寸法 (行はフォント見本のぶん高い) を差分で上書きする。
    let p = &app.theme.core;
    // 後ろの字幕を見ながら選ぶので、画面を暗くしない。
    let modal_style = ModalStyle { overlay_color: Color::TRANSPARENT, ..ModalStyle::from_palette(p) };
    let list_style =
        ListViewStyle { row_height: 28.0, radius: 3.0, ..ListViewStyle::from_palette(p) };

    let screen = Rect { x: 0.0, y: 0.0, w: screen.width as f32, h: screen.height as f32 };
    let (w, h) = (PANEL_W.min(screen.w), PANEL_H.min(screen.h - MENU_H).max(TITLE_H));
    let clamp = move |r: Rect| floating_window::clamp_to_screen(r, screen, w, h);
    let center = || [(screen.w - w) * 0.5, (screen.h - h) * 0.5];
    let [x, y] = app.ui_prefs.font_picker_pos.unwrap_or_else(center);
    let panel = clamp(Rect { x, y, w, h });
    let handle = Rect { w: (panel.w - CLOSE_W).max(0.0), h: TITLE_H, ..panel };
    let moved = ui.movable_modal(
        "font_picker",
        (panel, handle),
        clamp,
        &modal_style,
        // Esc / 外クリックで閉じたら cancel (仮の書体を捨てるだけ)。
        Some(Box::new(|| {
            Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::CloseFontPicker))
        })),
        |ui, panel| {
            let pad = 12.0;

            floating_window::draw_chrome(ui, p, "fp", panel, "フォントを選ぶ", |app| app.handle_event(AppEvent::CloseFontPicker));

            // 検索ボックス。
            let search_rect = Rect {
                x: panel.x + pad,
                y: panel.y + TITLE_H + 10.0,
                w: panel.w - pad * 2.0,
                h: SEARCH_H,
            };
            let search_resp = ui.text_input_at_focused(
                "fp_search",
                search_rect,
                &state.query,
                &ui.text_input_style(),
                |new| {
                    Edit::mutate(move |app: &mut AppData| {
                        app.handle_event(AppEvent::SetFontPickerQuery(new.clone()))
                    })
                },
            );
            let nav = search_resp.nav;
            if nav != 0 {
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::MoveFontPickerCursor(nav))
                }));
            }
            if state.query.is_empty() {
                ui.label_at(
                    "fp_search_hint",
                    "フォント名で絞り込む  (例: gothic)",
                    search_rect.x + 8.0,
                    search_rect.y + 6.0,
                    13.0,
                    p.text,
                );
            }
            if search_resp.committed {
                ui.push_edit(Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::AcceptFontPicker)));
            }

            let list_y = search_rect.y + SEARCH_H + 6.0;
            let list_rect = Rect {
                x: panel.x + pad,
                y: list_y,
                w: panel.w - pad * 2.0,
                h: panel.y + panel.h - pad - list_y,
            };
            let visible = &state.visible;
            if visible.is_empty() {
                let msg = if app.ui_ephemeral.font_picker_loading {
                    "\u{30d5}\u{30a9}\u{30f3}\u{30c8}\u{8aad}\u{8fbc}\u{4e2d}\u{2026}"
                } else {
                    "(\u{8a72}\u{5f53}\u{30d5}\u{30a9}\u{30f3}\u{30c8}\u{306a}\u{3057})"
                };
                ui.label_at(
                    "fp_empty",
                    msg,
                    list_rect.x,
                    list_rect.y + 8.0,
                    12.0,
                    p.text,
                );
                return;
            }

            let row = app.font_picker_row();
            if state.reveal {
                super::reveal_row(ui, "fp_list", list_rect, row, &list_style, |app| {
                    if let Some(picker) = &mut app.cur.peph.font_picker {
                        picker.reveal = false;
                    }
                });
            }
            let resp = ui.list_view(
                "fp_list",
                list_rect,
                visible,
                row,
                &list_style,
                |ui, family, i, row_rect, is_selected| {
                    // 行背景は list_view が塗るクローム面なので、 見本は `p.text` /
                    // 選択行は accent 塗りの上なので auto-contrast で取る。
                    let color = if is_selected { p.ink_on_accent() } else { p.text };
                    // 各行はその行のフォント自身で描画 (本物のプレビュー)。
                    // `""` = renderer default → "デフォルト" を default フォントで。
                    let (label, font): (&str, Option<std::sync::Arc<str>>) = if family.is_empty() {
                        ("\u{30c7}\u{30d5}\u{30a9}\u{30eb}\u{30c8}", None)
                    } else {
                        (family, Some(family.clone()))
                    };
                    ui.push_text(GlyphArea {
                        text: label.into(),
                        left: row_rect.x + 10.0,
                        top: row_rect.y + 6.0,
                        font_size: ROW_FONT,
                        line_height: ROW_FONT * 1.2,
                        color,
                        font_family: font,
                        clip_rect: Some(row_rect),
                        ..GlyphArea::default()
                    });
                    let _ = i;
                },
            );
            // 乗った行を選ぶ。マウスを動かしたときとホイールを回したときだけで、止まっているマウスの下に行が来ただけ
            // (開いた直後、矢印で一覧が送られたとき) では選ばない。
            if let Some(idx) = resp.hovered
                && (ui.pointer_moved() || ui.pointer().scroll_delta.1 != 0.0)
                && state.cursor != Some(idx)
                && let Some(family) = visible.get(idx)
            {
                let family = family.clone();
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::HoverFontInPicker(family.clone()))
                }));
            }
            if let Some(idx) = resp.clicked
                && let Some(family) = visible.get(idx)
            {
                let family = family.to_string();
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::CommitFontFromPicker(family))
                }));
            }
        },
    );
    if let Some(to) = moved {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.ui_prefs.font_picker_pos = Some([to.x, to.y]);
            app.persist_app_config();
        }));
    }
}
