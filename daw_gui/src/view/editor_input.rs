//! 本体の中に出したプラグインエディタへの、pointer の行き先 (docs/plan_daw_screen_mv.md §5.5)。
//!
//! 重なり (他の窓・モーダル・開いた一覧) の判定は daw-ui の floating window に任せ、エディタの上に来たフレームだけ、
//! X 窓の座標に直して送る。押し始めたら全部のボタンを離すまで、その X 窓が受け続ける (窓の外へ出ても)。
//! ファイルのドラッグは pointer と別に届ける (自分のドラッグなら、落とすのは `runner::os_file_drag`)。
//! キーの行き先は `super::device_windows::focused`。

use std::path::PathBuf;

use daw_ui_core::{DroppedFiles, Edit, LINE_HEIGHT_PX, PointerFrame, Ui};
use daw_ui_platform::CursorIcon;
use daw_ui_platform::winit_backend::path_to_file_uri;
use daw_ui_renderer::Rect;
use editor_wire::{BTN_LEFT, BTN_RIGHT, ToShell};

use crate::app::AppData;
use crate::state::editor_panel::EditorInput;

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

fn uris(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().filter_map(|p| path_to_file_uri(p)).collect()
}

/// 1 フレームぶんの行き先を集める。
#[derive(Default)]
pub(super) struct Router {
    shown: Vec<Shown>,
    hovered: Option<Shown>,
    /// 他のアプリから、この X 窓に落とされたファイル。
    dropped: Option<(Shown, DroppedFiles)>,
}

impl Router {
    /// `window` を、その floating region の中で申告する (下から上の順)。
    pub(super) fn offer(&mut self, ui: &mut Ui<'_, AppData>, window: Shown) {
        self.shown.push(window);
        if ui.pointer().pos.is_some_and(|(x, y)| window.rect.contains(x, y)) {
            self.hovered = Some(window);
        }
        if let Some(files) = ui.take_file_drop_in_rect(window.rect) {
            self.dropped = Some((window, files));
        }
    }

    /// 前のフレームとの差を送る。
    pub(super) fn finish(self, app: &AppData, ui: &mut Ui<'_, AppData>) {
        let input = &app.ui_ephemeral.editor_input;
        let raw = ui.raw_pointer();
        if let Some((w, files)) = self.dropped {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.ui_ephemeral.editor_input.drop_files(w.xid, w.local(files.position), &files.paths);
            }));
        }
        let over = self.hovered.is_some();
        if over != input.over {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.ui_ephemeral.editor_input.over = over));
        }
        // 自分のドラッグの間は、その位置が pointer の位置 (`runner::os_file_drag`)。
        let carried = !app.ui_ephemeral.own_file_drag.is_empty();
        let files = self.hovered.filter(|_| carried).and_then(|w| Some((w.xid, w.local(raw.pos?))));
        if files != input.files {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                let ui = &mut app.ui_ephemeral;
                ui.editor_input.carry_files(files, &ui.own_file_drag);
            }));
        }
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
        let button = raw.primary_just_pressed
            || raw.primary_just_released
            || raw.secondary_just_pressed
            || raw.secondary_just_released
            || !input.others.is_empty();
        let moved = at.map(|(w, pos)| (w.xid, w.local(pos))) != input.pointer;
        let wheel = at.is_some() && raw.scroll_delta != (0.0, 0.0);
        if !(lost || moved || button || wheel) {
            return;
        }
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.ui_ephemeral.editor_input.apply(at, &raw, lost)));
    }
}

impl EditorInput {
    /// 自分のファイルのドラッグが `at` に来た (`None` = どのエディタの上でもない)。
    fn carry_files(&mut self, at: Option<(u32, (f64, f64))>, paths: &[PathBuf]) {
        let before = std::mem::replace(&mut self.files, at);
        self.outbox.push(match at {
            Some((xid, at)) if before.is_some_and(|(b, _)| b == xid) => ToShell::FilesMoved { at },
            Some((xid, at)) => ToShell::FilesEntered { xid, at, uris: uris(paths) },
            None => ToShell::FilesLeft,
        });
    }

    /// 他のアプリからのファイルが落とされた。
    fn drop_files(&mut self, xid: u32, at: (f64, f64), paths: &[PathBuf]) {
        self.outbox.push(ToShell::FilesEntered { xid, at, uris: uris(paths) });
        self.outbox.push(ToShell::FilesDropped);
    }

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
