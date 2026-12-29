//! 帯が見せたいもの (Launchpad の受け持ち範囲 / キーボードの焦点) が帯の中に見えるまでスクロールする。
//!
//! 追うのは、それが動いた直後のフレームだけ (受け持ち範囲は動いた回数 `LauncherView::ring_reveal` が前に見た値と
//! 違うとき、焦点は矢印で動かして `LauncherView::focus_reveal` が立っているとき) — いつも追わせると、その外を
//! 見ようとしてスクロールしても戻されてしまう。

use super::*;

use crate::event_launcher::LauncherPane;
use daw_ui_core::reveal_offset;

/// シーン `first..last` (表示位置、列数) と画面の縦範囲 `rows` (行の上端〜下端) が帯の格子に見えるまで、横 (シーン) と
/// 縦 (アレンジの縦スクロール `arrange_track_top`) をスクロールする。`rows` が `None` なら縦は動かさない。
pub(super) fn reveal(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>, (first, last): (usize, usize), rows: Option<Rect>) {
    let l = &f.launcher;
    if l.collapsed || l.col_w <= 0.0 {
        return;
    }
    let span = (l.grid.w / l.col_w).floor().max(1.0);
    let scroll = l.scroll_scene;
    #[allow(clippy::cast_precision_loss)]
    let next_scroll = reveal_offset(scroll, span, first as f32, last as f32);
    // 縦: 画面 px のずれを、アレンジの縦スクロールに足す。
    let dy = rows.map_or(0.0, |r| reveal_offset(l.grid.y, l.grid.h, r.y, r.y + r.h) - l.grid.y);
    if (next_scroll - scroll).abs() < f32::EPSILON && dy == 0.0 {
        return;
    }
    let track_top = app.cur.view.look.arrange_track_top + dy;
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.cur.view.look.launcher_scroll_scene = next_scroll.max(0.0);
        app.cur.view.look.arrange_track_top = track_top.max(0.0);
    }));
}

/// 矢印で焦点を動かした直後のフレームだけ、焦点のセルが帯の中に見えるまで横 (シーン) と縦 (行) をスクロールする
/// (Mixer の格子で動かしたときも — 焦点は両面で 1 つ)。追ったら印を下ろす。帯で改名を始めたシーンの見出しも見せる。
pub(crate) fn follow_focus(ui: &mut Ui<'_, AppData>, app: &AppData, f: &ArrangementFrame<'_>) {
    if let Some(i) = super::scene_head::rename_to_reveal(app, ui, LauncherPane::Band.surface()) {
        reveal(ui, app, f, (i, i + 1), None);
    }
    if !f.launcher_view.focus_reveal {
        return;
    }
    ui.push_edit(Edit::mutate(|app: &mut AppData| {
        app.cur.launcher.focus_reveal_pending[LauncherPane::Band as usize] = false;
    }));
    let Some((row_key, scene)) = f.launcher_view.focus else {
        return;
    };
    let rows = f.rows.iter().find(|r| r.key == row_key).map(|r| Rect {
        x: f.launcher.grid.x,
        y: layout::row_screen_top(f, r),
        w: 0.0,
        h: r.height,
    });
    reveal(ui, app, f, (scene, scene + 1), rows);
}
