//! 入力メソッド (fcitx5) の変換の窓の置き場所。
//!
//! 入力欄の位置を XIM に伝えないプラグイン (GLFW の `XIMPreeditNothing`。VCV Rack など) では、fcitx5 は窓の左下の
//! すぐ下に出す。プラグインの窓はエディタいっぱいなので、エディタの外、入力欄から離れた所になる。
//! そのときだけ、最後に押した所 (入力欄か、入力欄のあるメニューを開いた所) の近くへ寄せる。

use editor_wire::BTN_RIGHT;
use smithay::utils::{Logical, Rectangle};
use smithay::xwayland::X11Surface;

use crate::shell::Shell;

/// 変換の窓のために空けておく高さ (候補が出ると下へ伸びる)。
const ROOM: i32 = 160;
/// 押した入力欄を覆わない間。
const BELOW_FIELD: i32 = 24;
const ABOVE_FIELD: i32 = 16;
/// 右クリックはメニューが下へ開くので、その先頭にある入力欄の分も離す。
const BELOW_MENU_FIELD: i32 = 72;

/// 最後にボタンを押した所。
pub(crate) struct Press {
    /// 押した窓が属するエディタの本体。
    editor: u32,
    /// その左上から。
    at: (i32, i32),
    button: u32,
}

pub(crate) fn is_ime(x11: &X11Surface) -> bool {
    x11.class() == "fcitx"
}

impl Shell {
    pub(crate) fn note_press(&mut self, button: u32) {
        let (Some(window), Some(ptr)) = (self.pointer_target.clone(), self.seat.get_pointer()) else { return };
        if is_ime(&window) {
            return;
        }
        let editor = self.root_of(window.window_id());
        let Some(origin) = self.window_geometry(editor) else { return };
        let (own, at) = (window.last_configure().loc, ptr.current_location().to_i32_round::<i32>());
        self.last_press =
            Some(Press { editor, at: (own.x + at.x - origin.loc.x, own.y + at.y - origin.loc.y), button });
    }

    fn window_geometry(&self, xid: u32) -> Option<Rectangle<i32, Logical>> {
        self.wins.iter().find(|w| w.xid == xid).map(|w| w.x11.last_configure())
    }

    /// popup `x11` を出す所 (親 `parent` の左上から)。変換の窓がエディタの下へはみ出すとき以外は、X の位置のまま。
    pub(crate) fn popup_place_for(
        &self,
        x11: &X11Surface,
        geo: Rectangle<i32, Logical>,
        parent: u32,
        pgeo: Rectangle<i32, Logical>,
    ) -> (i32, i32) {
        let given = (geo.loc.x - pgeo.loc.x, geo.loc.y - pgeo.loc.y);
        let root = self.root_of(parent);
        let Some(editor) = self.window_geometry(root).filter(|_| is_ime(x11)) else { return given };
        if geo.loc.y + geo.size.h <= editor.loc.y + editor.size.h {
            return given;
        }
        let inside = |(x, y): (i32, i32)| (0..editor.size.w).contains(&x) && (0..editor.size.h).contains(&y);
        let press = self.last_press.as_ref().filter(|p| p.editor == root && inside(p.at)).map(|p| (p.at, p.button));
        let (x, y) = place_near(press, (geo.size.w, geo.size.h), (editor.size.w, editor.size.h));
        (editor.loc.x + x - pgeo.loc.x, editor.loc.y + y - pgeo.loc.y)
    }
}

/// 押した所のすぐ下 (エディタの左上から)。下に入らなければ上。
fn place_near(press: Option<((i32, i32), u32)>, size: (i32, i32), editor: (i32, i32)) -> (i32, i32) {
    let room = size.1.max(ROOM);
    let Some(((x, y), button)) = press else { return (0, (editor.1 - room).max(0)) };
    let below = y + if button == BTN_RIGHT { BELOW_MENU_FIELD } else { BELOW_FIELD };
    let y = if below + room <= editor.1 { below } else { (y - ABOVE_FIELD - room).max(0) };
    (x.min(editor.0 - size.0).max(0), y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_stays_inside_the_editor_and_off_the_press() {
        let editor = (1000, 700);
        for size in [(200, 34), (300, 300)] {
            for at in [(300, 100), (990, 690), (0, 350), (500, 0)] {
                for button in [editor_wire::BTN_LEFT, BTN_RIGHT] {
                    let (x, y) = place_near(Some((at, button)), size, editor);
                    assert!(x >= 0 && y >= 0 && x + size.0 <= editor.0 && y + size.1 <= editor.1, "{at:?} → {x},{y}");
                    assert!(at.1 < y || at.1 >= y + size.1, "{at:?} を覆う: {y}");
                }
            }
            let (_, y) = place_near(None, size, editor);
            assert!(y + size.1 <= editor.1);
        }
    }
}
