//! フローティング窓 (設定 / ラウドネスレポート / Undo 履歴 / 仮想鍵盤 / リソースモニタ / FM シンセ) が共有する
//! 寸法・枠・配置の規則。窓ごとに違うのは既定 / 最小サイズと初期位置だけ。

use std::hash::Hash;

use daw_ui_core::{Edit, Palette, Ui};
use daw_ui_renderer::{Rect, RectCommand};

use super::root::{MENU_H, TRANSPORT_H};
use crate::app::AppData;

/// 初期表示位置の上端 (メニューバー + トランスポートの下に 8px)。
pub(crate) const PANEL_TOP: f32 = MENU_H + TRANSPORT_H + 8.0;
/// タイトルバーの高さ (掴んで動かす帯)。
pub(crate) const TITLE_H: f32 = 24.0;
/// タイトルバー右端の閉じるボタンの幅。
pub(crate) const CLOSE_W: f32 = 26.0;
/// focus のある窓の、外枠の太さ。
const FOCUS_FRAME: f32 = 2.0;
/// 右端 / 下端のリサイズ帯の幅。
pub(crate) const RESIZE_MARGIN: f32 = 6.0;
/// 右下角のリサイズ掴み (両方向) の一辺。
pub(crate) const CORNER: f32 = 14.0;

/// 初回 (未配置) の既定サイズ: 既定値を画面に収まる範囲へ縮める (最小は割らない)。
pub(crate) fn default_size(screen: Rect, default_w: f32, default_h: f32, min_w: f32, min_h: f32) -> (f32, f32) {
    let w = default_w.min((screen.w - 32.0).max(min_w));
    let h = default_h.min((screen.h - PANEL_TOP - 16.0).max(min_h));
    (w, h)
}

/// 保存 rect をサイズ最小・タイトルバー可視の範囲に clamp (モニタ変更等で画面外に保存されていても
/// 復帰できるように)。横は最低 60px、縦はタイトルバーが画面内に残るように位置を寄せる。
pub(crate) fn clamp_to_screen(r: Rect, screen: Rect, min_w: f32, min_h: f32) -> Rect {
    let w = r.w.clamp(min_w, screen.w.max(min_w));
    let h = r.h.clamp(min_h, screen.h.max(min_h));
    let left = screen.x + 60.0 - w;
    let x = r.x.clamp(left, (screen.x + screen.w - 60.0).max(left));
    let y = r.y.clamp(screen.y + MENU_H, (screen.y + screen.h - TITLE_H).max(screen.y + MENU_H));
    Rect { x, y, w, h }
}

/// 背景・枠・タイトルバー・✕。
pub(crate) fn draw_chrome(
    ui: &mut Ui<'_, AppData>,
    p: &Palette,
    id: impl Hash + Copy,
    rect: Rect,
    title: &str,
    close: impl FnOnce(&mut AppData) + Send + 'static,
) {
    draw_focusable_chrome(ui, p, id, rect, title, false, close);
}

/// focus を持つ窓の [`draw_chrome`]。`focused` = いま持っている: 帯と外枠に色を付ける。
pub(crate) fn draw_focusable_chrome(
    ui: &mut Ui<'_, AppData>,
    p: &Palette,
    id: impl Hash + Copy,
    rect: Rect,
    title: &str,
    focused: bool,
    close: impl FnOnce(&mut AppData) + Send + 'static,
) {
    if focused {
        // 中身が枠の内側いっぱいに描かれるので、外に出す。
        ui.push_rect(RectCommand {
            rect: Rect {
                x: rect.x - FOCUS_FRAME,
                y: rect.y - FOCUS_FRAME,
                w: rect.w + 2.0 * FOCUS_FRAME,
                h: rect.h + 2.0 * FOCUS_FRAME,
            },
            fill: p.accent,
            border: p.accent,
            border_width: 0.0,
            radius: [6.0 + FOCUS_FRAME; 4],
            clip_rect: None,
        });
    }
    let (bar, ink) = if focused { (p.accent, p.ink_on_accent()) } else { (p.header, p.text) };
    ui.push_rect(RectCommand {
        rect,
        fill: p.panel,
        border: p.border,
        border_width: 1.0,
        radius: [6.0; 4],
        clip_rect: None,
    });
    ui.push_rect(RectCommand {
        rect: Rect { h: TITLE_H, ..rect },
        fill: bar,
        border: bar,
        border_width: 0.0,
        radius: [6.0, 6.0, 0.0, 0.0],
        clip_rect: None,
    });
    let title_rect = Rect { x: rect.x + 12.0, y: rect.y + 7.0, w: rect.w - CLOSE_W - 16.0, h: 16.0 };
    ui.label_at_clipped((id, "title"), title, title_rect, 13.0, ink);
    let close_rect = Rect { x: rect.x + rect.w - CLOSE_W, y: rect.y + 4.0, w: 20.0, h: 18.0 };
    ui.button_at((id, "close"), "\u{2715}", close_rect, move || Edit::mutate(close));
}
