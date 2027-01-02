//! Plugin picker (modal overlay)。`Ui::modal` + `Ui::list_view` で構築。
//!
//! root.rs から常時呼ばれる。app.ui_ephemeral.is_plugin_picker_open == true のときに
//! modal を開き、ESC / outside click / Close ボタンで閉じる。

use daw_ui_core::{Edit, ListViewStyle, ModalStyle, Ui};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, PluginCategory, PluginPickEntry};

/// 末尾だけが違う長い名前 ("LSP Sidechain Multiband Dynamics Processor LeftRight x8" と "... MidSide x8") が全部見える幅。
const PANEL_W: f32 = 720.0;
const PANEL_H: f32 = 460.0;
const TITLE_H: f32 = 36.0;
const SEARCH_H: f32 = 26.0;

/// 行の列の左端 (行の右端からの距離)。名前は残りの幅に入れ、はみ出す分は「…」で切る。
const TAG_COL: f32 = 290.0;
const VENDOR_COL: f32 = 200.0;
const FORMAT_COL: f32 = 50.0;
const COL_GAP: f32 = 8.0;

/// 種別タグ (INST / FX / MIDI / 映像 / 内蔵) の色。分類色はテーマの `daw.tag_*` が SSoT
/// (ライトでは同じ色相のまま暗く沈む)。内蔵 device は audio FX なので FX と同じ色。
pub(crate) fn tag_color(category: PluginCategory, theme: &crate::theme::Theme) -> daw_ui_renderer::Color {
    match category {
        PluginCategory::Instrument => theme.daw.tag_instrument,
        PluginCategory::Fx | PluginCategory::Native => theme.daw.tag_fx,
        PluginCategory::MidiFx => theme.daw.tag_midi,
        PluginCategory::Video => theme.daw.tag_video,
    }
}

