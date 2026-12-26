//! 本体の中に出したプラグインエディタへの、pointer とキーの行き先 (docs/plan_daw_screen_mv.md §5.5)。
//!
//! 重なり (他の窓・モーダル・開いた一覧) の判定は daw-ui の floating window に任せ、エディタの上に来たフレームだけ、
//! X 窓の座標に直して送る。押し始めたら全部のボタンを離すまで、その X 窓が受け続ける (窓の外へ出ても)。
//! キーの行き先は daw-ui の focus で決め、送るのは runner (`view::runner::editor_panels`)。

use daw_ui_core::{Edit, LINE_HEIGHT_PX, PointerFrame, Ui, WidgetId};
use daw_ui_platform::CursorIcon;
use daw_ui_renderer::Rect;
use editor_wire::{BTN_LEFT, BTN_RIGHT, ToShell};

use crate::app::AppData;
use crate::state::editor_panel::{EditorInput, EditorPanel};

/// ホイール 1 目盛りを送る単位。
const NOTCH: f32 = 120.0;

/// 画面に出ている X 窓 1 枚。
#[derive(Debug, Clone, Copy)]
pub(super) struct Shown {
    pub xid: u32,
    pub rect: Rect,
    pub scale: f32,
}

impl Shown {
    fn local(&self, (x, y): (f32, f32)) -> (f64, f64) {
        (f64::from((x - self.rect.x) / self.scale), f64::from((y - self.rect.y) / self.scale))
    }
}

/// 1 フレームぶんの行き先を集める。
#[derive(Default)]
pub(super) struct Router {
    shown: Vec<Shown>,
    hovered: Option<Shown>,
    /// 枠 (タイトルバー・角) を掴んでいるエディタの device。drag は click を消費するので、押されたことはここで知る。
    pub(super) frame_held: Option<u64>,
    /// いまキーを受けるエディタの本体の X 窓。
    key_focus: Option<u32>,
}

fn key_id(xid: u32) -> WidgetId {
    WidgetId::ROOT.child(("editor_keys", xid))
}

impl Router {
    /// `window` を、その floating region の中で申告する (下から上の順)。
    pub(super) fn offer(&mut self, ui: &Ui<'_, AppData>, window: Shown) {
        self.shown.push(window);
        if ui.pointer().pos.is_some_and(|(x, y)| window.rect.contains(x, y)) {
            self.hovered = Some(window);
        }
    }

    /// エディタ 1 つの focus。`pressed` = このフレームに、エディタの窓 (枠・角も) かメニューの上が押された。外が押される
    /// まで持ち続ける。
    pub(super) fn focus(&mut self, app: &AppData, ui: &mut Ui<'_, AppData>, device_id: u64, editor: &EditorPanel, pressed: bool) {
        if ui.is_dialog_open() {
            // Enter や Esc は確認の画面のもの。閉じれば daw-ui が focus を戻す。
            return;
        }
        let (id, raw) = (key_id(editor.xid), ui.raw_pointer());
        if app.ui_ephemeral.editor_input.focus_on_open == Some(app.dev(device_id)) {
            // 開いてから絵が出るまでの間に、文字の欄へ打ち始めていたら奪わない。
            if ui.focused_widget().is_none() {
                ui.set_focus(id);
            }
            ui.push_edit(Edit::mutate(|app: &mut AppData| app.ui_ephemeral.editor_input.focus_on_open = None));
        }
        let held = self.frame_held == Some(device_id);
        // 押している間と離したとき (daw-ui は、誰も引き取らない release で focus を外す)。
        let ours = app.ui_ephemeral.editor_input.pressed.is_some();
        if pressed || held || (ours && raw.primary_just_released && ui.is_focused(id)) {
            ui.set_focus(id);
        } else if raw.secondary_just_pressed || (raw.primary_pressed && !ours) {
            // click を消費する widget (境目・見出し) が押されたときも来るよう、押している間ずっと見る。
            ui.clear_focus_if_focused(id);
        }
        if ui.is_focused(id) {
            self.key_focus = Some(editor.xid);
        }
    }

