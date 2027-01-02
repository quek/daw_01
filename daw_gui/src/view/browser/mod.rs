//! ブラウザ: 画面の左端で音源・プリセット・素材を探し、試聴して、曲へ入れるパネル (`docs/plan_browser.md`)。
//!
//! 上から 戻る / 進む / 検索、左の欄 (コレクション / ライブラリ / 場所) と一覧、試聴欄。試聴欄は中身が無くても同じ高さで
//! 置いておく (選ぶたびに一覧が伸び縮みしない)。処理は `handler::browser*`、状態は `state::browser`。

use daw_ui_core::{Edit, Orientation, TextInputStyle, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::event_browser::BrowserEvent as Ev;
use crate::state::browser::{COLLECTIONS, Filter};

pub(crate) mod drag;
pub mod filter;
mod list;
mod preview;
pub mod picture;
mod sidebar;

const RESIZE_HANDLE_W: f32 = 5.0;
const PAD: f32 = 6.0;
const HEADER_H: f32 = 34.0;
const SIDEBAR_W: f32 = 116.0;
/// 検索語を消すボタン (検索欄の中の右端)。
const CLEAR_W: f32 = 20.0;
const FONT: f32 = 12.0;
pub const SEARCH_ID: &str = "browser_search";

fn send(ui: &mut Ui<'_, AppData>, ev: Ev) {
    crate::view::push_event(ui, AppEvent::Browser(ev));
}

/// 部品の `on_change` に渡す形。
fn edit(ev: Ev) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Browser(ev)))
}

/// ブラウザが占める幅 (閉じているとき、画面の書き出し / ショットの間は 0)。
#[must_use]
pub fn panel_width(app: &AppData) -> f32 {
    let filming = app.ui_ephemeral.capturing_screen || app.ui_prefs.side_base.is_some();
    if app.ui_prefs.browser.open && !filming { app.ui_prefs.browser.w } else { 0.0 }
}

/// パネルの中の配置。
pub struct Layout {
    pub back: Rect,
    pub forward: Rect,
    pub search: Rect,
    /// 検索語を消すボタン (打ってあるときだけ)。
    pub clear: Rect,
    pub rescan: Rect,
    /// 絞り込みと並び順 ([`filter`])。
    pub filter: Rect,
    pub sidebar: Rect,
    pub list: Rect,
    /// 一覧の下の 1 行 (件数 / 読み込み中)。
    pub status: Rect,
    pub preview: Rect,
}

#[must_use]
pub fn layout(app: &AppData, area: Rect) -> Layout {
    let w = (area.w - RESIZE_HANDLE_W).max(1.0);
    let (y, h) = (area.y + PAD, HEADER_H - 2.0 * PAD);
    let button = |x: f32| Rect { x, y, w: 22.0, h };
    let (back, forward) = (button(area.x + PAD), button(area.x + PAD + 24.0));
    let rescan = button(area.x + w - PAD - 22.0);
    let search_x = forward.x + forward.w + PAD;
    // 低い窓では、一覧に半分を残す。
    let preview_h = app.ui_prefs.browser.preview_h.min((area.h * 0.5).max(crate::state::browser::MIN_PREVIEW_H));
    let preview = Rect { x: area.x, y: area.y + area.h - preview_h, w, h: preview_h };
    let filter = Rect { x: area.x, y: area.y + HEADER_H, w, h: filter::H };
    let body_y = filter.y + filter.h;
    let body_h = (preview.y - body_y).max(0.0);
    let list_x = area.x + SIDEBAR_W;
    let status_h = 18.0;
    let search = Rect { x: search_x, y, w: (rescan.x - PAD - search_x).max(1.0), h };
    Layout {
        back,
        forward,
        search,
        clear: Rect { x: search.x + search.w - CLEAR_W, w: CLEAR_W, ..search },
        rescan,
        filter,
        sidebar: Rect { x: area.x, y: body_y, w: SIDEBAR_W, h: body_h },
        list: Rect { x: list_x, y: body_y, w: (area.x + w - list_x).max(1.0), h: (body_h - status_h).max(0.0) },
        status: Rect { x: list_x, y: preview.y - status_h, w: (area.x + w - list_x).max(1.0), h: status_h },
        preview,
    }
}

