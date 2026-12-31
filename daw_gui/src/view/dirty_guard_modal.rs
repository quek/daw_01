//! 未保存変更があるタブを閉じる / アプリを終了するときの確認モーダル。
//! ふつうの DAW (Ableton / Bitwig / Logic 等) と同じく「保存して閉じる (終了) /
//! 保存せず閉じる (終了) / キャンセル」 の 3 択をユーザーに選ばせる。「保存した時点に戻す」の確認も同じモーダルで、
//! こちらは「戻す / キャンセル」 の 2 択 (変更を捨てる操作なので、保存は出さない)。
//!
//! `AppData::dirty_guard` (`Option<DirtyGuardAction>`) が `Some` の間モーダルを出す。
//!
//! `Ui::modal` + `button_at_clicked` パターン (recovery_modal と同形)。
//! Esc / 外クリック / ✕ ボタンはすべて `DirtyGuardCancel` を発火し、
//! 操作を取りやめる。 Y = 保存する、 N = 保存しない (キーは `shortcuts::SHORTCUTS` が正本)。

use daw_ui_core::{Edit, ModalStyle, Ui};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, DirtyGuardAction};
use crate::view::push_event;
use crate::view::shortcuts::{CONFIRM_NO, CONFIRM_YES, shortcut_hint};

const PANEL_W: f32 = 460.0;
const PANEL_H: f32 = 176.0;
const PAD: f32 = 16.0;
const TITLE_H: f32 = 28.0;
const BTN_H: f32 = 28.0;
/// 「保存して〜 (Y)」「保存せず〜 (N)」 は長いので幅広に。
const BTN_ANSWER_W: f32 = 152.0;
const BTN_CANCEL_W: f32 = 108.0;
const BTN_GAP: f32 = 8.0;

/// ボタンの文言に、同じ答えを選べるキーを添える。
fn with_key(label: &str, shortcut: &str) -> String {
    match shortcut_hint(shortcut) {
        Some(key) => format!("{label} ({key})"),
        None => label.to_string(),
    }
}

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, _screen: PhysicalSize) {
    let Some(action) = app.ui_ephemeral.dirty_guard.as_ref() else {
        // (r.md #61) `dirty_guard` がボタン以外の経路で消えることがある
        // (自動実行の終了要求がガードごと捨てる)。ボタンの `close_modal` だけに
        // 頼ると、その場合にモーダルが開きっぱなしになって操作不能になるので、
        // 「開く条件が消えたら閉じる」を `export_overlay` と同じ形で書く。
        if ui.is_modal_open("dirty_guard") {
            ui.close_modal("dirty_guard");
        }
        return;
    };
    if !ui.is_modal_open("dirty_guard") {
        ui.open_modal("dirty_guard");
    }

    // 表示用プロジェクト名 (未保存新規は "Untitled")。 = いま破棄しようとしている
    // (未保存変更を持つ) プロジェクト。
    let project_name = AppData::tab_label(&app.cur);
    let unsaved = format!("プロジェクト「{project_name}」に保存していない変更があります。");
    // 答え = (文言、キー、選んだときの event)。左から並べ、最後が「キャンセル」。
    let save_or_not = |verb: &str| {
        vec![
            (with_key(&format!("保存して{verb}"), CONFIRM_YES), CONFIRM_YES, AppEvent::DirtyGuardSave),
            (with_key(&format!("保存せず{verb}"), CONFIRM_NO), CONFIRM_NO, AppEvent::DirtyGuardDiscard),
        ]
    };
    let (title, message, question, answers) = match action {
        DirtyGuardAction::Quit(_) => ("保存の確認", unsaved, "終了する前に保存しますか？", save_or_not("終了")),
        DirtyGuardAction::CloseTabs(_) => ("保存の確認", unsaved, "タブを閉じる前に保存しますか？", save_or_not("閉じる")),
        DirtyGuardAction::Revert => (
            "保存した時点に戻す",
            format!("プロジェクト「{project_name}」を、最後に保存した時点に戻します。"),
            "保存していない変更と、編集履歴は消えます。",
            vec![(with_key("戻す", CONFIRM_YES), CONFIRM_YES, AppEvent::DirtyGuardDiscard)],
        ),
    };
    let reverts = *action == DirtyGuardAction::Revert;

    // 暗幕 + 中央パネル + Esc/外クリックで閉じる = ui-core の既定そのものなので
    // パレットから素直に組む (r.md #48: 色を焼き込んだ const は runtime テーマを読めない)。
    let style = ModalStyle::from_palette(&app.theme.core);

    ui.modal(
        "dirty_guard",
        (PANEL_W, PANEL_H),
        &style,
        Some(Box::new(|| {
            Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::DirtyGuardCancel))
        })),
        move |ui, panel| {
            // 文字が乗るのは modal panel (= パレットのクローム面) なので本文インクは `text`。
            let p = ui.palette();

            // タイトル
            ui.label_at("dg_title", title, panel.x + PAD, panel.y + PAD, 16.0, p.text);

            // メッセージ (2 行)。 固定文だけで 329px あり、 プロジェクト名に
            // 使える余地は 115px しかない。 素の label_at だと少し長い名前で
            // パネル右端を越えて暗転 backdrop の上まで文字が伸びるので rect で切る。
            let msg_w = (PANEL_W - PAD * 2.0).max(1.0);
            ui.label_at_clipped(
                "dg_msg1",
                &message,
                Rect { x: panel.x + PAD, y: panel.y + PAD + TITLE_H, w: msg_w, h: 13.0 * 1.2 },
                13.0,
                p.text,
            );
            ui.label_at_clipped(
                "dg_msg2",
                question,
                Rect {
                    x: panel.x + PAD,
                    y: panel.y + PAD + TITLE_H + 22.0,
                    w: msg_w,
                    h: 13.0 * 1.2,
                },
                13.0,
                p.text,
            );

            // ボタン行 (下部、 右寄せ)。 主要な答えを左端に置く。
            //
            // **ここで `close_modal` を呼ばない。** 呼ぶと `Ui::modal` の close 検出が
            // 同じフレームに `on_close` (= `DirtyGuardCancel`) を積む。答えはタブを替えうるので
            // フレームの最後に効き (`push_event`)、その前に Cancel が保留を消して、答えが捨てられる。
            // 閉じるのは状態が SSoT — `dirty_guard` が `None` になったフレームに
            // この関数の冒頭が閉じる。
            let btn_y = panel.y + panel.h - PAD - BTN_H;
            let cancel_w = if reverts { BTN_ANSWER_W } else { BTN_CANCEL_W };
            let cancel_x = panel.x + panel.w - PAD - cancel_w;
            let count = answers.len();
            for (i, (label, key, event)) in answers.into_iter().enumerate() {
                let x = cancel_x - (BTN_GAP + BTN_ANSWER_W) * (count - i) as f32;
                let rect = Rect { x, y: btn_y, w: BTN_ANSWER_W, h: BTN_H };
                if ui.button_at_clicked(("dg_answer", i), &label, rect) || ui.take_shortcut(key) {
                    push_event(ui, event);
                }
            }
            // 2 択のときは N も「やめる」 (3 択の N は「保存せず〜」)。
            let cancel_label = if reverts { with_key("キャンセル", CONFIRM_NO) } else { "キャンセル".to_string() };
            if ui.button_at_clicked("dg_cancel", &cancel_label, Rect { x: cancel_x, y: btn_y, w: cancel_w, h: BTN_H })
                || (reverts && ui.take_shortcut(CONFIRM_NO))
            {
                push_event(ui, AppEvent::DirtyGuardCancel);
            }
        },
    );
}
