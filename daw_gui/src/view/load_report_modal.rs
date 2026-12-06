//! r.md #165: プロジェクトを開いたとき、読み込めなかったプラグイン / ファイルを 1 枚にまとめて知らせるモーダル。
//!
//! 開いたときの読み込みが全部確定した時点 (`AppData::settle_load_report`) で、問題が 1 つでもあれば
//! `ProjectState::load_report` が `Ready` になり、これが画面中央に出す。知らせるだけで、直す操作は持たない
//! (ユーザー決定)。閉じるのは「閉じる」ボタン / Esc / Enter。外側のクリックでは閉じない (読まずに消えるのを防ぐ)。
//! 閉じたら記録は捨てる (画面に印は残さない)。
//!
//! 開閉は状態が SSoT (`dirty_guard_modal` と同じ形): ボタンは `DismissLoadReport` を積むだけで、記録が `Ready`
//! でなくなったフレームに冒頭が modal を閉じる。ほかの dialog が開いている間は出さない (`draw` の冒頭)。

use daw_ui_core::{Edit, ModalStyle, Ui};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::{Rect, RectCommand};

use crate::app::{AppData, AppEvent};
use crate::state::load_report::{ProblemList, ProblemRow};

const ID: &str = "load_report";
const PANEL_W: f32 = 760.0;
const PAD: f32 = 16.0;
const TITLE_H: f32 = 28.0;
const MSG_H: f32 = 24.0;
/// 一覧の上下の余白。
const LIST_GAP: f32 = 10.0;
const SECTION_H: f32 = 30.0;
const LINE_H: f32 = 20.0;
const DETAIL_H: f32 = 16.0;
const ROW_GAP: f32 = 6.0;
/// 「どこ」(トラック名) と「何が」(プラグイン名 / ファイル名) の列幅。残りが「なぜ」。
const PLACE_W: f32 = 150.0;
const WHAT_W: f32 = 270.0;
const BTN_W: f32 = 96.0;
const BTN_H: f32 = 28.0;
/// 一覧が長いときに panel が画面に占めてよい高さの割合 (超えた分は一覧の中で scroll)。
const MAX_SCREEN_FRACTION: f32 = 0.8;

/// 一覧に並べる 1 要素 (見出しか行)。
enum Item<'a> {
    Section(String),
    Row(&'a ProblemRow),
}

impl Item<'_> {
    fn height(&self) -> f32 {
        match self {
            Self::Section(_) => SECTION_H,
            Self::Row(row) => LINE_H + if row.detail.is_empty() { 0.0 } else { DETAIL_H } + ROW_GAP,
        }
    }
}

