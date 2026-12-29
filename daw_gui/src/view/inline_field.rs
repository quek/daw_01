//! 他の部品の上に重ねる入力欄 (改名 / オートメーションの点の値 / 歌詞の帯の行) が、自分の上の pointer を独り占めする仕組み。
//!
//! 欄はアレンジ・Mixer・ランチャーの **後** に描くので、そのままだと先に描いた部品も同じ press を読み、欄の中を
//! ドラッグして文字を選ぶとクリップが動き、ダブルクリックで単語を選ぶとエディタが開く。daw-ui の floating region
//! として、前フレームに出した位置を背景より先に予約して止める。

use daw_ui_core::{Ui, WidgetId};
use daw_ui_renderer::Rect;

use crate::app::AppData;

/// 重ねる入力欄 (同じ値のものは同時に 1 つ)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum InlineField {
    Rename,
    AutomationValue,
    /// 歌詞の帯の欄か、曲に書けるのを待っている字 (`LyricEdit::serial`)。
    Lyric(u64),
}

#[derive(Default)]
struct Shown {
    /// 前フレームに出した欄と、見えていた範囲。
    fields: Vec<(InlineField, Rect)>,
    /// このフレームに予約した欄。
    reserved: Vec<InlineField>,
}

fn shown<'u>(ui: &'u mut Ui<'_, AppData>) -> &'u mut Shown {
    ui.widget_state(WidgetId::ROOT.child(b"inline_fields"))
}

/// 前フレームに出した欄の位置を予約する。root が背景より先、かつ他の floating window の予約より先 (= 一番下) に呼ぶ。
///
/// メニューなどの popup が開いている間は予約しない: 欄の上に重なった項目が pointer を受けられなくなる。背景への
/// 操作は popup が自分で止める。
pub(crate) fn reserve(ui: &mut Ui<'_, AppData>) {
    let popup_open = ui.has_open_popups();
    let state = shown(ui);
    state.reserved.clear();
    let fields = std::mem::take(&mut state.fields);
    if popup_open {
        return;
    }
    state.reserved.extend(fields.iter().map(|f| f.0));
    for (field, rect) in fields {
        ui.reserve_floating_region(field, rect);
    }
}

/// `rect` に出す欄 `field` を `f` で描く。
pub(crate) fn draw<'a, R>(ui: &mut Ui<'a, AppData>, field: InlineField, rect: Rect, f: impl FnOnce(&mut Ui<'a, AppData>) -> R) -> R {
    let visible = ui.hit_visible_rect(rect);
    let state = shown(ui);
    state.fields.push((field, visible));
    if state.reserved.contains(&field) { ui.with_floating_region(field, f) } else { f(ui) }
}