/// 一覧が受け取るキー。root が shortcut を配る前に呼ぶ (選んだノートやクリップの編集に渡さない)。検索欄が focus を持つ間の
/// ↑↓ と Enter は、欄が先に受け取る。
pub fn take_keys(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let b = &app.ui_ephemeral.browser;
    // ラウドネスを解析している間の Esc は、その中止。
    if !app.browser_has_keys() || ui.has_open_popups() || app.loudness_in_progress() {
        return;
    }
    let by = ui.take_shortcut_count("daw.browser_down") as i32 - ui.take_shortcut_count("daw.browser_up") as i32;
    if by != 0 {
        send(ui, Ev::Move(by));
    }
    for (name, ev) in [
        ("daw.browser_in", Ev::Inward),
        ("daw.browser_out", Ev::Outward),
        ("daw.browser_activate", Ev::Activate),
        ("daw.browser_clear_tags", Ev::ClearTags),
    ] {
        if ui.take_shortcut(name) {
            send(ui, ev);
        }
    }
    let tags: [&'static str; COLLECTIONS] = [
        "daw.browser_tag_1",
        "daw.browser_tag_2",
        "daw.browser_tag_3",
        "daw.browser_tag_4",
        "daw.browser_tag_5",
        "daw.browser_tag_6",
        "daw.browser_tag_7",
    ];
    for (n, name) in (0u8..).zip(tags) {
        if ui.take_shortcut(name) {
            send(ui, Ev::ToggleTag(n));
        }
    }
    if ui.take_shortcut("escape") {
        send(ui, if !b.query.is_empty() {
            Ev::SetQuery(String::new())
        } else if b.filter != Filter::default() {
            Ev::SetFilter(Filter::default())
        } else {
            Ev::Focus(false)
        });
    }
}

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) {
    let b = &app.ui_ephemeral.browser;
    if area.w < 1.0 {
        return;
    }
    // 開いたまま起動したとき。
    if !b.loaded {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.browser_shown()));
    } else if app.browser_rows_stale() {
        send(ui, Ev::Refresh);
    }
    let p = &app.theme.core;
    ui.panel("browser_bg", area, p.panel, 0.0);
    let handle = Rect { x: area.x + area.w - RESIZE_HANDLE_W, w: RESIZE_HANDLE_W, ..area };
    if let Some(drag) = ui.resize_handle("browser_resize", handle, Orientation::Horizontal) {
        send(ui, Ev::SetWidth { w: drag.handle_origin.0 + RESIZE_HANDLE_W - area.x, commit: drag.released });
    }
    ui.panel("browser_edge", Rect { x: area.x + area.w - 1.0, w: 1.0, ..area }, p.border, 0.0);

    // 窓の下に隠れた pointer は `pos` が無いので、窓の中を押しても外と数える。
    let inside = ui.pointer().pos.is_some_and(|(x, y)| area.contains(x, y));
    if ui.pressed_anywhere() && inside != b.focused && !ui.has_open_popups() {
        send(ui, Ev::Focus(inside));
    }
    let l = layout(app, area);
    draw_header(app, ui, &l);
    filter::draw(app, ui, l.filter);
    sidebar::draw(app, ui, l.sidebar);
    list::draw(app, ui, l.list, l.status);
    preview::draw(app, ui, l.preview);
    let top = Rect { h: RESIZE_HANDLE_W, ..l.preview };
    if let Some(drag) = ui.resize_handle("browser_preview_resize", top, Orientation::Vertical) {
        send(ui, Ev::SetPreviewHeight { h: area.y + area.h - drag.handle_origin.1, commit: drag.released });
    }
    drop_folders(app, ui, area);
}