    /// 前のフレームとの差を送る。
    pub(super) fn finish(self, app: &AppData, ui: &mut Ui<'_, AppData>) {
        let input = &app.ui_ephemeral.editor_input;
        let raw = ui.raw_pointer();
        let pressed = input.pressed.and_then(|xid| self.shown.iter().copied().find(|w| w.xid == xid));
        // 他の所で押したまま通り過ぎるドラッグは、エディタへは届けない。
        let elsewhere = pressed.is_none()
            && ((raw.primary_pressed && !raw.primary_just_pressed) || (raw.secondary_pressed && !raw.secondary_just_pressed));
        let target = pressed.or(self.hovered.filter(|_| !elsewhere));
        if target.is_some() {
            ui.set_cursor(CursorIcon::External);
        }
        let at = target.and_then(|w| Some((w, raw.pos?)));
        // 押していた窓が無くなった / pointer が窓の外で見えないまま離された。
        let lost = input.pressed.is_some() && (pressed.is_none() || (at.is_none() && !raw.primary_pressed));
        if pressed.is_some() && at.is_none() && !lost {
            return;
        }
        let key_focus = self.key_focus;
        if let Some(old) = input.key_focus.filter(|x| key_focus != Some(*x)) {
            // 見えなくなった (別のタブへ移ったなど)。戻ってきても、押されるまではキーを受けない。
            ui.clear_focus_if_focused(key_id(old));
        }
        let button = raw.primary_just_pressed
            || raw.primary_just_released
            || raw.secondary_just_pressed
            || raw.secondary_just_released
            || !input.others.is_empty();
        let moved = at.map(|(w, pos)| (w.xid, w.local(pos))) != input.pointer;
        let wheel = at.is_some() && raw.scroll_delta != (0.0, 0.0);
        if !(lost || moved || button || wheel || key_focus != input.key_focus) {
            return;
        }
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            let input = &mut app.ui_ephemeral.editor_input;
            input.key_focus = key_focus;
            input.apply(at, &raw, lost);
        }));
    }
}

impl EditorInput {
    fn apply(&mut self, at: Option<(Shown, (f32, f32))>, p: &PointerFrame, lost: bool) {
        let others = std::mem::take(&mut self.others);
        if lost {
            for code in std::mem::take(&mut self.buttons) {
                self.outbox.push(ToShell::Button { code, down: false });
            }
            self.pressed = None;
        }
        let pointer = at.map(|(w, pos)| (w.xid, w.local(pos)));
        if pointer != self.pointer {
            self.pointer = pointer;
            self.outbox.push(ToShell::Pointer(pointer));
        }
        let Some((w, _)) = at else { return };
        self.origin = (w.rect.x, w.rect.y, w.scale);
        for (code, pressed, released) in [
            (BTN_LEFT, p.primary_just_pressed, p.primary_just_released),
            (BTN_RIGHT, p.secondary_just_pressed, p.secondary_just_released),
        ] {
            // 1 フレームに両方あれば、押していたときは「離してまた押した」、いなければ「押して離した」。
            let held = self.buttons.contains(&code);
            for down in if held { [false, true] } else { [true, false] } {
                if if down { pressed } else { released } {
                    self.button(w.xid, code, down);
                }
            }
            // 重いフレームの間に 3 回以上変わると、上の順は実際と逆に終わる。
            if pressed || released {
                self.button(w.xid, code, if code == BTN_LEFT { p.primary_pressed } else { p.secondary_pressed });
            }
        }
        for (code, down) in others {
            self.button(w.xid, code, down);
        }
        let (dx, dy) = p.scroll_delta;
        if self.smooth_wheel {
            if (dx, dy) != (0.0, 0.0) {
                let px = |v: f32| f64::from(-v / w.scale);
                self.outbox.push(ToShell::Scroll { x: px(dx), y: px(dy) });
            }
            return;
        }
        let notch = |px: f32| (-px / LINE_HEIGHT_PX * NOTCH).round() as i32;
        let (x120, y120) = (notch(dx), notch(dy));
        if (x120, y120) != (0, 0) {
            self.outbox.push(ToShell::Wheel { x120, y120 });
        }
    }

    /// ボタン 1 つの変化 (もうその状態なら何もしない)。
    fn button(&mut self, xid: u32, code: u32, down: bool) {
        if self.buttons.contains(&code) == down {
            return;
        }
        if down {
            self.pressed.get_or_insert(xid);
            self.buttons.push(code);
        } else {
            self.buttons.retain(|c| *c != code);
            if self.buttons.is_empty() {
                self.pressed = None;
            }
        }
        self.outbox.push(ToShell::Button { code, down });
    }

    /// 溜めた入力を送る。
    pub(crate) fn flush(&mut self) {
        for msg in self.outbox.drain(..) {
            crate::editor_link::send_input(&msg);
        }
    }
}
