//! 日本語入力 (IME) の有効 / 無効と、候補の窓を出す位置を OS へ伝える。
//!
//! 位置は**変わったときだけ**送る。Wayland では、送るたびに compositor が IME の状態の番号を進め、番号が進む前に IME が
//! 出した確定を捨てる (input-method-v2 の `commit`、wlroots の `im_commit`)。毎フレーム送ると、打った文字がまれに消える。

use daw_ui_platform::WindowBackend;
use daw_ui_renderer::Rect;

/// 最後に送った位置と、そのときの倍率 (winit は送った時点の倍率で論理座標に直して覚える)。`None` = 無効。
/// 無効にするたびに忘れるので、同じ場所で開き直しても送り直す。窓が focus を失って戻ったときは winit が送り直す。
#[derive(Default)]
pub(super) struct ImeSync(Option<(Rect, f64)>);

#[derive(Debug, PartialEq)]
enum Step {
    Keep,
    Enable(Rect),
    Move(Rect),
    Disable,
}

impl ImeSync {
    pub(super) fn sync(&mut self, window: &impl WindowBackend, area: Option<Rect>) {
        let send = |a: Rect| window.set_ime_cursor_area(a.x.into(), a.y.into(), a.w.into(), a.h.into());
        match self.step(area, window.scale_factor()) {
            Step::Keep => {}
            Step::Enable(area) => {
                window.set_ime_allowed(true);
                send(area);
            }
            Step::Move(area) => send(area),
            Step::Disable => window.set_ime_allowed(false),
        }
    }

    fn step(&mut self, area: Option<Rect>, scale: f64) -> Step {
        let next = area.map(|a| (a, scale));
        match (std::mem::replace(&mut self.0, next), next) {
            (None, Some((area, _))) => Step::Enable(area),
            (Some(_), None) => Step::Disable,
            (last, Some((area, _))) if last != next => Step::Move(area),
            _ => Step::Keep,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 位置は変わったときと有効にし直したときだけ送る() {
        let (a, b) = (Rect { x: 10.0, y: 20.0, w: 1.0, h: 14.0 }, Rect { x: 18.0, y: 20.0, w: 1.0, h: 14.0 });
        let mut ime = ImeSync::default();
        assert_eq!(ime.step(None, 1.0), Step::Keep);
        assert_eq!(ime.step(Some(a), 1.0), Step::Enable(a));
        assert_eq!(ime.step(Some(a), 1.0), Step::Keep);
        assert_eq!(ime.step(Some(b), 1.0), Step::Move(b), "カーソルが動いた / 別の欄へ移った");
        assert_eq!(ime.step(Some(b), 2.0), Step::Move(b), "倍率が変わった");
        assert_eq!(ime.step(None, 2.0), Step::Disable);
        assert_eq!(ime.step(None, 2.0), Step::Keep);
        assert_eq!(ime.step(Some(b), 2.0), Step::Enable(b), "同じ場所で開き直した");
    }
}