/// 候補を確定する。探したときに読めなかった物は、選んでも載らない。
fn choose(ui: &mut Ui<'_, AppData>, target: &PluginPickEntry) {
    if target.unreadable.is_some() {
        return;
    }
    let id = target.id.clone();
    // 修飾キー: Ctrl=開いたまま連続追加 / Shift=GUI を開かない。
    let m = ui.pointer().modifiers;
    let (keep_open, open_gui) = (m.ctrl, !m.shift);
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::SelectPluginFromDb { id, keep_open, open_gui })
    }));
}

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, _screen: PhysicalSize) {
    // is_plugin_picker_open を modal 可視性の SSoT にする。 選択時 (Ctrl 以外) は
    // select_plugin_from_db が flag=false にするので、 ここで modal を閉じる
    // (= 選択したら閉じる)。 Ctrl 選択は flag=true のままなので開いた
    // まま連続追加できる。
    if app.ui_ephemeral.is_plugin_picker_open && !ui.is_modal_open("plugin_picker") {
        ui.open_modal("plugin_picker");
    } else if !app.ui_ephemeral.is_plugin_picker_open && ui.is_modal_open("plugin_picker") {
        ui.close_modal("plugin_picker");
    }

    // スタイルは const にできない (runtime テーマを読めない、 r.md #48)。 パレット既定を
    // ベースに、 このピッカー固有の寸法だけ差分で上書きする。
    let p = &app.theme.core;
    let modal_style = ModalStyle::from_palette(p);
    let list_style = ListViewStyle { radius: 3.0, ..ListViewStyle::from_palette(p) };

    ui.modal(
        "plugin_picker",
        (PANEL_W, PANEL_H),
        &modal_style,
        Some(Box::new(|| {
            Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::ClosePluginPicker))
        })),
        |ui, panel| {
            let pad = 12.0;

            // タイトル + Rescan / Close
            ui.label_at(
                "pp_title",
                "プラグインを選ぶ",
                panel.x + pad,
                panel.y + pad,
                16.0,
                p.text,
            );
            let rescan_w = 90.0;
            let close_w = 32.0;
            let rescan_x = panel.x + panel.w - pad - rescan_w - 6.0 - close_w;
            let close_x = panel.x + panel.w - pad - close_w;
            let is_rescanning = app.ipc.is_rescanning;
            ui.button_at(
                "pp_rescan",
                if is_rescanning { "スキャン中" } else { "再スキャン" },
                Rect { x: rescan_x, y: panel.y + pad - 2.0, w: rescan_w, h: 24.0 },
                || Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::RescanPluginDb)),
            );
            // ✕ ボタンは button_at_clicked + close_modal で閉じる。
            // close_modal が popup state を直接 remove → modal の on_close (上で渡した)
            // が次フレームで AppEvent::ClosePluginPicker を 1 度発火するため、 button click
            // 経路では Edit を発行しない (二重発火回避)。 gui_01 conversation #015 参照。
            if ui.button_at_clicked(
                "pp_close",
                "\u{2715}",
                Rect { x: close_x, y: panel.y + pad - 2.0, w: close_w, h: 24.0 },
            ) {
                ui.close_modal("plugin_picker");
            }

            // 検索ボックス (タイトルと一覧の間)。 modal を開くと
            // text_input_at_focused が初回表示で自動 focus を取るので、 開いて
            // すぐタイプして絞り込める。 1 文字毎に SetPluginPickerQuery を発行し、
            // refresh_picker_visible が name / vendor で絞り込み、よく一致した順に並べて
            // visible を再計算する (controlled mode)。
            let search_rect = Rect {
                x: panel.x + pad,
                y: panel.y + TITLE_H + 6.0,
                w: panel.w - pad * 2.0,
                h: SEARCH_H,
            };
            let search_resp = ui.text_input_at_focused(
                "pp_search",
                search_rect,
                &app.ui_ephemeral.plugin_picker_query,
                &ui.text_input_style(),
                |new| {
                    Edit::mutate(move |app: &mut AppData| {
                        app.handle_event(AppEvent::SetPluginPickerQuery(new.clone()))
                    })
                },
            );
            // gui_01 #057 (Phase 86): focus を保ったまま ↑↓ で候補リストのカーソル移動。
            // Left/Right は text_input の cursor 移動に使われるので返らない。
            let nav = search_resp.nav;
            if nav != 0 {
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::MovePluginPickerCursor(nav))
                }));
            }
            // text_input は placeholder 非対応なので、 空のとき薄色ヒントを重ねる。
            if app.ui_ephemeral.plugin_picker_query.is_empty() {
                ui.label_at(
                    "pp_search_hint",
                    "名前 / メーカーで絞り込む  (v / i / f / m + Space で種類)",
                    search_rect.x + 8.0,
                    search_rect.y + 6.0,
                    13.0,
                    p.text,
                );
            }
            // Enter でカーソル位置の候補を確定 (= list クリックと同じ経路でロード)。
            // 0 件なら何もしない。 カーソルは ↑↓ で動かす (gui_01 #057)。
            if search_resp.committed
                && let Some(target) = app.ui_ephemeral.plugin_picker_visible.get(app.ui_ephemeral.plugin_picker_cursor)
            {
                choose(ui, target);
            }

            // 一覧 (検索ボックスの下)
            let list_y = search_rect.y + SEARCH_H + 6.0;
            let list_rect = Rect {
                x: panel.x + pad,
                y: list_y,
                w: panel.w - pad * 2.0,
                h: panel.y + panel.h - pad - list_y,
            };
            let visible = &app.ui_ephemeral.plugin_picker_visible;
            if visible.is_empty() {
                ui.label_at(
                    "pp_empty",
                    "(\u{8a72}\u{5f53}\u{30d7}\u{30e9}\u{30b0}\u{30a4}\u{30f3}\u{306a}\u{3057})",
                    list_rect.x,
                    list_rect.y + 8.0,
                    12.0,
                    p.text,
                );
                return;
            }

            // カーソル位置を ListView ハイライト用に渡す。 visible 非空保証下なので
            // saturating_sub(1) で安全に clamp (refresh で 0 リセットされる + Move で
            // clamp 済みなので通常 cursor < visible.len() だが防衛的に)。
            let cursor = app
                .ui_ephemeral.plugin_picker_cursor
                .min(visible.len().saturating_sub(1));
            if app.ui_ephemeral.plugin_picker_reveal {
                super::reveal_row(ui, "pp_list", list_rect, Some(cursor), &list_style, |app| {
                    app.ui_ephemeral.plugin_picker_reveal = false;
                });
            }
            // row callback は label のみ描画 (背景は list_view が selected / hover /
            // 通常で塗り分けてくれる)。 旧来 `button_at` で row 全面を塗っていたため
            // 選択ハイライト (`row_bg_selected` = 青) が button bg に隠れて見えなかった。
            // クリック判定は下の `resp.clicked` を採用する。
            let resp = ui.list_view(
                "pp_list",
                list_rect,
                visible,
                Some(cursor),
                &list_style,
                |ui, entry, i, row_rect, is_selected| {
                    // 選択行は全 label を accent 上のインクに統一 (一覧の
                    // 反転表示の慣習)。 非選択時は format をタグ色で
                    // 区別する。 選択時は format 色と accent 背景が同化して読めなくなるため潰す。
                    // 行の背景は list_view が塗るクローム面 (panel_raised / control_hover /
                    // accent) なので、 本文は極性固定インクではなく `p.text` でよい。
                    let (name_color, vendor_color, format_color) = if is_selected {
                        (p.ink_on_accent(), p.ink_on_accent(), p.ink_on_accent())
                    } else if entry.unreadable.is_some() {
                        (p.text_dim, p.text_dim, p.text_dim)
                    } else {
                        (p.text, p.text, app.theme.daw.tag_format)
                    };
                    if let Some(why) = entry.unreadable {
                        ui.label_at(("pp_row_unreadable", i), why, row_rect.x + row_rect.w - TAG_COL, row_rect.y + 6.0, 10.0, vendor_color);
                    }
                    let cell = |x: f32, right: f32| Rect { x, y: row_rect.y + 6.0, w: (right - COL_GAP - x).max(0.0), h: row_rect.h - 6.0 };
                    let right = row_rect.x + row_rect.w;
                    ui.label_at_clipped(
                        ("pp_row_name", i),
                        &entry.name,
                        cell(row_rect.x + 10.0, right - TAG_COL),
                        12.0,
                        name_color,
                    );
                    ui.label_at_clipped(
                        ("pp_row_vendor", i),
                        &entry.vendor,
                        cell(right - VENDOR_COL, right - FORMAT_COL),
                        10.0,
                        vendor_color,
                    );
                    ui.label_at(
                        ("pp_row_format", i),
                        &entry.format_label,
                        right - FORMAT_COL,
                        row_rect.y + 6.0,
                        10.0,
                        format_color,
                    );
                    // 種別タグ (INST / FX / MIDI / 映像 / 内蔵)。名乗っている種別を全部並べる。
                    // 分類色はテーマの `daw.tag_*` が SSoT (ライトでは同じ色相のまま暗く沈む)。
                    let mut tag_x = right - TAG_COL;
                    for (k, &category) in entry.categories.iter().enumerate() {
                        let color = if is_selected { p.ink_on_accent() } else { tag_color(category, &app.theme) };
                        ui.label_at(("pp_row_tag", i, k), category.tag(), tag_x, row_rect.y + 6.0, 10.0, color);
                        tag_x += ui.measure_text(category.tag(), 10.0) + 6.0;
                    }
                },
            );
            if let Some(idx) = resp.clicked
                && let Some(target) = visible.get(idx)
            {
                choose(ui, target);
            }
        },
    );
}
