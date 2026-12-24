//! 部品の説明の吹き出し。しばらくカーソルを置くと部品の下に出る (ボタンの説明、タブのファイルのパス)。
//!
//! 部品は描くときに [`show`] で自分の矩形と文言を渡すだけで、描画は root の最後の [`draw`] が 1 回だけ行う
//! (その場で描くと、後から描く隣の部品の下に隠れる)。

use std::borrow::Cow;
use std::time::{Duration, Instant};

use daw_ui_core::{Ui, WidgetId};
use daw_ui_renderer::Rect;

use super::shortcuts::{description, shortcut_hint};
use crate::app::AppData;

/// 吹き出しが出るまでの hover 時間。
const DELAY: Duration = Duration::from_millis(600);
const FONT: f32 = 11.0;

#[derive(Default)]
struct HintState {
    /// このフレームにカーソルが乗っている部品。[`draw`] が取り出す。
    hovered: Option<(Rect, Cow<'static, str>)>,
    /// 待ちを数えている部品と、乗った時刻。押したら時刻が `None` (離れるまで出さない)。
    since: Option<(Rect, Option<Instant>)>,
}

fn state_id() -> WidgetId {
    WidgetId::ROOT.child(b"control_hint")
}

/// `rect` の部品の説明。`text` はカーソルが乗っているときだけ作る。
pub(crate) fn show_with(ui: &mut Ui<'_, AppData>, rect: Rect, text: impl FnOnce() -> Option<Cow<'static, str>>) {
    if ui.pointer().pos.is_some_and(|(x, y)| rect.contains(x, y))
        && let Some(text) = text()
    {
        ui.widget_state::<HintState>(state_id()).hovered = Some((rect, text));
    }
}

pub(crate) fn show(ui: &mut Ui<'_, AppData>, rect: Rect, text: &'static str) {
    show_with(ui, rect, || Some(text.into()));
}

/// ショートカットと同じことをする部品の説明。文言とキーはショートカット一覧から引く。
pub(crate) fn show_shortcut(ui: &mut Ui<'_, AppData>, rect: Rect, name: &str) {
    show_with(ui, rect, || shortcut_text(name).map(Cow::Owned));
}

fn shortcut_text(name: &str) -> Option<String> {
    Some(format!("{}  [{}]", description(name)?, shortcut_hint(name)?))
}

/// 吹き出しを描く。root の最後に呼ぶ。
pub(crate) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let now = app.ui_ephemeral.frame_now;
    let blocked = ui.has_open_popups() || ui.dragging_kind().is_some();
    let pressed = ui.pointer().primary_pressed || ui.pointer().secondary_pressed;
    let st: &mut HintState = ui.widget_state(state_id());
    let Some((rect, text)) = st.hovered.take().filter(|_| !blocked) else {
        st.since = None;
        return;
    };
    let mut since = match st.since {
        Some((r, since)) if r == rect => since,
        _ => Some(now),
    };
    if pressed {
        since = None;
    }
    st.since = Some((rect, since));
    let Some(since) = since else { return };
    if now.duration_since(since) < DELAY {
        // 出るまでの間だけ描き続ける (出たあとも要求するとアイドルの省電力が効かない)。
        ui.request_redraw();
        return;
    }
    let core = &app.theme.core;
    let w = ui.measure_text(&text, FONT) + 16.0;
    // 画面の右端からはみ出さない。
    let x = rect.x.min((ui.screen().width as f32 - w - 4.0).max(0.0));
    let tip = Rect { x, y: rect.y + rect.h + 4.0, w, h: 20.0 };
    ui.panel_with_border("control_hint_bg", tip, core.panel_raised, core.border, 1.0, 3.0);
    ui.label_at("control_hint", &text, tip.x + 8.0, tip.y + 4.0, FONT, core.text);
}

#[cfg(test)]
mod tests {
    use super::shortcut_text;

    /// 名前で引くので、ショートカットの改名で説明が黙って消えないようにする。
    #[test]
    fn transport_hints_resolve() {
        for name in ["daw.play_toggle", "daw.toggle_loop", "daw.cycle_arrange_follow"] {
            assert!(shortcut_text(name).is_some(), "{name}");
        }
    }
}
