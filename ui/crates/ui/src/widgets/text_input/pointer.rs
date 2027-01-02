//! 入力欄のマウス操作: focus の取得、カーソルを置く / 選択を伸ばす、端の外へのドラッグで横に送る。

use std::time::Duration;

use daw_ui_renderer::Rect;

use super::{TextInputState, TextInputStyle};
use crate::CursorIcon;
use crate::id::WidgetId;
use crate::text_edit::word_range;
use crate::ui::Ui;
use crate::widgets::edge_scroll;

/// ドラッグで選択を伸ばす単位 (何度目の press で始めたかで決まる)。
#[derive(Debug, Clone, Copy)]
pub(super) enum DragSelect {
    /// 固定する端から 1 文字ずつ。
    Char(usize),
    /// ダブルクリックで選んだ単語を含んだまま、単語ごと。
    Word(usize, usize),
    /// トリプルクリック: 行を選んだまま動かさない。
    Line,
}

/// 欄の外へドラッグしているときに送る速さ (px / 秒): はみ出した 1px あたりの速さと、いちばん遅い速さ。上限は画面の端の自動スクロール
/// ([`edge_scroll`]) と同じ。
const DRAG_SCROLL_PER_PX: f32 = 12.0;
const DRAG_SCROLL_MIN: f32 = 60.0;

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// 欄のマウス操作: focus の取得と、カーソル / 選択 (`placed_selection` に置く)。
    ///
    /// 全選択する欄 (`select_all_on_focus`) が focus を持っていない間は、クリック (release) で focus を取るだけ。
    /// それ以外は押した所にカーソルを置き、ドラッグで選択を伸ばす。Shift を押していれば今の選択を伸ばし、
    /// ダブルクリックは単語、トリプルクリックは行を選ぶ。
    pub(super) fn text_input_pointer(&mut self, wid: WidgetId, text: &str, rect: Rect, style: &TextInputStyle, inside: bool) {
        let pointer = self.pointer;
        let clicked = self.primary_click(wid, inside).clicked;
        let owned = self.press_owner() == Some(wid);
        if owned || self.hovers(rect) {
            self.set_cursor(CursorIcon::Text);
        }
        let had_focus = self.widget_state::<TextInputState>(wid).last_focused;
        if !had_focus && style.select_all_on_focus {
            if clicked {
                self.set_focus(wid);
            }
            return;
        }
        if !owned {
            return;
        }
        let Some((x, _)) = pointer.pos else { return };
        if pointer.primary_just_pressed && inside {
            let triple = self.take_triple_click_press_in_rect(rect).is_some();
            let double = self.take_double_click_press_in_rect(rect).is_some();
            self.text_input_layout(wid, text, had_focus, style.font_size);
            let (now, visible_w) = (self.now, style.visible_w(rect));
            let state: &mut TextInputState = self.widget_state(wid);
            let rel = (x - rect.x - style.pad_x).clamp(0.0, visible_w) + if had_focus { state.scroll_x } else { 0.0 };
            let (drag, selection) = if triple {
                (DragSelect::Line, (0, state.layout.text.len()))
            } else if double {
                let word = word_range(&state.layout.text, state.layout.char_at(rel));
                (DragSelect::Word(word.0, word.1), word)
            } else {
                let caret = state.layout.nearest(rel);
                let anchor = if pointer.modifiers.shift && had_focus { state.editor.anchor() } else { caret };
                (DragSelect::Char(anchor), (anchor, caret))
            };
            (state.drag, state.dragged_at) = (Some(drag), Some(now));
            state.placed_selection = Some(selection);
            self.set_focus(wid);
        } else {
            self.text_input_drag(wid, text, rect, style, x);
        }
        if pointer.primary_just_released {
            self.widget_state::<TextInputState>(wid).drag = None;
            // 欄の外で離しても focus は残す (host は誰も名乗らない release で focus を外す)。
            self.set_focus(wid);
        }
    }

    /// 押したまま動かしている間: x の下まで選択を伸ばす。欄の左右の外なら、見えている端まで選びながら横に送る。
    fn text_input_drag(&mut self, wid: WidgetId, text: &str, rect: Rect, style: &TextInputStyle, x: f32) {
        let focused = self.widget_state::<TextInputState>(wid).last_focused;
        self.text_input_layout(wid, text, focused, style.font_size);
        let visible_w = style.visible_w(rect);
        let now = self.now;
        let state: &mut TextInputState = self.widget_state(wid);
        let Some(drag) = state.drag else { return };
        let elapsed = state.dragged_at.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last).min(edge_scroll::MAX_STEP));
        let in_view = x - rect.x - style.pad_x;
        // 欄の外へ出た分だけ送る (左右の余白の中ではまだ送らない。余白を押しただけで文が動いて選択されてしまう)。
        let over = x - x.clamp(rect.x, rect.x + rect.w);
        let most = (state.layout.width() - visible_w).max(0.0);
        if over != 0.0 {
            let speed = (over.abs() * DRAG_SCROLL_PER_PX).clamp(DRAG_SCROLL_MIN, edge_scroll::MAX_SPEED);
            state.scroll_x = (state.scroll_x + (speed * elapsed.as_secs_f32()).copysign(over)).clamp(0.0, most);
        }
        let more = (over < 0.0 && state.scroll_x > 0.0) || (over > 0.0 && state.scroll_x < most);
        let rel = in_view.clamp(0.0, visible_w) + state.scroll_x;
        match drag {
            DragSelect::Char(anchor) => state.placed_selection = Some((anchor, state.layout.nearest(rel))),
            DragSelect::Word(lo, hi) => {
                let (start, end) = word_range(&state.layout.text, state.layout.char_at(rel));
                state.placed_selection = Some(if start < lo { (hi, start) } else { (lo, end.max(hi)) });
            }
            DragSelect::Line => {}
        }
        if more {
            // マウスが止まっていても、端に着くまで送り続ける。
            self.request_redraw();
        }
    }
}