fn draw_header(app: &AppData, ui: &mut Ui<'_, AppData>, l: &Layout) {
    let (b, p) = (&app.ui_ephemeral.browser, &app.theme.core);
    for (id, glyph, rect, by, text) in [("browser_back", "◀", l.back, -1, "前に見た分類へ戻る"), ("browser_forward", "▶", l.forward, 1, "次に見た分類へ進む")] {
        if ui.button_at_clicked_sized(id, glyph, rect, 10.0) && b.can_go(by) {
            send(ui, Ev::Go(by));
        }
        crate::view::hint::show(ui, rect, text);
    }
    if ui.button_at_clicked_sized("browser_rescan", "↻", l.rescan, 13.0) {
        send(ui, Ev::Rescan);
    }
    crate::view::hint::show(ui, l.rescan, "場所とプリセットを読み直す");

    if b.focus_search {
        ui.focus_text_input_all(SEARCH_ID);
        send(ui, Ev::SearchFocused);
    }
    // 欄より先に取る (欄の中を押したことにしない)。
    let typed = !b.query.is_empty();
    if typed && ui.take_primary_press_in_rect(l.clear).is_some() {
        send(ui, Ev::ClearQuery);
    }
    let style = TextInputStyle { trailing: if typed { CLEAR_W } else { 0.0 }, ..ui.text_input_style() };
    let resp = ui.text_input_at(SEARCH_ID, l.search, &b.query, &style, |new| edit(Ev::SetQuery(new)));
    if typed {
        let over = ui.pointer().pos.is_some_and(|(x, y)| l.clear.contains(x, y));
        let w = ui.measure_text("×", 15.0);
        let at = (l.clear.x + (l.clear.w - w) * 0.5, l.clear.y + (l.clear.h - 18.0) * 0.5);
        ui.label_at("browser_clear", "×", at.0, at.1, 15.0, if over { p.text } else { p.text_dim });
        crate::view::hint::show(ui, l.clear, "検索文字を消す");
    }
    if b.query.is_empty() && !resp.focused {
        ui.label_at("browser_search_hint", "検索", l.search.x + 8.0, l.search.y + 4.0, FONT, p.text_dim);
    }
    if resp.focused && !b.focused {
        send(ui, Ev::Focus(true));
    }
    if resp.nav != 0 {
        send(ui, Ev::Move(resp.nav));
    }
    if resp.committed {
        send(ui, Ev::Activate);
    }
}

/// ファイルマネージャからフォルダを落とすと、場所に足す。
fn drop_folders(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) {
    if let Some(drop) = ui.take_file_drop_in_rect(area) {
        send(ui, Ev::AddPlaces(drop.paths));
    } else if ui.is_file_hovering_in_rect(area) {
        let p = &app.theme.core;
        ui.panel_with_border("browser_drop", area, p.accent_wash, p.accent_line_on(p.panel), 2.0, 0.0);
    }
}

/// 一覧や左の欄の右クリックの項目。
type MenuItem = (String, Ev);

/// 場所から外す項目 (一覧のフォルダの行と、左の欄の場所)。
fn remove_place(root: &std::path::Path) -> MenuItem {
    ("場所から外す (ファイルは消しません)".into(), Ev::RemovePlace(root.into()))
}

/// コレクション `n` の色。
fn collection_color(n: u8) -> daw_ui_renderer::Color {
    // 赤 / オレンジ / 黄 / 緑 / 水色 / 青 / 紫 (`BrowserPrefs` の既定の名前の順)。
    const PICKED: [usize; COLLECTIONS] = [0, 1, 3, 5, 7, 8, 11];
    crate::view::track_color::to_renderer(crate::view::track_color::PALETTE[PICKED[usize::from(n) % COLLECTIONS]])
}
