//! 左ボタンを押している間だけ効くもの (ランチャーの ▶ / ピアノロールの鍵盤レーン) の「離し」。
//!
//! 離しを、押した widget の描画の中だけで待つと、押したまま別のタブへ替えた・段を閉じたときに取り落とし、
//! Gate / Repeat のセルや鍵盤の音が握られたまま鳴り続ける。押した側は [`HeldPress`] を [`hold`] で預け、root が
//! 毎フレーム呼ぶ [`release`] が、離したのを見て届ける。

use daw_ui_core::{Edit, Ui, WidgetId};

use crate::app::AppData;
use crate::state::HeldPress;

fn slot<'a>(ui: &'a mut Ui<'_, AppData>) -> &'a mut Option<HeldPress> {
    ui.widget_state(WidgetId::ROOT.child(b"mouse_hold"))
}

/// 左ボタンで押した `press` を、離すまで預かる。押している間に預け直したら、前のものは届けない。
pub fn hold(ui: &mut Ui<'_, AppData>, press: HeldPress) {
    if ui.raw_pointer().primary_pressed {
        *slot(ui) = Some(press);
    } else {
        // 押して離したのが同じフレーム (重いフレーム)。`release` は、このフレームではもう済んでいる。
        send(ui, press);
    }
}

/// 離していたら届ける。プロジェクトの部品を描く前に **毎フレーム** 呼ぶ。浮かぶ窓の上で離したのも見えるように、生の
/// ポインタで見る。
pub fn release(ui: &mut Ui<'_, AppData>) {
    let pointer = ui.raw_pointer();
    // 新しい press が来たフレームなら、前の press はもう離している。
    if (!pointer.primary_pressed || pointer.primary_just_pressed)
        && let Some(press) = slot(ui).take()
    {
        send(ui, press);
    }
}

fn send(ui: &mut Ui<'_, AppData>, press: HeldPress) {
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.release(press)));
}

#[cfg(test)]
mod tests {
    use daw_ui_core::{FrameInput, PointerFrame, UiHost};
    use daw_ui_platform::PhysicalSize;
    use daw_ui_renderer::{Rect, Scene};

    use super::*;
    use crate::app::AppEvent;

    const WINDOW: Rect = Rect { x: 100.0, y: 0.0, w: 100.0, h: 100.0 };

    /// 手前に窓が浮かぶ画面を 1 フレーム回す。`press` = このフレームに、2 つを撃つものを押した (グループの行の ▶)。離しが
    /// 1 つ届くたびに 1 本増えるトラックの数を返す。
    fn frame(host: &mut UiHost<AppData>, app: &mut AppData, pointer: PointerFrame, press: bool) -> usize {
        let screen = PhysicalSize { width: 200, height: 100 };
        host.frame(app, &mut Scene::new(), screen, FrameInput { pointer, ..FrameInput::default() }, |app, ui| {
            ui.reserve_floating_region("window", WINDOW);
            release(ui);
            if press {
                let releases = vec![AppEvent::AddInstrumentTrack, AppEvent::AddInstrumentTrack];
                hold(ui, HeldPress { project: app.pk(), releases });
            }
        });
        app.cur.song_doc.song().tracks.len()
    }

    /// 浮かぶ窓の上で離しても、押して離したのが 1 フレームでも、離しと次の press が 1 フレームに届いても、離しは 1 回ずつ
    /// 届く (取り落とすと、Gate のセルが鳴り続ける)。
    #[test]
    fn every_press_is_released_once() {
        let mut app = crate::test_support::headless_app();
        let mut host = UiHost::no_redraw();
        let before = app.cur.song_doc.song().tracks.len();
        let over_window = PointerFrame { pos: Some((150.0, 50.0)), ..PointerFrame::default() };
        let held = PointerFrame { primary_pressed: true, ..over_window };
        let pressed = PointerFrame { primary_just_pressed: true, ..held };
        let released = PointerFrame { primary_just_released: true, ..over_window };

        let frames = [
            (pressed, true, 0),
            (held, false, 0),
            (released, false, 1),
            (over_window, false, 1),
            // 押して離したのが 1 フレーム。
            (PointerFrame { primary_just_pressed: true, ..released }, true, 2),
            (over_window, false, 2),
            // 離しと次の press が 1 フレーム。
            (pressed, true, 2),
            (PointerFrame { primary_just_released: true, ..pressed }, true, 3),
            (released, false, 4),
        ];
        for (i, (pointer, press, releases)) in frames.into_iter().enumerate() {
            assert_eq!(frame(&mut host, &mut app, pointer, press), before + 2 * releases, "{i} フレーム目");
        }
    }
}
