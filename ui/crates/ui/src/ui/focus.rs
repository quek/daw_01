//! キーを受けるもの (focus): 文字の欄などの widget と、それが乗っている floating window ([`crate::floating`])。
//!
//! 窓の focus は widget の focus より長く続く: 窓の上を押すと取り、中の欄の入力を終えても、別の窓か背景を押すまで持つ。
//! popup と dialog は窓の focus を動かさない (閉じるときに戻すのは欄の focus だけ)。
//!
//! 押した結果は **フレームの終わり** に効く: 同じフレームに届いたキーと IME の確定は、押す前に focus を持っていた欄のもの。

use std::hash::Hash;

use super::{Ui, UiHost};
use crate::floating::floating_window_id;
use crate::id::WidgetId;
use crate::input::PointerFrame;

/// キーを受けるもの。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Focus {
    /// キー入力の配り先。
    pub(super) widget: Option<WidgetId>,
    /// focus を持つ窓。`None` = 背景。
    pub(super) window: Option<WidgetId>,
}

impl<M: ?Sized + 'static> UiHost<M> {
    /// 現在キーボードフォーカスを持つ widget の ID。
    pub fn focused_widget(&self) -> Option<WidgetId> {
        self.focused.widget
    }

    /// [`Ui::focused_floating_window`] の、直前の `frame()` が終わった時点の値。
    #[must_use]
    pub fn focused_floating_window(&self) -> Option<WidgetId> {
        self.focused.window.filter(|_| !self.dialog_open())
    }
}

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// いま focus を持つ widget (このフレームに変わったなら、変わった後の値)。
    #[must_use]
    pub fn focused_widget(&self) -> Option<WidgetId> {
        self.pending_focus.widget
    }

    /// `wid` が現在キーボードフォーカスを持っているか。
    ///
    /// 同フレーム内で `set_focus` が呼ばれた場合の効果も反映する (= 描画用に
    /// 「クリックと同時にフォーカス枠を出す」ような遅延の無い見た目を作る)。
    pub fn is_focused(&self, wid: WidgetId) -> bool {
        self.pending_focus.widget == Some(wid)
    }

    /// `wid` をキーボードフォーカスに設定する。
    /// `is_focused` には即時反映され、次フレーム以降のキー入力配信もこの widget に向く。
    ///
    /// 窓の focus も、いま描いている窓へ移る。popup の中の欄が取っても、窓の focus は動かない。
    pub fn set_focus(&mut self, wid: WidgetId) {
        self.focus_with_window(wid);
        self.focus_changed_this_frame = true;
    }

    /// このフレームに離しても、欄の focus を外さない (誰も名乗らない所で離すと外れる、[`Self::commit_focus`])。
    pub(crate) fn keep_focus(&mut self) {
        self.focus_changed_this_frame = true;
    }

    fn focus_with_window(&mut self, wid: WidgetId) {
        if !self.drawing_in_popup {
            self.move_window_focus(self.floating.drawing_window());
        }
        self.pending_focus.widget = Some(wid);
    }

    /// 自身がフォーカスを持っているならクリアする (窓の focus は残る)。
    /// 持っていないときは no-op (他 widget のフォーカスを誤って消さない)。
    pub fn clear_focus_if_focused(&mut self, wid: WidgetId) {
        if self.pending_focus.widget == Some(wid) {
            self.restore_focus(None);
        }
    }

    /// 欄の focus だけを替える。popup を閉じた後始末 (開く前の欄に戻す) と、Tab / 矢印の移動
    /// (移った先が窓の中なら、次に描いたときに [`Self::focusable`] が窓も移す)。
    pub(crate) fn restore_focus(&mut self, widget: Option<WidgetId>) {
        self.pending_focus.widget = widget;
        self.focus_changed_this_frame = true;
    }

    /// 入力の途中のもの (欄の focus と打ちかけの文字・押したままのボタン・掴んでいるドラッグ) を、これより後に描く部品へ
    /// 引き継がない。
    ///
    /// 別の文書へ切り替えたフレームに、文書の部品を描く前に呼ぶ。呼ばないと、新しい文書にある同じ id の部品が、前の文書に
    /// 向けた入力を続けて書き込む。運んでいる札 ([`Ui::begin_drag`]) は残る (切り替えた先へ落とせる)。
    pub fn drop_ongoing_input(&mut self) {
        self.ongoing_input_dropped = true;
        self.pointer_claims.end_press();
        self.focused = Focus::default();
        self.move_window_focus(None);
        self.restore_focus(None);
    }

    /// 自身を Tab / arrow focus traversal の対象として登録する。
    /// 登場順で Tab next / Shift+Tab prev、arrow は方向別の最近傍移動。
    ///
    /// M14 Phase 94 (daw_01 #065): 真のモーダル中の background widget は登録しない。
    /// これにより Tab traversal の対象が modal panel 内 (`drawing_in_dialog == true`) の
    /// widget のみになり、background へ focus が漏れない。
    pub fn focusable(&mut self, wid: WidgetId, rect: daw_ui_renderer::Rect) {
        if self.keyboard_blocked_by_modal() {
            return;
        }
        if self.is_focused(wid) {
            self.focus_with_window(wid);
        }
        self.focus_order.push((wid, rect));
    }

    /// focus を持つ窓の id ([`floating_window_id`])。背景が持っていれば `None`。
    ///
    /// フレームの頭の値で、フレームの間は変わらない (このフレームのキーは、頭で focus を持っていたもののもの)。確認の画面
    /// (dialog) が開いている間は、キーは dialog のものなので `None`。閉じれば元の窓に戻る。
    #[must_use]
    pub fn focused_floating_window(&self) -> Option<WidgetId> {
        self.focused.window.filter(|_| !self.modal_capturing_keyboard)
    }

    /// `id` の窓に focus を渡す (利用者が開いた窓。押さなくてもキーが効く)。窓は
    /// [`Ui::floating_region_takes_focus`] で予約しておく。
    pub fn focus_floating_window(&mut self, id: impl Hash) {
        self.move_window_focus(Some(floating_window_id(id)));
        self.focus_changed_this_frame = true;
    }

    /// 窓の focus を `window` へ移す。元の窓の欄からは外れ、popup が閉じても戻らない。開いているモーダルの中の欄は残す。
    fn move_window_focus(&mut self, window: Option<WidgetId>) {
        if self.pending_focus.window == window {
            return;
        }
        self.pending_focus = Focus { widget: self.pending_focus.widget.filter(|_| self.modal_capturing), window };
        for popup in self.open_popups.values_mut() {
            popup.prev_focus = None;
        }
    }

    /// このフレームの終わりの focus。`pointer` = popup や widget が消費する前の、このフレームの入力。
    pub(super) fn commit_focus(&mut self, pointer: PointerFrame) -> Focus {
        if pointer.primary_just_released && !self.focus_changed_this_frame {
            // 誰も名乗らない click = フォーカス可能でない場所がクリックされた。
            self.pending_focus.widget = None;
        }
        // モーダルと overlay の上の press は、背後の窓の focus を動かさない。
        if (pointer.primary_just_pressed || pointer.secondary_just_pressed) && !self.modal_capturing {
            self.move_window_focus(self.pressed_floating_window());
        }
        if self.pending_focus.window.is_some_and(|w| !self.floating.is_window_shown(w)) {
            // 閉じた / 別の画面へ移った。戻ってきても、押すまでは持たない。
            self.move_window_focus(None);
        }
        self.pending_focus
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, PhysicalSize};
    use daw_ui_renderer::{Rect, Scene};

    use super::*;
    use crate::edit::Edit;
    use crate::input::{FrameInput, ImeEvent};

    const SCREEN: PhysicalSize = PhysicalSize { width: 400, height: 400 };
    const A: Rect = Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };
    const B: Rect = Rect { x: 120.0, y: 0.0, w: 100.0, h: 100.0 };
    /// `A` の外にある、`A` の一部。
    const A_GRIP: Rect = Rect { x: 0.0, y: 100.0, w: 20.0, h: 20.0 };
    /// focus を持たない窓。
    const PLAIN: Rect = Rect { x: 240.0, y: 0.0, w: 100.0, h: 100.0 };
    /// `A` の中の欄。
    const FIELD: Rect = Rect { x: 10.0, y: 10.0, w: 80.0, h: 20.0 };
    const BACKGROUND: (f32, f32) = (300.0, 300.0);

    #[derive(Default)]
    struct Host {
        ui: UiHost<String>,
        /// 欄の中身。
        text: String,
        /// 出さない窓。
        hidden: Option<&'static str>,
    }

    impl Host {
        /// 窓 `a` (欄と掴み所つき)・`b`・`plain` を出して 1 フレーム回す。`extra` は最後に描く。
        fn frame(&mut self, input: FrameInput, extra: impl Fn(&mut Ui<'_, String>)) {
            let hidden = self.hidden;
            let shown = |id: &str| hidden != Some(id);
            self.ui.frame(&mut self.text, &mut Scene::new(), SCREEN, input, |text, ui| {
                for (id, rect) in [("a", A), ("b", B)] {
                    if shown(id) {
                        if ui.floating_region_has_popup(id) {
                            ui.reserve_floating_region_exclusive(id, Rect { x: 0.0, y: 0.0, w: 400.0, h: 400.0 });
                        } else {
                            ui.reserve_floating_region(id, rect);
                        }
                        ui.floating_region_takes_focus(id, id);
                    }
                }
                if shown("a") {
                    ui.reserve_floating_region("a_grip", A_GRIP);
                    ui.floating_region_takes_focus("a_grip", "a");
                }
                ui.reserve_floating_region("plain", PLAIN);
                if shown("a") {
                    ui.with_floating_region("a", |ui| {
                        ui.text_input_at("field", FIELD, text, &ui.text_input_style(), |new| {
                            Edit::mutate(move |text: &mut String| *text = new)
                        });
                        ui.popup_layer("a_menu", |_| {});
                    });
                    ui.with_floating_region("a_grip", |_| {});
                }
                if shown("b") {
                    ui.with_floating_region("b", |_| {});
                }
                ui.with_floating_region("plain", |_| {});
                extra(ui);
            });
        }

        fn idle(&mut self) {
            self.frame(FrameInput::default(), |_| {});
        }

        /// 押して、次のフレームで離す。
        fn click(&mut self, pos: (f32, f32)) {
            self.frame(press(pos), |_| {});
            self.frame(release(pos), |_| {});
        }

        fn key(&mut self, physical_key: PhysicalKey, text: Option<&str>) {
            let key = KeyEvent { physical_key, state: ElementState::Pressed, repeat: false, text: text.map(Into::into) };
            self.frame(FrameInput { keyboard: vec![key], ..FrameInput::default() }, |_| {});
        }

        fn focused(&self, id: &str) -> bool {
            self.ui.focused_floating_window() == Some(floating_window_id(id))
        }
    }

    fn press(pos: (f32, f32)) -> FrameInput {
        let pointer = PointerFrame { pos: Some(pos), primary_just_pressed: true, primary_pressed: true, ..PointerFrame::default() };
        FrameInput { pointer, ..FrameInput::default() }
    }

    fn release(pos: (f32, f32)) -> FrameInput {
        let pointer = PointerFrame { pos: Some(pos), primary_just_released: true, ..PointerFrame::default() };
        FrameInput { pointer, ..FrameInput::default() }
    }

    fn secondary(pos: (f32, f32)) -> FrameInput {
        let pointer = PointerFrame { pos: Some(pos), secondary_just_pressed: true, secondary_pressed: true, ..PointerFrame::default() };
        FrameInput { pointer, ..FrameInput::default() }
    }

    fn center(r: Rect) -> (f32, f32) {
        (r.x + r.w * 0.5, r.y + r.h * 0.5)
    }

    /// 押した窓が、離した後も持ち続ける。別の窓・focus を持たない窓・背景を押すと移る。右ボタンでも同じ。
    #[test]
    fn the_last_pressed_window_has_the_focus() {
        let mut h = Host::default();
        h.idle();
        assert_eq!(h.ui.focused_floating_window(), None, "開いただけでは持たない");
        h.click(center(A));
        assert!(h.focused("a"));
        h.idle();
        assert!(h.focused("a"));
        h.click(center(B));
        assert!(h.focused("b") && !h.focused("a"));
        h.frame(secondary(center(A)), |_| {});
        assert!(h.focused("a"));
        for outside in [center(PLAIN), BACKGROUND] {
            h.click(center(A));
            h.click(outside);
            assert_eq!(h.ui.focused_floating_window(), None, "{outside:?}");
        }
    }

    /// 窓の外にはみ出した部分を押しても、窓が持つ。
    #[test]
    fn a_part_outside_the_window_belongs_to_the_window() {
        let mut h = Host::default();
        h.click(center(A_GRIP));
        assert!(h.focused("a"));
    }

    /// 中の欄が入力を終えても (Esc / 欄の外を押す)、窓は持ち続ける。
    #[test]
    fn the_window_outlives_the_field_in_it() {
        let end = |how: &str| {
            let mut h = Host::default();
            // Esc を shortcut にせず、欄へ届ける。
            h.ui.shortcut_map_mut().unbind("escape");
            h.idle();
            h.click(center(FIELD));
            assert!(h.focused("a") && h.ui.is_typing(), "{how}");
            h.key(PhysicalKey::Char('a'), Some("a"));
            assert_eq!(h.text, "a", "{how}");
            match how {
                "esc" => h.key(PhysicalKey::Escape, None),
                _ => h.click((50.0, 80.0)),
            }
            h.idle();
            assert!(h.focused("a"), "{how}");
            assert_eq!(h.ui.focused_widget(), None, "{how}");
        };
        end("esc");
        end("press in the window");
    }

    /// 欄に focus があるまま別の窓を押すと、同じフレームに届いた IME の確定まで欄に入ってから移る。
    #[test]
    fn a_press_elsewhere_takes_effect_after_the_field_got_its_input() {
        let mut h = Host::default();
        h.idle();
        h.click(center(FIELD));
        h.frame(FrameInput { ime: vec![ImeEvent::Commit("か".into())], ..press(center(B)) }, |_| {});
        assert_eq!(h.text, "か");
        assert!(h.focused("b"));
        assert_eq!(h.ui.focused_widget(), None);
    }

    /// 背景の欄が focus を取ると (キーで始めた改名など)、窓は失う。
    #[test]
    fn a_field_in_the_background_takes_the_focus_from_the_window() {
        let mut h = Host::default();
        h.click(center(A));
        h.frame(FrameInput::default(), |ui| {
            ui.text_input_at_focused("rename", Rect { x: 0.0, y: 200.0, w: 50.0, h: 20.0 }, "", &ui.text_input_style(), |_| {
                Edit::mutate(|_: &mut String| {})
            });
        });
        assert_eq!(h.ui.focused_floating_window(), None);
        assert!(h.ui.is_typing());
    }

    /// 窓の中の popup は、開いている間も、外を押して閉じても、窓が持つ。
    #[test]
    fn a_menu_opened_in_the_window_keeps_the_window_focused() {
        let mut h = Host::default();
        h.click(center(A));
        let open = |ui: &mut Ui<'_, String>| {
            ui.with_floating_region("a", |ui| ui.open_popup("a_menu", Rect { x: 0.0, y: 0.0, w: 200.0, h: 200.0 }, true));
        };
        h.frame(FrameInput::default(), open);
        assert!(h.focused("a"));
        h.click(BACKGROUND);
        assert!(!h.ui.has_open_popups());
        assert!(h.focused("a"), "この click は popup を閉じただけ");
        h.click(BACKGROUND);
        assert!(!h.focused("a"));
    }

    /// dialog の間はどの窓も持たず、閉じると元の窓に戻る。dialog の中の欄が取っても、上を押しても同じ。
    #[test]
    fn a_dialog_suspends_the_window_focus() {
        let mut h = Host::default();
        h.click(center(A));
        let style = crate::ModalStyle::from_palette(&crate::Palette::dark());
        let dialog = |ui: &mut Ui<'_, String>| {
            ui.modal("dialog", (100.0, 100.0), &style, None, |ui, panel| {
                ui.text_input_at_focused("name", Rect { h: 20.0, ..panel }, "", &ui.text_input_style(), |_| {
                    Edit::mutate(|_: &mut String| {})
                });
            });
        };
        h.frame(FrameInput::default(), |ui| ui.open_modal("dialog"));
        assert_eq!(h.ui.focused_floating_window(), None);
        h.frame(FrameInput::default(), dialog);
        assert!(h.ui.is_typing());
        h.frame(press((200.0, 200.0)), dialog);
        h.frame(release((200.0, 200.0)), dialog);
        assert_eq!(h.ui.focused_floating_window(), None);
        h.frame(FrameInput::default(), |ui| {
            assert_eq!(ui.focused_floating_window(), None);
            ui.close_modal("dialog");
        });
        assert!(h.focused("a"));
        assert_eq!(h.ui.focused_widget(), None);
    }

    /// 背景を押して開いた popup は、閉じても、押す前に入力していた窓の中の欄へは戻さない。
    #[test]
    fn a_popup_opened_by_a_press_outside_does_not_give_the_field_back() {
        let mut h = Host::default();
        h.click(center(FIELD));
        assert!(h.ui.is_typing());
        // press と release が 1 フレームに収まった click。
        let click = FrameInput { pointer: PointerFrame { primary_just_released: true, ..press(BACKGROUND).pointer }, ..FrameInput::default() };
        h.frame(click, |ui| ui.open_popup("menu", Rect { x: 300.0, y: 300.0, w: 50.0, h: 50.0 }, true));
        h.frame(FrameInput::default(), |ui| ui.close_popup("menu"));
        assert_eq!((h.ui.focused_floating_window(), h.ui.focused_widget()), (None, None));
    }

    /// Tab で移っても窓は focus を失わず、移った先の欄がある窓 (無ければ背景) が持つ。
    #[test]
    fn moving_by_tab_brings_the_window_along() {
        let mut h = Host::default();
        let [inside, outside] = [b"in", b"ou"].map(|id| WidgetId::ROOT.child(id));
        let fields = move |ui: &mut Ui<'_, String>| {
            ui.with_floating_region("b", |ui| ui.focusable(inside, B));
            ui.focusable(outside, Rect { x: 0.0, y: 200.0, ..B });
        };
        let tab = || {
            let key = KeyEvent { physical_key: PhysicalKey::Tab, state: ElementState::Pressed, repeat: false, text: None };
            FrameInput { keyboard: vec![key], ..FrameInput::default() }
        };
        for (at, window) in [(inside, Some(floating_window_id("b"))), (outside, None)] {
            h.frame(tab(), fields);
            h.frame(FrameInput::default(), fields);
            assert_eq!((h.ui.focused_widget(), h.ui.focused_floating_window()), (Some(at), window));
        }
        h.click(center(B));
        h.frame(tab(), fields);
        assert!(h.focused("b"), "同じ窓の中の移動");
    }

    /// 出なくなった窓は失い、また出ても、押すか渡されるまで持たない。
    #[test]
    fn a_window_that_disappears_loses_the_focus() {
        let mut h = Host::default();
        h.click(center(FIELD));
        h.hidden = Some("a");
        h.idle();
        assert_eq!((h.ui.focused_floating_window(), h.ui.focused_widget()), (None, None));
        h.hidden = None;
        h.idle();
        assert!(!h.focused("a"));
        h.frame(FrameInput::default(), |ui| ui.focus_floating_window("a"));
        h.idle();
        assert!(h.focused("a"), "開いた側が渡せば、押さなくても持つ");
    }

    /// フレームの間は、フレームの頭の答えのまま変わらない (このフレームのキーは、押す前の窓のもの)。
    #[test]
    fn the_answer_does_not_change_during_the_frame() {
        let mut h = Host::default();
        h.click(center(A));
        let seen = Cell::new(None);
        h.frame(press(center(B)), |ui| seen.set(ui.focused_floating_window()));
        assert_eq!(seen.get(), Some(floating_window_id("a")));
        assert!(h.focused("b"));
    }
}