fn items(list: &ProblemList) -> Vec<Item<'_>> {
    let mut items = Vec::new();
    for (label, rows) in [("プラグイン", &list.plugins), ("ファイル", &list.files)] {
        if rows.is_empty() {
            continue;
        }
        items.push(Item::Section(format!("{label} ({})", rows.len())));
        items.extend(rows.iter().map(Item::Row));
    }
    items
}

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, screen: PhysicalSize) {
    // 閉じた (`DismissLoadReport`) / タブを切り替えた / 曲を差し替えた → 開く条件が消えたので閉じる。
    // ほかの dialog (同じ Open で出る復元の確認 / 読み込み中に開いた picker / 書き出し / 未保存の確認 …) が
    // 開いている間も閉じて待つ (記録は残るので、それが閉じたら出る)。この一覧は読み込みの確定で非同期に出るので
    // 重なり得るが、daw-ui は重ねた dialog の入力を裁かない (`Ui::is_other_modal_open`)。root.rs はこれを
    // 他の dialog より後に描く — 同じフレームに開いた dialog にも譲れるように。
    let list = app.cur.load_report.ready().filter(|_| !ui.is_other_modal_open(ID));
    let Some(list) = list else {
        if ui.is_modal_open(ID) {
            ui.close_modal(ID);
        }
        return;
    };
    if !ui.is_modal_open(ID) {
        ui.open_modal(ID);
    }

    let project_name = AppData::tab_label(&app.cur);
    let items = items(list);
    let content_h: f32 = items.iter().map(Item::height).sum();
    let chrome_h = PAD + TITLE_H + MSG_H + LIST_GAP * 2.0 + BTN_H + PAD;
    let max_list_h = (screen.height as f32 * MAX_SCREEN_FRACTION - chrome_h).max(LINE_H * 3.0);
    let list_h = content_h.min(max_list_h);

    let style =
        ModalStyle { close_on_outside_click: false, close_on_enter: true, ..ModalStyle::from_palette(&app.theme.core) };

    ui.modal(
        ID,
        (PANEL_W, chrome_h + list_h),
        &style,
        Some(Box::new(|| Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::DismissLoadReport)))),
        |ui, panel| {
            // 文字が乗るのは modal panel (= パレットのクローム面) なので本文インクは `text`。
            let p = ui.palette();
            let text_w = (panel.w - PAD * 2.0).max(1.0);
            ui.label_at("lr_title", "読み込めなかったものがあります", panel.x + PAD, panel.y + PAD, 16.0, p.text);
            ui.label_at_clipped(
                "lr_msg",
                &format!("プロジェクト「{project_name}」を開きましたが、次のものを読み込めませんでした。"),
                Rect { x: panel.x + PAD, y: panel.y + PAD + TITLE_H, w: text_w, h: 13.0 * 1.2 },
                13.0,
                p.text,
            );

            let list_rect = Rect { x: panel.x + PAD, y: panel.y + PAD + TITLE_H + MSG_H + LIST_GAP, w: text_w, h: list_h };
            ui.scroll_area("lr_list", list_rect, (list_rect.w, content_h), |ui, offset| {
                draw_items(ui, &items, list_rect, offset.1);
            });

            let btn = Rect { x: panel.x + panel.w - PAD - BTN_W, y: panel.y + panel.h - PAD - BTN_H, w: BTN_W, h: BTN_H };
            // `close_modal` は呼ばない (閉じるのは状態が SSoT、module doc)。
            if ui.button_at_clicked("lr_close", "閉じる", btn) {
                ui.push_edit(Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::DismissLoadReport)));
            }
        },
    );
}

/// 一覧の中身を `scroll_y` だけ上へずらして積む。見えている分だけ描く (行は数百になり得る)。
fn draw_items(ui: &mut Ui<'_, AppData>, items: &[Item<'_>], list_rect: Rect, scroll_y: f32) {
    let mut y = list_rect.y - scroll_y;
    for (i, item) in items.iter().enumerate() {
        let h = item.height();
        if y + h >= list_rect.y && y <= list_rect.y + list_rect.h {
            match item {
                Item::Section(label) => draw_section(ui, i, label, Rect { x: list_rect.x, y, w: list_rect.w, h }),
                Item::Row(row) => draw_row(ui, i, row, list_rect.x, y, list_rect.w),
            }
        }
        y += h;
    }
}

/// 見出し (「プラグイン (2)」) と、その下の区切り線。
fn draw_section(ui: &mut Ui<'_, AppData>, i: usize, label: &str, rect: Rect) {
    let p = ui.palette();
    ui.label_at(("lr_section", i), label, rect.x, rect.y + 8.0, 13.0, p.text);
    ui.push_rect(RectCommand::uniform_radius(Rect { x: rect.x, y: rect.y + rect.h - 4.0, w: rect.w, h: 1.0 }, p.border, 0.0));
}

/// 1 行: トラック名 / 名前 / 理由、補足があれば名前の列から下の行に小さく。
fn draw_row(ui: &mut Ui<'_, AppData>, i: usize, row: &ProblemRow, x: f32, y: f32, w: f32) {
    let p = ui.palette();
    let line = |x: f32, w: f32| Rect { x, y: y + 3.0, w: (w - 12.0).max(1.0), h: 13.0 * 1.2 };
    let what_x = x + PLACE_W;
    let why_x = what_x + WHAT_W;
    ui.label_at_clipped(("lr_place", i), &row.place, line(x + 4.0, PLACE_W - 4.0), 13.0, p.text_dim);
    ui.label_at_clipped(("lr_what", i), &row.what, line(what_x, WHAT_W), 13.0, p.text);
    ui.label_at_clipped(("lr_why", i), row.why, line(why_x, x + w - why_x + 12.0), 13.0, p.text_error);
    if !row.detail.is_empty() {
        ui.label_at_clipped(
            ("lr_detail", i),
            &row.detail,
            Rect { x: what_x, y: y + LINE_H, w: (x + w - what_x).max(1.0), h: 11.0 * 1.2 },
            11.0,
            p.text_dim,
        );
    }
}
